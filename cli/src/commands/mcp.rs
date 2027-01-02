//! MCP (Model Context Protocol) server for Treeline
//!
//! Implements the MCP STDIO transport, exposing Treeline's service layer
//! as tools that AI agents can invoke. This is another adapter in the
//! hexagonal architecture — same as the CLI and Tauri desktop app.
//!
//! Protocol: JSON-RPC 2.0 over STDIO (newline-delimited)
//! Spec: https://modelcontextprotocol.io/specification

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::Result;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tempfile::NamedTempFile;

use super::waiting::{self, WaitingDevices};
use super::{get_context, get_treeline_dir};
use treeline_core::services::import::{TransactionPreview, UndoImport};
use treeline_core::services::plugin_parts::{Ability, Kind, Param, PluginParts};
use treeline_core::services::{
    DemoService, EncryptionService, HowToRead, Imported, IntoAccount, KeychainService,
    PluginService,
};

// =============================================================================
// JSON-RPC 2.0 types
// =============================================================================

#[derive(Serialize, Deserialize)]
#[allow(dead_code)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Serialize, Deserialize)]
pub struct JsonRpcResponse {
    jsonrpc: String,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Serialize, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn success(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// The tool didn't work. That's for the AI to read, so it isn't an error of the protocol.
    pub fn tool_error(id: Value, text: String) -> Self {
        let content = json!([{ "type": "text", "text": text }]);
        Self::success(id, json!({ "content": content, "isError": true }))
    }

    /// What a tool said about why it didn't work
    pub fn said_error(&self) -> Option<&str> {
        let result = self.result.as_ref()?;
        let failed = result["isError"].as_bool().unwrap_or(false);
        result["content"][0]["text"].as_str().filter(|_| failed)
    }

    pub fn error(id: Value, code: i64, message: String) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message,
                data: None,
            }),
        }
    }
}

// =============================================================================
// MCP server instructions (sent during initialize)
// =============================================================================

const BASE_INSTRUCTIONS: &str = "You are connected to Treeline, a local-first personal finance app backed by DuckDB. Use the query tool for financial analysis. Before computing net worth, spending, income, or other aggregates, or using a plugin's tables (plugin_*), consult the query cookbook at https://docs.treeline.money/ai-agents/query-cookbook/ — it has tested canonical queries and the conventions (sign handling, transfer exclusion, snapshot semantics) that make naive queries return wrong numbers.";

/// Build instructions that include encryption status so the client knows
/// immediately if the database is locked.
fn build_instructions() -> String {
    let service = PluginService::new(&get_treeline_dir());
    // A device with an earlier version of Treeline only has the page of a plugin. Without
    // internet, nobody has to wait for the rest of it.
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        PluginService::new(&get_treeline_dir()).complete(None);
        done.send(()).ok();
    });
    wait.recv_timeout(std::time::Duration::from_secs(5)).ok();
    let (plugins, _) = service.parts();
    let of_plugins = plugins.into_iter().filter_map(|p| {
        let id = p.id.replace('-', "_");
        Some(format!(
            "\n\nPlugin {} (tools {id}_*): {}",
            p.name,
            p.instructions?.trim()
        ))
    });
    let base = &format!("{BASE_INSTRUCTIONS}{}", of_plugins.collect::<String>());

    let treeline_dir = get_treeline_dir();
    let db_path = treeline_dir.join("treeline.duckdb");
    let encryption_service = EncryptionService::new(treeline_dir, db_path);

    let is_encrypted = encryption_service.is_encrypted().unwrap_or(false);
    if !is_encrypted {
        return base.to_string();
    }

    // Check if we have a usable key
    let has_env_key = std::env::var("TL_DB_KEY").is_ok() || std::env::var("TL_DB_PASSWORD").is_ok();

    if has_env_key || KeychainService::get_key_for(&encryption_service).is_some() {
        return base.to_string();
    }

    format!(
        "{}\n\nIMPORTANT: The database is encrypted and locked. All data tools will fail until the user unlocks it. \
         Ask the user to either open the Treeline app and enter their password, or run 'tl encrypt unlock' in their terminal.",
        base
    )
}

// =============================================================================
// MCP tool definitions
// =============================================================================

