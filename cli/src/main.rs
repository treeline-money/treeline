//! Treeline CLI - Personal finance in your terminal

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

mod commands;
mod output;

use commands::{
    backup, compact, demo, doctor, encrypt, holdings, hub, import, mcp, plugin, plugin_run, query,
    schema, serve, setup, status, sync, tag, update,
};

/// Treeline - personal finance in your terminal
#[derive(Parser)]
#[command(name = "tl", version, about, long_about = None, after_help = "Docs: https://docs.treeline.money\nAgents: query cookbook at https://docs.treeline.money/ai-agents/query-cookbook/")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Show account status and summary
    Status {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Sync accounts and transactions from integrations
    Sync {
        /// Integration name (optional, syncs all if not specified)
        integration: Option<String>,
        /// Preview changes without applying
        #[arg(long)]
        dry_run: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Custom lookback window in days (overrides default 7-day incremental / 90-day initial)
        #[arg(long)]
        lookback_days: Option<i64>,
    },

    /// Import transactions from a CSV file
    Import {
        /// Path to CSV file (use "-" for stdin)
        file: String,
        /// Account ID (UUID) or name to import into
        #[arg(short, long)]
        account: String,
        /// CSV column name for dates
        #[arg(long)]
        date_column: Option<String>,
        /// CSV column name for amounts
        #[arg(long)]
        amount_column: Option<String>,
        /// CSV column name for descriptions
        #[arg(long)]
        description_column: Option<String>,
        /// CSV column name for debits (alternative to amount)
        #[arg(long)]
        debit_column: Option<String>,
        /// CSV column name for credits (alternative to amount)
        #[arg(long)]
        credit_column: Option<String>,
        /// CSV column name for running balance (creates balance snapshots)
        #[arg(long)]
        balance_column: Option<String>,
        /// CSV column whose text becomes a tag, such as the bank's category
        #[arg(long)]
        category_column: Option<String>,
        /// Negate all amounts, or =false to leave them. Without this and
        /// --debit-negative, Treeline works out the signs of cards and debits
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        flip_signs: Option<bool>,
        /// Negate positive debit values, or =false to leave them
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        debit_negative: Option<bool>,
        /// Skip N rows before the header row [default: found automatically]
        #[arg(long)]
        skip_rows: Option<u32>,
        /// Number format: us (1,234.56), eu (1.234,56), eu_space (1 234,56)
        /// [default: found automatically]
        #[arg(long, value_parser = ["us", "eu", "eu_space"])]
        number_format: Option<String>,
        /// Known balance, to work out the balance of each day in the file.
        /// For a credit card or loan, what you owe
        #[arg(long, allow_negative_numbers = true)]
        anchor_balance: Option<f64>,
        /// Date of anchor balance (YYYY-MM-DD, required with --anchor-balance)
        #[arg(long)]
        anchor_date: Option<String>,
        /// Import only the transactions. Otherwise balances that don't agree
        /// with the file, for the days it covers, are replaced
        #[arg(long)]
        keep_balances: bool,
        /// Use a saved import profile
        #[arg(long)]
        profile: Option<String>,
        /// Save settings as a named profile after import
        #[arg(long)]
        save_profile: Option<String>,
        /// Create the account if it doesn't exist
        #[arg(long)]
        create_if_not_exists: bool,
        /// Account type (used with --create-if-not-exists, e.g. depository, credit)
        #[arg(long)]
        account_type: Option<String>,
        /// Currency code (used with --create-if-not-exists, default: the one from Settings)
        #[arg(long)]
        currency: Option<String>,
        /// Preview without importing
        #[arg(long)]
        dry_run: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Execute SQL query against the database
    #[command(alias = "sql")]
    Query {
        /// SQL query to execute
        sql: Option<String>,
        /// Read SQL from file
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Output format
        #[arg(long, default_value = "table")]
        format: String,
        /// Output as JSON (shorthand for --format json)
        #[arg(long)]
        json: bool,
        /// Allow write operations (INSERT, UPDATE, DELETE, etc). Without this flag, the database is opened read-only.
        #[arg(long)]
        allow_writes: bool,
        /// Say how many rows a write would change, without changing anything. It's tried on a temporary copy.
        #[arg(long, conflicts_with = "allow_writes")]
        preview: bool,
    },

    /// Show database schema (tables, views, columns)
    Schema {
        /// Show only a specific table or view (use schema.table for plugin tables, e.g. plugin_budget.categories)
        table: Option<String>,
        /// Include plugin schemas
        #[arg(long)]
        plugins: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Apply tags to transactions
    Tag {
        /// Comma-separated tags to apply
        tags: String,
        /// Transaction IDs to tag
        #[arg(long, value_delimiter = ',')]
        ids: Vec<String>,
        /// Replace existing tags instead of appending
        #[arg(long)]
        replace: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Manage backups
    Backup {
        #[command(subcommand)]
        command: backup::BackupCommands,
    },

    /// Show or change which accounts collect investment holdings
    Holdings {
        #[command(subcommand)]
        command: Option<holdings::HoldingsCommands>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Compact the database
    Compact {
        /// Skip creating safety backup
        #[arg(long)]
        skip_backup: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Run database health checks
    Doctor {
        /// Show verbose output
        #[arg(long, short)]
        verbose: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Encrypt the database
    Encrypt {
        /// Subcommand (status) or encrypt the database
        #[command(subcommand)]
        command: Option<encrypt::EncryptCommands>,
        /// Password for encryption
        #[arg(short, long)]
        password: Option<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Decrypt the database
    Decrypt {
        /// Password for decryption
        #[arg(short, long)]
        password: Option<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Manage demo mode
    Demo {
        #[command(subcommand)]
        command: Option<demo::DemoCommands>,
    },

    /// Set up integrations (SimpleFIN, Lunchflow)
    Setup {
        #[command(subcommand)]
        command: Option<setup::SetupCommands>,
    },

    /// Manage plugins
    Plugin {
        #[command(subcommand)]
        command: plugin::PluginCommands,
    },

    /// Update to the latest version
    Update {
        /// Skip confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
        /// Only check for updates, don't install
        #[arg(long)]
        check: bool,
    },

    /// Start MCP (Model Context Protocol) server on STDIO
    Mcp,

    /// Link to a hub and push/pull your database between devices
    Hub {
        #[command(subcommand)]
        command: hub::HubCommands,
    },

    /// Run a hub: HTTP server for device push/pull and remote MCP
    Serve {
        /// Host to bind to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Port to bind to (0 picks a free one)
        #[arg(long, default_value = "4242")]
        port: u16,
        /// How much memory one question of an AI can use, like 500MB (default: 70% of what there is)
        #[arg(long, env = "TL_HUB_MEMORY_LIMIT")]
        memory_limit: Option<String>,
    },

    /// What an installed plugin brings, such as `tl goals progress`
    #[command(external_subcommand)]
    OfPlugin(Vec<String>),
}

fn main() -> ExitCode {
    // The plugins are only known here, so their commands are added to the help.
    let command = Cli::command().before_help(plugin_run::list().unwrap_or_default());
    let matches = command.get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    // Check if this is a command that shouldn't show update notifications
    let is_update_command = matches!(
        cli.command,
        Commands::Update { .. } | Commands::Mcp | Commands::Serve { .. }
    );

    let result = run(cli);

    match result {
        Ok(()) => {
            // Check for updates after successful commands (except update itself)
            if !is_update_command {
                update::maybe_notify_update();
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            // With what caused it. "Failed to match the databases" alone doesn't help.
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Status { json } => status::run(json),
        Commands::Sync {
            integration,
            dry_run,
            json,
            lookback_days,
        } => sync::run(integration, dry_run, json, lookback_days),
        Commands::Import {
            file,
            account,
            date_column,
            amount_column,
            description_column,
            debit_column,
            credit_column,
            balance_column,
            category_column,
            flip_signs,
            debit_negative,
            skip_rows,
            number_format,
            anchor_balance,
            anchor_date,
            keep_balances,
            create_if_not_exists,
            account_type,
            currency,
            profile,
            save_profile,
            dry_run,
            json,
        } => import::run(
            &file,
            &account,
            date_column.as_deref(),
            amount_column.as_deref(),
            description_column.as_deref(),
            debit_column.as_deref(),
            credit_column.as_deref(),
            balance_column.as_deref(),
            category_column.as_deref(),
            flip_signs,
            debit_negative,
            skip_rows,
            number_format.as_deref(),
            anchor_balance,
            anchor_date.as_deref(),
            keep_balances,
            create_if_not_exists,
            account_type.as_deref(),
            currency.as_deref(),
            profile.as_deref(),
            save_profile.as_deref(),
            dry_run,
            json,
        ),
        Commands::Query {
            sql,
            file,
            format,
            json,
            allow_writes,
            preview,
        } => {
            let fmt = if json { "json".to_string() } else { format };
            query::run(sql.as_deref(), file.as_deref(), &fmt, allow_writes, preview)
        }
        Commands::Schema {
            table,
            plugins,
            json,
        } => schema::run(table.as_deref(), plugins, json),
        Commands::Tag {
            tags,
            ids,
            replace,
            json,
        } => tag::run(&tags, ids, replace, json),
        Commands::Backup { command } => backup::run(command),
        Commands::Holdings { command, json } => holdings::run(command, json),
        Commands::Compact { skip_backup, json } => compact::run(skip_backup, json),
        Commands::Doctor { verbose, json } => doctor::run(verbose, json),
        Commands::Encrypt {
            command,
            password,
            json,
        } => encrypt::run(command, password, json),
        Commands::Decrypt { password, json } => encrypt::run_decrypt(password, json),
        Commands::Demo { command } => demo::run(command),
        Commands::Setup { command } => setup::run(command),
        Commands::Plugin { command } => plugin::run(command),
        Commands::Update { yes, check } => update::run(yes, check),
        Commands::Mcp => mcp::run(),
        Commands::Hub { command } => hub::run(command),
        Commands::Serve {
            host,
            port,
            memory_limit,
        } => serve::run(&host, port, memory_limit.as_deref()),
        Commands::OfPlugin(args) => match plugin_run::run(&args)? {
            true => Ok(()),
            false => {
                let message = format!("unrecognized subcommand '{}'", args[0]);
                let kind = clap::error::ErrorKind::InvalidSubcommand;
                Cli::command().error(kind, message).exit()
            }
        },
    }
}