pub fn tool_definitions(caller: Caller) -> Value {
    let mut definitions = json!({
        "tools": [
            {
                "name": "status",
                "description": "Get account summary including balances, transaction counts, and connected integrations. Returns a high-level overview of the user's financial data. Freshness: integrations[].last_synced_at is when each integration last finished a clean sync (UTC): transactions fetched, no errors, no provider warnings. If it moved forward after your sync and the transaction count didn't, there were no new transactions; if it didn't move, check the sync result's provider_warnings. accounts[].balance_as_of is the date of each account's latest balance. accounts[].transactions_until is up to when the account has all of its bank's transactions (UTC); one that stays behind the others has a problem at its bank. It's null for accounts added by hand or set to balances only, and until the first clean sync. stale_manual_balances lists manual accounts with no balance or none in over 30 days. update_available appears only when a newer Treeline release is out: tell the user once.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Account Status",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "query",
                "description": "Execute a read-only SQL query against the DuckDB database. Use this for any financial analysis — balances, spending, trends, etc. Use the 'schema' tool first to discover available tables and columns.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "sql": {
                            "type": "string",
                            "description": "SQL SELECT query to execute"
                        }
                    },
                    "required": ["sql"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "SQL Query (Read-Only)",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "query_write",
                "description": "Execute a SQL query with write access (INSERT, UPDATE, DELETE, CREATE TABLE). Use for modifying data like creating plugin tables or updating records. Always confirm with the user before running write queries, and try UPDATE and DELETE with query_preview first: it says how many rows would change. In your own UPDATEs also set updated_at = now()::TIMESTAMP, so that it's known what changed when. Pass a fresh idempotency_key with every write that must not run twice (INSERTs especially): if the call is retried with the same key and SQL, the write is not repeated and the original result comes back with replayed: true.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "sql": {
                            "type": "string",
                            "description": "SQL query to execute (may include writes)"
                        },
                        "idempotency_key": {
                            "type": "string",
                            "description": "Optional. A unique string you generate per intended write (e.g. a UUID). Reuse it only when retrying that same write; never reuse it for different SQL. One statement per call; no BEGIN/COMMIT in the SQL."
                        }
                    },
                    "required": ["sql"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "SQL Query (Read/Write)",
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "query_preview",
                "description": "Find out how many rows a query_write would change, without changing anything. It runs the SQL on a temporary copy of the database that's thrown away right after, and returns would_affect_rows, or the error the write would give. Use it before every UPDATE or DELETE, and compare the number with what you expect (count the rows with query). One statement per call.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "sql": {
                            "type": "string",
                            "description": "The SQL you're about to run with query_write"
                        }
                    },
                    "required": ["sql"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Preview a Write",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "sync",
                "description": "Sync accounts and transactions from connected bank integrations. Prefer calling with no arguments — that syncs every configured integration. Can take a minute; it calls the bank APIs. Each result's issues list (present only when something wasn't fetched) says what kind of problem it was — reconnect (the user signs in to the bank again at the provider), credentials (set the integration up again), payment, retry_later (temporary), other — and which account or bank it concerns. If one integration fails outright, the others still sync: its result has error set, sync_type \"failed\" and one issue.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "integration": {
                            "type": "string",
                            "description": "Specific integration to sync (optional — omit to sync all, which is usually what you want). Name matching is case-insensitive; the error lists configured names if yours doesn't match."
                        },
                        "dry_run": {
                            "type": "boolean",
                            "description": "Preview changes without applying them",
                            "default": false
                        },
                        "lookback_days": {
                            "type": "integer",
                            "description": "Custom lookback window in days. Overrides the default 7-day overlap for incremental syncs or 90-day window for initial syncs. Useful for re-fetching older transactions."
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Sync Bank Data",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "openWorldHint": true
                }
            },
            {
                "name": "tag",
                "description": "Apply tags to transactions. Tags are the primary categorization system in Treeline — transactions can have multiple tags.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tags": {
                            "type": "string",
                            "description": "Comma-separated tags to apply (e.g. \"groceries,food\")"
                        },
                        "transaction_ids": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Transaction ids to tag"
                        },
                        "replace": {
                            "type": "boolean",
                            "description": "Replace existing tags instead of appending",
                            "default": false
                        }
                    },
                    "required": ["tags", "transaction_ids"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Tag Transactions",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "import_csv",
                "description": "Import transactions from a CSV file the user got from their bank, into one account. Treeline works out the headers, columns, number format and signs by itself; pass the optional parameters only to correct it. Always preview first: without \"dry_run\": false nothing is saved, and the result says how the file was read, how many transactions are new, and shows the first ones. Check that purchases are negative and money coming in is positive, tell the user what you're about to import and into which account, and import once they agree. Rows that are already there are skipped, so importing overlapping files is fine. Use the accounts from status; for a new one pass create_account, and account_type \"credit\" for a credit card (that also decides its signs). Pass the file's text unchanged and complete: never retype, summarize or shorten it, and if you don't have all of it, say so instead. Keep the undo object of an import for undo_import.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "csv": {
                            "type": "string",
                            "description": "The file's text, exactly as it is, including the header row and anything above it"
                        },
                        "account": {
                            "type": "string",
                            "description": "Name or id of the account the file is from"
                        },
                        "dry_run": {
                            "type": "boolean",
                            "description": "Only show what would be imported. Pass false to import.",
                            "default": true
                        },
                        "create_account": {
                            "type": "boolean",
                            "description": "Make the account if there's none with this name",
                            "default": false
                        },
                        "account_type": {
                            "type": "string",
                            "description": "For a new account: depository (checking, savings), credit (cards), investment, loan or other"
                        },
                        "currency": {
                            "type": "string",
                            "description": "For a new account: its currency code. Otherwise the one from Settings."
                        },
                        "category_column": {
                            "type": "string",
                            "description": "Column whose text becomes a tag, such as the bank's category. Offer this if the user has no tags of their own yet."
                        },
                        "balance_column": {
                            "type": "string",
                            "description": "Column with the balance after each transaction. For the days in the file, it replaces balances that don't agree with it; the result lists them in balance_changes. Ask first."
                        },
                        "date_column": { "type": "string", "description": "If it wasn't found, or a wrong one" },
                        "description_column": { "type": "string", "description": "If it wasn't found, or a wrong one" },
                        "amount_column": { "type": "string", "description": "If it wasn't found, or a wrong one" },
                        "debit_column": { "type": "string", "description": "Money out, in files without a single amount column" },
                        "credit_column": { "type": "string", "description": "Money in, in files without a single amount column" },
                        "flip_signs": { "type": "boolean", "description": "Turn all signs around, or not, if Treeline got it wrong" },
                        "debit_negative": { "type": "boolean", "description": "Make the debit column negative, or not, if Treeline got it wrong" },
                        "number_format": {
                            "type": "string",
                            "enum": ["us", "eu", "eu_space"],
                            "description": "us: 1,234.56, eu: 1.234,56, eu_space: 1 234,56"
                        },
                        "skip_rows": { "type": "integer", "description": "Lines above the header row, if Treeline got it wrong" }
                    },
                    "required": ["account"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Import a CSV File",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "undo_import",
                "description": "Take back an import made with import_csv: its transactions are removed, and balances it replaced come back. Changes made to those transactions since, such as tags, are lost with them. An account made for the import stays.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "undo": {
                            "type": "object",
                            "description": "The undo object from the result of that import, unchanged"
                        }
                    },
                    "required": ["undo"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Undo an Import",
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "holdings_settings",
                "description": "Show or change which linked investment accounts collect holdings (positions, quantities, prices, cost basis) on each sync. Off by default; only Lunch Flow accounts support it. Call with no arguments to list accounts and their setting; pass enable/disable to change it (confirm with the user first). Holdings are saved on the next sync; query the holdings view for the latest positions and holdings_history for past snapshots. In the list, latest_snapshot with positions 0 means the account was synced and holds nothing; no latest_snapshot means it hasn't synced since holdings were turned on. Disabling stops collection and keeps history.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "enable": {
                            "type": "array",
                            "items": {"type": "string"},
                            "description": "Account names or account_ids to turn holdings on for"
                        },
                        "disable": {
                            "type": "array",
                            "items": {"type": "string"},
                            "description": "Account names or account_ids to turn holdings off for"
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Holdings Settings",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "holdings_classify",
                "description": "Record what a held security holds by asset class, as a dated breakdown (older breakdowns are kept as history; a breakdown with the same security and as_of replaces it). Providers don't report this, so find it in the fund's fact sheet (ask the user for plan-only funds like 401(k) trusts, or use a close public fund and say so in source), and confirm with the user before saving. Call with no arguments to list held securities that are unclassified or whose breakdown is over a year old, biggest first. Classes: stock, bond, real_estate (each optionally region domestic = the user's home market, or international), cash, other; percents must add up to 100, and a class can't be given both with and without a region. Read stored breakdowns from sys_allocation_snapshots; see the query cookbook for allocation queries.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "securities": {
                            "type": "array",
                            "items": {"type": "string"},
                            "description": "Ticker, CUSIP, exact name or security_key of held securities"
                        },
                        "account": {
                            "type": "string",
                            "description": "Classify every security in this account's latest holdings (e.g. a direct-indexing basket)"
                        },
                        "breakdown": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "asset_class": {"type": "string", "enum": ["stock", "bond", "real_estate", "cash", "other"]},
                                    "region": {"type": "string", "enum": ["domestic", "international"]},
                                    "percent": {"type": "number", "exclusiveMinimum": 0, "maximum": 100}
                                },
                                "required": ["asset_class", "percent"],
                                "additionalProperties": false
                            },
                            "description": "Slices of the security, percents adding up to 100"
                        },
                        "source": {
                            "type": "string",
                            "description": "Where the numbers came from, e.g. \"401k fact sheet\" or \"proxy: public 2055 fund\""
                        },
                        "as_of": {
                            "type": "string",
                            "description": "Date the breakdown describes, YYYY-MM-DD (default today)"
                        },
                        "clear": {
                            "type": "boolean",
                            "description": "Delete every breakdown of the given securities instead"
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Classify Holdings",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "doctor",
                "description": "Run database health checks. Detects orphaned transactions, missing data, and other issues.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Database Health Check",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "demo",
                "description": "Manage demo mode. Demo mode loads sample financial data for testing without connecting a real bank.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["on", "off", "status"],
                            "description": "Enable, disable, or check demo mode status"
                        }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Demo Mode",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "openWorldHint": false
                }
            },
            {
                "name": "schema",
                "description": "Get database schema (tables, views, and their columns). Use to discover what's queryable before writing SQL. Optionally filter to a specific table or view. Use 'plugins: true' to include plugin schemas, or 'table: \"plugin_budget.categories\"' for a specific plugin table.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "table": {
                            "type": "string",
                            "description": "Optional table or view name. Use schema.table for plugin tables (e.g. 'plugin_budget.categories')."
                        },
                        "plugins": {
                            "type": "boolean",
                            "description": "Include plugin schemas (default: false)",
                            "default": false
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Database Schema",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "hub_conflicts",
                "description": "Whether syncing between a device and its hub is stuck until somebody decides, and what there is to decide. On the user's computer, that's about this computer. Connected to a hub, it lists every device that's waiting. For each: why, the choices for hub_resolve, what's in conflict ('local' is the device), what each side has, and the device's backups. Nothing is lost while it waits, but that device doesn't sync.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Sync Conflicts",
                    "readOnlyHint": true,
                    "openWorldHint": true
                }
            },
            {
                "name": "hub_resolve",
                "description": "Decide what hub_conflicts shows, so that the device syncs again. ALWAYS show the user what each side has and let them choose: the changes of the side that isn't kept are lost, or only in a backup. Each side makes a backup before it's replaced.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "keep": {
                            "type": "string",
                            "enum": ["device", "hub"],
                            "description": "Which side wins. Everything that isn't in conflict is merged from both."
                        },
                        "replace": {
                            "type": "boolean",
                            "description": "The side to keep replaces the other as a whole, with nothing merged. Needed when merging isn't possible."
                        },
                        "backup": {
                            "type": "string",
                            "description": "Instead of keep: the device and the hub both go back to this backup of the device. Changes since then aren't in it, on either side."
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Resolve Sync Conflict",
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "idempotentHint": false,
                    "openWorldHint": true
                }
            },
            {
                "name": "encryption_status",
                "description": "Check database encryption and lock status. If the database is encrypted and locked, all other tools will fail until the user unlocks it via the Treeline app or 'tl encrypt unlock' in their terminal.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Encryption Status",
                    "readOnlyHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "version",
                "description": "Get the current Treeline version (CLI, or hub when connected remotely) and check if a newer release is available. `build` is \"development\" for builds from unreleased code (version like 26.12.2002-dev.g<commit>, meaning built after release 26.12.2002). If an update is available, guide the user: CLI users run 'tl update' in their terminal; hub operators redeploy with the latest image; Claude Desktop extension (.mcpb) users download the latest from https://treeline.money/download",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "annotations": {
                    "title": "Version & Update Check",
                    "readOnlyHint": true,
                    "openWorldHint": true
                }
            }
        ]
    });
    let tools = definitions["tools"].as_array_mut().unwrap();
    if let Caller::Hub { .. } = caller {
        let resolve = tools.iter_mut().find(|t| t["name"] == "hub_resolve");
        resolve.unwrap()["inputSchema"]["properties"]["device"] = json!({
            "type": "string",
            "description": "Which device, by its name in hub_conflicts. Only needed if several are waiting."
        });
    } else {
        // Better than the text, which an AI has to write out again. Not on a hub: there,
        // it would be a file on the server.
        let import = tools.iter_mut().find(|t| t["name"] == "import_csv");
        import.unwrap()["inputSchema"]["properties"]["path"] = json!({
            "type": "string",
            "description": "Where the file is on this computer. Use this instead of csv whenever you know it."
        });
    }
    tools.extend(plugin_tools().into_iter().map(|t| t.definition()));
    definitions
}

/// A query or command of an installed plugin, as a tool
struct PluginTool {
    name: String,
    plugin: PluginParts,
    ability: Ability,
}

fn plugin_tools() -> Vec<PluginTool> {
    let (plugins, _) = PluginService::new(&get_treeline_dir()).parts();
    let tools = plugins.into_iter().flat_map(|plugin| {
        let abilities = plugin.abilities.clone();
        abilities
            .into_iter()
            .map(move |(name, ability)| PluginTool {
                name: format!("{}_{}", plugin.id, name).replace('-', "_"),
                plugin: plugin.clone(),
                ability,
            })
    });
    tools.collect()
}

/// Whether a plugin's tool changes something. `None` if no plugin has one with this name.
pub fn plugin_tool_changes(name: &str) -> Option<bool> {
    let tools = plugin_tools();
    let tool = tools.iter().find(|tool| tool.name == name);
    tool.map(|tool| tool.ability.changes)
}

impl PluginTool {
    fn definition(&self) -> Value {
        json!({
            "name": self.name,
            "description": format!("{} (plugin {})", self.ability.description, self.plugin.name),
            "inputSchema": schema_of(&self.ability.params),
            "annotations": {
                "title": format!("{}: {}", self.plugin.name, self.ability.description),
                "readOnlyHint": !self.ability.changes,
                "openWorldHint": false
            }
        })
    }

    fn run(&self, args: &Value) -> Result<Value, String> {
        let empty = serde_json::Map::new();
        let given = args.as_object().unwrap_or(&empty);
        let ctx = get_context().map_err(|e| e.to_string())?;
        let result = self
            .plugin
            .run(&ctx.repository, &self.ability, given, &ctx.config.currency);
        let result = result.map_err(|e| format!("{e:#}"))?;
        let named = result.rows.into_iter().map(|row| {
            let columns = result.columns.iter().cloned();
            Value::Object(columns.zip(row).collect())
        });
        Ok(json!({ "rows": named.collect::<Vec<Value>>() }))
    }
}

/// What can be given, for an AI. A list can have entries with fields of their own.
fn schema_of(params: &BTreeMap<String, Param>) -> Value {
    let properties: serde_json::Map<String, Value> = params
        .iter()
        .map(|(name, param)| {
            let mut schema = match param.kind {
                Kind::Text => json!({ "type": "string" }),
                Kind::Number => json!({ "type": "number" }),
                Kind::Date => json!({ "type": "string", "format": "date" }),
                Kind::Boolean => json!({ "type": "boolean" }),
                Kind::List if param.fields.is_empty() => {
                    json!({ "type": "array", "items": { "type": "string" } })
                }
                Kind::List => json!({ "type": "array", "items": schema_of(&param.fields) }),
                Kind::Json => json!({}),
            };
            if !param.choices.is_empty() {
                schema["enum"] = json!(param.choices);
            }
            if !param.description.is_empty() {
                schema["description"] = json!(param.description);
            }
            if let Some(min) = param.min {
                schema["minimum"] = json!(min);
            }
            if let Some(max) = param.max {
                schema["maximum"] = json!(max);
            }
            (name.clone(), schema)
        })
        .collect();
    let required = params.iter().filter(|p| !p.1.optional).map(|p| p.0);
    json!({
        "type": "object",
        "properties": properties,
        "required": required.collect::<Vec<_>>(),
        "additionalProperties": false
    })
}

/// Who asks: an app on the computer the data is on, or somebody who's connected to a hub
#[derive(Clone, Copy)]
pub enum Caller<'a> {
    ThisComputer,
    Hub {
        waiting: &'a WaitingDevices,
        /// Of the hub's database now
        hash: Option<&'a str>,
    },
}

// =============================================================================
// Tool execution
// =============================================================================

/// Execute a tool call and return the result as MCP content
pub fn execute_tool(name: &str, args: &Value, caller: Caller) -> Result<Value, String> {
    match name {
        "status" => tool_status(caller),
        "hub_conflicts" => match caller {
            Caller::ThisComputer => waiting::list_here(),
            Caller::Hub { waiting, .. } => Ok(waiting.list()),
        },
        "hub_resolve" => match caller {
            Caller::ThisComputer => waiting::decide_here(args),
            Caller::Hub { waiting, hash } => waiting.decide(args, hash),
        },
        "query" => {
            let sql = args
                .get("sql")
                .and_then(|v| v.as_str())
                .ok_or("Missing required parameter: sql")?;
            tool_query(sql, false)
        }
        "query_write" => {
            let sql = args
                .get("sql")
                .and_then(|v| v.as_str())
                .ok_or("Missing required parameter: sql")?;
            match args.get("idempotency_key").and_then(|v| v.as_str()) {
                Some(key) => tool_query_write_once(sql, key),
                None => tool_query(sql, true),
            }
        }
        "query_preview" => {
            let sql = args
                .get("sql")
                .and_then(|v| v.as_str())
                .ok_or("Missing required parameter: sql")?;
            let ctx = get_context().map_err(|e| e.to_string())?;
            let result = ctx.query_service.preview_write(sql);
            serde_json::to_value(result.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
        }
        "sync" => {
            let integration = args.get("integration").and_then(|v| v.as_str());
            let dry_run = args
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let lookback_days = args.get("lookback_days").and_then(|v| v.as_i64());
            tool_sync(integration, dry_run, lookback_days)
        }
        "tag" => {
            let tags = args
                .get("tags")
                .and_then(|v| v.as_str())
                .ok_or("Missing required parameter: tags")?;
            let ids = args
                .get("transaction_ids")
                .and_then(|v| v.as_array())
                .ok_or("Missing required parameter: transaction_ids")?
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            let replace = args
                .get("replace")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tool_tag(tags, ids, replace)
        }
        "import_csv" => tool_import_csv(args, caller),
        "undo_import" => tool_undo_import(args),
        "holdings_settings" => {
            let list = |k: &str| -> Vec<String> {
                args.get(k)
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            tool_holdings_settings(list("enable"), list("disable"))
        }
        "holdings_classify" => tool_holdings_classify(args),
        "doctor" => tool_doctor(),
        "demo" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or("Missing required parameter: action")?;
            tool_demo(action)
        }
        "schema" => {
            let table = args.get("table").and_then(|v| v.as_str());
            let plugins = args
                .get("plugins")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tool_schema(table, plugins)
        }
        "encryption_status" => tool_encryption_status(),
        "version" => tool_version(),
        _ => match plugin_tools().iter().find(|tool| tool.name == name) {
            Some(tool) => tool.run(args),
            None => Err(format!("Unknown tool: {}", name)),
        },
    }
}

fn tool_status(caller: Caller) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let status = ctx.status_service.get_status().map_err(|e| e.to_string())?;
    let mut value = serde_json::to_value(&status).map_err(|e| e.to_string())?;
    if status.getting_started.is_some() {
        value["getting_started"] = json!("There's no data in Treeline yet. Tell the user, and offer the ways to get started: import a CSV file from their bank (they give it to you, and you use import_csv), sync their banks through SimpleFIN or Lunch Flow (they set that up in the Treeline app or with tl setup), or look around with sample data (the demo tool).");
    }
    if let Caller::Hub { waiting, .. } = caller {
        let devices = waiting.names();
        if !devices.is_empty() {
            value["devices_not_syncing"] = json!({
                "devices": devices,
                "note": "These devices can't sync until the user decides something. Tell them; hub_conflicts says what it's about, and hub_resolve settles it.",
            });
        }
    }
    // Self-hosters rarely look at their hub, but their agent calls status
    // all the time: say so here, so the agent can tell them.
    if let Some(latest) = super::update::cached_update_available() {
        value["update_available"] = json!({
            "current_version": env!("CARGO_PKG_VERSION"),
            "latest_version": latest,
            "note": format!(
                "Treeline {} is out; this runs {}. Mention it to the user once; the version tool says how to update.",
                latest,
                env!("CARGO_PKG_VERSION")
            ),
        });
    }
    Ok(value)
}

fn tool_query(sql: &str, allow_writes: bool) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let result = if allow_writes {
        ctx.query_service.execute_sql(sql)
    } else {
        ctx.query_service.execute_readonly(sql)
    };
    let result = result.map_err(|e| e.to_string())?;
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

fn tool_holdings_settings(enable: Vec<String>, disable: Vec<String>) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let svc = &ctx.holdings_service;
    if !enable.is_empty() {
        svc.set(&enable, true).map_err(|e| e.to_string())?;
    }
    if !disable.is_empty() {
        svc.set(&disable, false).map_err(|e| e.to_string())?;
    }
    let accounts = svc.list().map_err(|e| e.to_string())?;
    Ok(json!({ "accounts": accounts }))
}

fn tool_holdings_classify(args: &Value) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let svc = &ctx.holdings_service;
    let securities: Vec<String> = args
        .get("securities")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let account = args.get("account").and_then(|v| v.as_str());
    let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
    if clear {
        let deleted = svc
            .clear_classification(&securities)
            .map_err(|e| e.to_string())?;
        return Ok(json!({ "deleted": deleted }));
    }
    let Some(parts) = args.get("breakdown") else {
        if !securities.is_empty() || account.is_some() {
            return Err("Give a breakdown to classify, or clear: true to delete".to_string());
        }
        let report = svc.classification_report().map_err(|e| e.to_string())?;
        return serde_json::to_value(&report).map_err(|e| e.to_string());
    };
    let breakdown: Vec<treeline_core::services::ClassWeight> =
        serde_json::from_value(parts.clone()).map_err(|e| format!("Invalid breakdown: {}", e))?;
    let as_of = args
        .get("as_of")
        .and_then(|v| v.as_str())
        .map(|d| {
            chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .map_err(|_| "as_of must be YYYY-MM-DD".to_string())
        })
        .transpose()?;
    let saved = svc
        .classify(
            &securities,
            account,
            &breakdown,
            args.get("source").and_then(|v| v.as_str()),
            as_of,
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({ "saved": saved }))
}

fn tool_query_write_once(sql: &str, key: &str) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let (result, replayed) = ctx
        .query_service
        .execute_sql_idempotent(sql, key)
        .map_err(|e| e.to_string())?;
    let mut value = serde_json::to_value(&result).map_err(|e| e.to_string())?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("replayed".to_string(), json!(replayed));
    }
    Ok(value)
}

fn tool_sync(
    integration: Option<&str>,
    dry_run: bool,
    lookback_days: Option<i64>,
) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let result = ctx
        .sync_service
        .sync(integration, dry_run, false, lookback_days)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

fn tool_tag(tags: &str, ids: Vec<String>, replace: bool) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let tag_list: Vec<String> = tags
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let result = ctx
        .tag_service
        .apply_tags(&ids, &tag_list, replace)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

fn tool_import_csv(args: &Value, caller: Caller) -> Result<Value, String> {
    let text = |key: &str| args.get(key).and_then(|v| v.as_str());
    let yes = |key: &str| args.get(key).and_then(|v| v.as_bool());
    let how: HowToRead = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    let into = IntoAccount {
        account: text("account").ok_or("Missing required parameter: account")?,
        create: yes("create_account").unwrap_or(false),
        kind: text("account_type"),
        currency: text("currency"),
    };
    let dry_run = yes("dry_run").unwrap_or(true);

    // Only this user can read it: it's a bank statement.
    let mut copy = NamedTempFile::new().map_err(|e| e.to_string())?;
    let file = match (text("csv"), text("path"), caller) {
        (Some(csv), ..) => {
            copy.write_all(csv.as_bytes()).map_err(|e| e.to_string())?;
            copy.path().to_path_buf()
        }
        (None, Some(path), Caller::ThisComputer) => bank_file(path)?,
        (None, Some(_), Caller::Hub { .. }) => {
            return Err(
                "A hub can't read files on your computer. Pass the file's text as csv.".into(),
            )
        }
        (None, None, _) => return Err("Missing required parameter: csv".into()),
    };

    let ctx = get_context().map_err(|e| e.to_string())?;
    let imported = ctx
        .import_service
        .import_file(&file, &into, &how, None, dry_run)
        .map_err(|e| format!("{e:#}"))?;
    Ok(describe_import(imported))
}

/// An AI can be talked into opening any file, so it has to be one that a bank could write.
fn bank_file(path: &str) -> Result<PathBuf, String> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    };
    let kind = path.extension().and_then(|e| e.to_str());
    if !kind.is_some_and(|e| ["csv", "tsv", "txt"].contains(&e.to_lowercase().as_str())) {
        return Err("Only .csv, .tsv and .txt files can be imported".into());
    }
    match path.is_file() {
        true => Ok(path),
        false => Err(format!("There's no file at {}", path.display())),
    }
}

/// What an AI needs to check an import, and to tell its user about it
fn describe_import(imported: Imported) -> Value {
    const SHOWN: usize = 15;
    let Imported {
        result,
        mappings,
        options,
        ..
    } = imported;

    let mut notes = Vec::new();
    if result.preview {
        notes.push(
            "Nothing was saved. To import it, call this again with \"dry_run\": false.".to_string(),
        );
    }
    if imported.signs.flip_signs {
        notes.push("The file shows purchases as positive, so all signs were turned around.".into());
    }
    if imported.signs.debit_negative {
        notes.push("Debits are money out, so they're negative here.".into());
    }
    if imported.signs.nearly_all_income {
        notes.push("Nearly all of these count as income. If they're purchases with a card, the account has to be a card (account_type \"credit\"), or pass \"flip_signs\": true.".into());
    }
    if let Some(column) = &imported.unused_category {
        notes.push(format!(
            "The file has categories: category_column \"{column}\" makes them tags."
        ));
    }
    if let Some(column) = &imported.unused_balance {
        notes.push(format!(
            "The file has balances: balance_column \"{column}\" saves what each day ended on."
        ));
    }

    let amounts = |positive: bool| -> Option<String> {
        let all = result.transactions.as_ref()?.iter();
        let amounts = all.filter_map(|t| t.amount.parse::<Decimal>().ok());
        let sum: Decimal = amounts.filter(|a| a.is_sign_positive() == positive).sum();
        Some(sum.to_string())
    };
    let mut description = json!({
        "dry_run": result.preview,
        "account": {"name": imported.account_name, "new": imported.account_created},
        "in_file": result.discovered,
        "new": result.new,
        "imported": result.imported,
        "already_there": result.discovered - result.new,
        "couldnt_be_read": result.unreadable,
        "read_as": {
            "columns": mappings,
            "skip_rows": options.skip_rows,
            "number_format": options.number_format,
            "flip_signs": options.flip_signs,
            "debit_negative": options.debit_negative,
        },
        "notes": notes,
    });
    let mut add = |key: &str, value: Value| {
        if !value.is_null() {
            description[key] = value;
        }
    };
    add("first_that_couldnt_be_read", json!(result.first_unreadable));
    add("money_in", json!(amounts(true)));
    add("money_out", json!(amounts(false)));
    if let Some(transactions) = &result.transactions {
        // One line each: an AI pays for every bracket.
        let line = |t: &TransactionPreview| {
            let description = t.description.as_deref().unwrap_or_default();
            let tags: String = t.tags.iter().map(|tag| format!(" #{tag}")).collect();
            format!("{} {} {description}{tags}", t.date, t.amount)
        };
        let lines: Vec<String> = transactions.iter().take(SHOWN).map(line).collect();
        add("first_transactions", json!(lines));
    }
    if !result.balance_changes.is_empty() {
        add("balance_changes", json!(result.balance_changes));
    }
    add("undo", json!(result.undo));
    description
}

fn tool_undo_import(args: &Value) -> Result<Value, String> {
    let undo = args.get("undo").ok_or("Missing required parameter: undo")?;
    let undo: UndoImport = serde_json::from_value(undo.clone())
        .map_err(|_| "undo has to be the object from the result of import_csv, unchanged")?;
    let ctx = get_context().map_err(|e| e.to_string())?;
    ctx.import_service
        .undo(&undo)
        .map_err(|e| format!("{e:#}"))?;
    Ok(json!({ "undone": undo.batch_id }))
}

fn tool_schema(table: Option<&str>, plugins: bool) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;

    // Parse dot notation for schema.table
    let (schema_filter, table_filter) = if let Some(filter) = table {
        if let Some((schema, tbl)) = filter.split_once('.') {
            (Some(schema), Some(tbl))
        } else {
            (None, Some(filter))
        }
    } else {
        (None, None)
    };

    let schema_sql = if let Some(sf) = schema_filter {
        format!(
            "SELECT table_name, table_type, table_schema FROM information_schema.tables \
             WHERE table_schema = '{}' ORDER BY table_type, table_name",
            sf
        )
    } else if plugins || table_filter.is_none() {
        let where_clause = if plugins {
            "WHERE table_schema NOT IN ('information_schema', 'pg_catalog')"
        } else {
            "WHERE table_schema = 'main'"
        };
        format!(
            "SELECT table_name, table_type, table_schema FROM information_schema.tables \
             {} ORDER BY table_schema, table_type, table_name",
            where_clause
        )
    } else {
        "SELECT table_name, table_type, table_schema FROM information_schema.tables \
         WHERE table_schema NOT IN ('information_schema', 'pg_catalog') \
         ORDER BY CASE WHEN table_schema = 'main' THEN 0 ELSE 1 END, table_schema, table_type, table_name"
            .to_string()
    };

    let tables_result = ctx
        .query_service
        .execute_readonly(&schema_sql)
        .map_err(|e| e.to_string())?;
    let show_schema = plugins || schema_filter.is_some();

    let mut tables = Vec::new();
    for row in &tables_result.rows {
        let name = row[0].as_str().unwrap_or_default();
        let table_type = row[1].as_str().unwrap_or_default();
        let tbl_schema = row[2].as_str().unwrap_or_default();

        if let Some(filter) = table_filter {
            if !name.eq_ignore_ascii_case(filter) {
                continue;
            }
        }

        let describe_sql = format!(
            "SELECT column_name, data_type, CASE WHEN is_nullable = 'YES' THEN true ELSE false END as nullable \
             FROM information_schema.columns WHERE table_schema = '{}' AND table_name = '{}' ORDER BY ordinal_position",
            tbl_schema, name
        );
        let columns_result = ctx
            .query_service
            .execute_readonly(&describe_sql)
            .map_err(|e| e.to_string())?;

        let columns: Vec<Value> = columns_result
            .rows
            .iter()
            .map(|row| {
                json!({
                    "name": row[0].as_str().unwrap_or_default(),
                    "type": row[1].as_str().unwrap_or_default(),
                    "nullable": row[2].as_bool().unwrap_or(true)
                })
            })
            .collect();

        let mut entry = json!({
            "name": name,
            "type": table_type,
            "columns": columns
        });
        if show_schema {
            entry
                .as_object_mut()
                .unwrap()
                .insert("schema".to_string(), json!(tbl_schema));
        }
        tables.push(entry);
    }

    if table_filter.is_some() && tables.is_empty() {
        return Err(format!(
            "Table or view '{}' not found",
            table.unwrap_or_default()
        ));
    }

    Ok(json!({ "tables": tables }))
}

fn tool_version() -> Result<Value, String> {
    use super::update::{is_dev_build, is_newer_version, latest_known_version};

    let current_version = env!("CARGO_PKG_VERSION");
    let latest_version = latest_known_version();

    // Only a newer release counts; a hub running a newer build than the last
    // cached release (or a development build of it) is not out of date.
    let update_available = latest_version
        .as_deref()
        .map_or(false, |latest| is_newer_version(current_version, latest));

    let mut result = json!({
        "current_version": current_version,
        "build": if is_dev_build(current_version) { "development" } else { "release" },
        "update_available": update_available,
    });

    if let Some(latest) = latest_version {
        // Right after an update, the latest one it knows can be from before that.
        let newer = is_newer_version(&latest, current_version);
        result["latest_version"] = json!(if newer { current_version } else { &latest });
    }

    if update_available {
        result["update_instructions"] = json!({
            "cli": "Run 'tl update' in your terminal",
            "hub": "Redeploy the hub with the latest image (ghcr.io/treeline-money/treeline-hub)",
            "mcpb_extension": "Download the latest from https://treeline.money/download"
        });
    }

    Ok(result)
}

fn tool_encryption_status() -> Result<Value, String> {
    let treeline_dir = get_treeline_dir();
    let db_path = treeline_dir.join("treeline.duckdb");
    let encryption_service = EncryptionService::new(treeline_dir, db_path);

    let mut status = encryption_service.get_status().map_err(|e| e.to_string())?;

    // Reading the key can make macOS ask permission, so only look for it when
    // the answer depends on it.
    if status.encrypted {
        let keychain_available = KeychainService::is_available();
        status.keychain_available = Some(keychain_available);

        let has_env_key =
            std::env::var("TL_DB_KEY").is_ok() || std::env::var("TL_DB_PASSWORD").is_ok();
        let unlocked = has_env_key
            || (keychain_available && KeychainService::get_key_for(&encryption_service).is_some());
        status.locked = Some(!unlocked);
    } else {
        status.locked = Some(false);
    }

    serde_json::to_value(&status).map_err(|e| e.to_string())
}

fn tool_doctor() -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let result = ctx.doctor_service.run_checks().map_err(|e| e.to_string())?;
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

fn tool_demo(action: &str) -> Result<Value, String> {
    let treeline_dir = get_treeline_dir();
    std::fs::create_dir_all(&treeline_dir).map_err(|e| e.to_string())?;
    let demo_service = DemoService::new(&treeline_dir);

    match action {
        "on" => {
            demo_service.enable().map_err(|e| e.to_string())?;
            Ok(json!({"status": "enabled", "message": "Demo mode enabled. Sample data is ready."}))
        }
        "off" => {
            demo_service.disable(false).map_err(|e| e.to_string())?;
            Ok(json!({"status": "disabled", "message": "Demo mode disabled."}))
        }
        "status" => {
            let enabled = demo_service.is_enabled().map_err(|e| e.to_string())?;
            Ok(json!({"enabled": enabled}))
        }
        _ => Err(format!(
            "Unknown demo action: {}. Use on, off, or status.",
            action
        )),
    }
}

// =============================================================================
// MCP protocol handler
// =============================================================================

pub fn handle_request(req: &JsonRpcRequest, caller: Caller) -> Option<JsonRpcResponse> {
    let id = match &req.id {
        Some(id) => id.clone(),
        None => return None, // Notification — no response needed
    };

    let params = req.params.as_ref().cloned().unwrap_or(json!({}));

    match req.method.as_str() {
        "initialize" => {
            let instructions = build_instructions();
            Some(JsonRpcResponse::success(
                id,
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "treeline",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": instructions
                }),
            ))
        }

        "tools/list" => Some(JsonRpcResponse::success(id, tool_definitions(caller))),

        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));

            match execute_tool(tool_name, &arguments, caller) {
                Ok(result) => Some(JsonRpcResponse::success(
                    id,
                    json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string())
                        }]
                    }),
                )),
                Err(err) => Some(JsonRpcResponse::tool_error(id, err)),
            }
        }

        _ => {
            // Unknown method — return method not found per JSON-RPC spec
            Some(JsonRpcResponse::error(
                id,
                -32601,
                format!("Method not found: {}", req.method),
            ))
        }
    }
}

// =============================================================================
// Entry point
// =============================================================================

/// Run the MCP server on STDIO
pub fn run() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();

        // Skip empty lines
        if line.is_empty() {
            continue;
        }

        // Parse JSON-RPC request
        let req: JsonRpcRequest = match serde_json::from_str(line) {
            Ok(req) => req,
            Err(e) => {
                // Parse error
                let resp =
                    JsonRpcResponse::error(Value::Null, -32700, format!("Parse error: {}", e));
                let output = serde_json::to_string(&resp)?;
                writeln!(stdout, "{}", output)?;
                stdout.flush()?;
                continue;
            }
        };

        // Handle request
        if let Some(resp) = handle_request(&req, Caller::ThisComputer) {
            let output = serde_json::to_string(&resp)?;
            writeln!(stdout, "{}", output)?;
            stdout.flush()?;
        }
    }

    Ok(())
}
