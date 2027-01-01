//! Hub commands - link, unlink, push, pull, status
//!
//! Manages remote hub connections for database push/pull.

use anyhow::{Context, Result};
use clap::Subcommand;
use colored::Colorize;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use treeline_core::config::HubConfig;
use treeline_core::services::hub_client::{
    ConflictDescription, ConflictKind, ConflictResolution, DataSummary, Decision, DeviceCodeLink,
    DeviceCodeLinkOutcome, PullOutcome, PushOutcome, RowConflict, SyncSide, WatchEvent,
    WatchObserver, WatchOptions,
};
use treeline_core::services::HubClient;

use super::{get_context, get_treeline_dir};

#[derive(Subcommand)]
pub enum HubCommands {
    /// Link this device to a hub.
    ///
    /// Uses the device-code OAuth flow: prints a verification URL that you
    /// open in a browser, paste your hub's master token to authorize, and
    /// the CLI finishes automatically. This device gets its own scoped
    /// device token; nothing privileged is stored locally.
    Link {
        /// URL of the hub to link to
        /// (e.g. https://my-hub.fly.dev or http://localhost:4242).
        #[arg(long)]
        url: String,
        /// Override the device name (defaults to the OS hostname).
        #[arg(long)]
        name: Option<String>,
    },

    /// Unlink from the remote hub
    Unlink,

    /// Push local database to the hub
    Push {
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Force push — skip conflict detection, overwrite hub
        #[arg(long)]
        force: bool,
    },

    /// Pull latest database from the hub
    Pull {
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Also if this device has changes that aren't on the hub. They're dropped, after a
        /// backup.
        #[arg(long)]
        force: bool,
    },

    /// Show hub connection status
    Status {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Show row-level detail of sync conflicts with the hub
    Conflicts {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Resolve sync conflicts by choosing which side wins.
    ///
    /// The losing side only loses the conflicting values — its
    /// non-conflicting changes still merge into the result. If they can't be
    /// merged at all, keep one side with --replace, or go back to a backup.
    Resolve {
        /// Which side wins conflicting values
        #[arg(value_parser = ["local", "hub"], required_unless_present = "backup")]
        side: Option<String>,
        /// Merge nothing: this side replaces the other, after a backup
        #[arg(long)]
        replace: bool,
        /// Go back to this backup, here and on the hub ('tl backup list' shows them)
        #[arg(long, value_name = "NAME", conflicts_with_all = ["side", "replace"])]
        backup: Option<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Watch for local changes and push/pull automatically
    Watch {
        /// Seconds to wait after last change before pushing (default: 5)
        #[arg(long, default_value = "5")]
        debounce: u64,
        /// Seconds between hub poll checks for incoming changes (default: 15)
        #[arg(long, default_value = "15")]
        poll: u64,
    },

    /// Manage OAuth tokens issued by this hub
    Tokens {
        #[command(subcommand)]
        command: TokensCommands,
    },
}

#[derive(Subcommand)]
pub enum TokensCommands {
    /// List the apps and devices that can access this hub
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Cut off an app or device: removes all of its tokens, so it has to be
    /// approved again to reconnect
    Revoke {
        /// The ID shown by `tokens list` (or any unique start of the client
        /// ID, or of one of its access tokens)
        prefix: String,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: HubCommands) -> Result<()> {
    match command {
        HubCommands::Link { url, name } => run_link(&url, name.as_deref()),
        HubCommands::Unlink => run_unlink(),
        HubCommands::Push { json, force } => run_push(json, force),
        HubCommands::Pull { json, force } => run_pull(json, force),
        HubCommands::Status { json } => run_status(json),
        HubCommands::Conflicts { json } => run_conflicts(json),
        HubCommands::Resolve {
            side,
            replace,
            backup,
            json,
        } => run_resolve(side, replace, backup, json),
        HubCommands::Watch { debounce, poll } => run_watch(debounce, poll),
        HubCommands::Tokens { command } => run_tokens(command),
    }
}

fn run_tokens(command: TokensCommands) -> Result<()> {
    match command {
        TokensCommands::List { json } => run_tokens_list(json),
        TokensCommands::Revoke { prefix, json } => run_tokens_revoke(&prefix, json),
    }
}

fn run_tokens_list(json: bool) -> Result<()> {
    use treeline_core::services::oauth::OAuthStore;
    let store = OAuthStore::new(get_treeline_dir());
    let clients = store
        .list_active_clients()
        .context("Failed to read OAuth state")?;

    if json {
        println!("{}", serde_json::to_string_pretty(&clients)?);
        return Ok(());
    }

    if clients.is_empty() {
        eprintln!("No apps or devices can access this hub.");
        return Ok(());
    }

    use comfy_table::{Cell, Table};
    let mut table = Table::new();
    table.set_header(vec!["ID", "Name", "Scopes", "Last token", "Access until"]);
    for c in &clients {
        table.add_row(vec![
            Cell::new(c.client_id.chars().take(8).collect::<String>()),
            Cell::new(c.name.as_deref().unwrap_or("—")),
            Cell::new(c.scopes.join(", ")),
            Cell::new(c.last_token_issued_at.format("%Y-%m-%d")),
            Cell::new(c.expires_at.format("%Y-%m-%d")),
        ]);
    }
    println!("{}", table);
    eprintln!("Revoke one with: tl hub tokens revoke <ID>");
    Ok(())
}

fn run_tokens_revoke(prefix: &str, json: bool) -> Result<()> {
    use treeline_core::services::oauth::OAuthStore;
    let prefix = prefix.trim();
    if prefix.len() < 4 {
        anyhow::bail!("Give at least 4 characters of the ID shown by `tl hub tokens list`.");
    }
    let store = OAuthStore::new(get_treeline_dir());

    // Match the client ID, or an access token's prefix (what older versions
    // of `tokens list` showed). Either way the whole client is revoked:
    // removing only an access token would let it refresh straight back in.
    let mut ids: Vec<String> = store
        .list_active_clients()
        .context("Failed to read OAuth state")?
        .into_iter()
        .filter(|c| c.client_id.starts_with(prefix))
        .map(|c| c.client_id)
        .collect();
    ids.extend(
        store
            .list_tokens()
            .context("Failed to read OAuth state")?
            .into_iter()
            .filter(|t| {
                t.access_token_prefix.starts_with(prefix)
                    || prefix.starts_with(&t.access_token_prefix)
            })
            .map(|t| t.client_id),
    );
    ids.sort();
    ids.dedup();

    let client_id = match ids.as_slice() {
        [one] => one.clone(),
        [] => anyhow::bail!(
            "No app or device with access matches '{}'. See `tl hub tokens list`.",
            prefix
        ),
        _ => anyhow::bail!(
            "'{}' matches {} apps or devices; give more of the ID.",
            prefix,
            ids.len()
        ),
    };
    let name = store
        .get_client(&client_id)?
        .and_then(|c| c.client_name)
        .unwrap_or_else(|| "unnamed client".to_string());
    store
        .revoke_client(&client_id)
        .context("Failed to revoke access")?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ "revoked": client_id, "name": name })
            )?
        );
    } else {
        eprintln!(
            "{} Revoked {} ({}). It has to be approved again to reconnect.",
            "✓".green(),
            name,
            &client_id[..8.min(client_id.len())]
        );
    }
    Ok(())
}

fn run_link(url: &str, name_override: Option<&str>) -> Result<()> {
    let treeline_dir = get_treeline_dir();
    let device_name = name_override
        .map(|s| s.to_string())
        .unwrap_or_else(default_device_name);

    let flow = DeviceCodeLink::start(url, &device_name)?;

    eprintln!();
    eprintln!("Open this URL to sign in:");
    eprintln!();
    eprintln!("  {}", flow.verification_uri_complete);
    eprintln!();
    if !flow.user_code.is_empty() {
        eprintln!("Code: {}", flow.user_code.bold());
        eprintln!();
    }
    eprintln!("Waiting...");

    loop {
        std::thread::sleep(Duration::from_secs(flow.interval));

        match flow.poll(&treeline_dir)? {
            DeviceCodeLinkOutcome::Pending => continue,
            DeviceCodeLinkOutcome::SlowDown => {
                std::thread::sleep(Duration::from_secs(flow.interval));
                continue;
            }
            DeviceCodeLinkOutcome::Linked { device_name, .. } => {
                eprintln!("{} Linked as \"{}\"", "✓".green(), device_name);
                return Ok(());
            }
            DeviceCodeLinkOutcome::Expired => {
                anyhow::bail!("Device code expired before authorization completed.")
            }
            DeviceCodeLinkOutcome::Denied => anyhow::bail!("Authorization was denied."),
        }
    }
}

/// OS hostname (best-effort), or "Treeline device" as a final fallback.
fn default_device_name() -> String {
    if let Ok(host) = std::env::var("HOST").or_else(|_| std::env::var("HOSTNAME")) {
        if !host.is_empty() {
            return host;
        }
    }
    if let Ok(output) = std::process::Command::new("hostname").output() {
        if output.status.success() {
            let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "Treeline device".to_string()
}

fn run_unlink() -> Result<()> {
    let treeline_dir = get_treeline_dir();

    if HubConfig::load(&treeline_dir)?.is_none() {
        eprintln!("Not linked to any hub.");
        return Ok(());
    }

    HubConfig::remove(&treeline_dir)?;

    eprintln!("{} Unlinked from hub", "✓".green());
    Ok(())
}

fn run_conflicts(json: bool) -> Result<()> {
    let ctx = get_context()?;
    let client = HubClient::new(get_treeline_dir());

    if !json {
        eprintln!("Comparing local and hub state...");
    }
    let report = client.conflict_report(&ctx, false)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    if let Some(choice) = &report.whole_choice {
        let describe = |side: &DataSummary| {
            let changes = side.changes.map_or(String::new(), |changes| {
                format!(", {changes} changes since the last sync")
            });
            format!(
                "{} accounts, {} transactions{changes}",
                side.accounts, side.transactions
            )
        };
        if choice.synced_before {
            eprintln!("This device and the hub both changed, and merging them doesn't work.");
        } else {
            eprintln!("This device and the hub haven't synced before, and both may have data.");
        }
        eprintln!("  This device: {}", describe(&choice.local));
        eprintln!(
            "  Hub:         {}",
            choice.hub.as_ref().map_or_else(
                || "encrypted with a different password".to_string(),
                describe
            )
        );
        eprintln!();
        print_whole_choice(choice.synced_before);
        return Ok(());
    }

    if report.total_conflicts == 0 {
        eprintln!(
            "{} No conflicts — local and hub changes merge cleanly.",
            "✓".green()
        );
        return Ok(());
    }

    eprintln!(
        "{} {} conflict(s) vs hub {}",
        "Conflict:".red().bold(),
        report.total_conflicts,
        &report.hub_hash[..report.hub_hash.len().min(12)]
    );
    eprintln!(
        "Non-conflicting changes merge cleanly either way: {} local-only, {} hub-only.",
        report.local_only_changes, report.hub_only_changes
    );

    for table in &report.tables {
        eprintln!();
        eprintln!("{}", table.table.bold());
        for conflict in &table.conflicts {
            match conflict {
                RowConflict::Modified { key, columns } => {
                    eprintln!("  row {}", key);
                    for col in columns {
                        eprintln!(
                            "    {}: local {} | hub {} (was {})",
                            col.column.cyan(),
                            col.local,
                            col.hub,
                            col.base
                        );
                    }
                }
                RowConflict::BothAdded { local_row, hub_row } => {
                    eprintln!("  both added: local {} | hub {}", local_row, hub_row);
                }
                RowConflict::DeleteVsModify {
                    deleted_by,
                    deleted_row,
                    modified_row,
                } => {
                    let (del_side, mod_side) = match deleted_by {
                        Some(SyncSide::Local) => ("this device", "hub"),
                        Some(SyncSide::Hub) => ("hub", "this device"),
                        None => ("one side", "the other"),
                    };
                    eprintln!(
                        "  deleted on {} {} | modified on {} {}",
                        del_side, deleted_row, mod_side, modified_row
                    );
                }
            }
        }
    }

    eprintln!();
    eprintln!("Resolve with:");
    eprintln!("  tl hub resolve local   (conflicting values take this device's version)");
    eprintln!("  tl hub resolve hub     (conflicting values take the hub's version)");
    Ok(())
}

fn print_whole_choice(synced_before: bool) {
    eprintln!("Choose which to keep. The other is replaced, after a backup:");
    eprintln!("  tl hub resolve hub --replace     (use the hub's data on this device)");
    eprintln!("  tl hub resolve local --replace   (replace the hub's data with this device's)");
    if synced_before {
        eprintln!("Or go back to a backup, here and on the hub:");
        eprintln!("  tl hub resolve --backup <name>   ('tl backup list' shows them)");
    }
}

fn print_cant_merge(hub_hash: &str, reason: &str, json: bool) -> Result<()> {
    if json {
        let said = serde_json::json!({
            "status": "cant_merge",
            "hub_hash": hub_hash,
            "reason": reason,
        });
        println!("{}", serde_json::to_string_pretty(&said)?);
        return Ok(());
    }
    eprintln!(
        "{} This device and the hub both changed, and merging them doesn't work: {reason}",
        "Nothing was changed.".yellow().bold()
    );
    eprintln!("See what each has with 'tl hub conflicts'.");
    eprintln!();
    print_whole_choice(true);
    Ok(())
}

fn run_resolve(
    side: Option<String>,
    replace: bool,
    backup: Option<String>,
    json: bool,
) -> Result<()> {
    let side = side.unwrap_or_default();
    let keep = match side.as_str() {
        "local" => ConflictResolution::KeepLocal,
        _ => ConflictResolution::KeepHub,
    };
    let decision = match backup {
        Some(backup) => Decision::Restore { backup },
        None if replace => Decision::Replace { keep },
        None => Decision::Merge { winner: keep },
    };
    let ctx = get_context()?;
    let client = HubClient::new(get_treeline_dir());

    if !json {
        match &decision {
            Decision::Restore { backup } => eprintln!("Going back to {backup}..."),
            _ => eprintln!("Resolving in favor of {}...", side),
        }
    }
    let outcome = client.decide(&ctx, &decision)?;

    match outcome {
        PushOutcome::AutoMerged { bytes, hash } | PushOutcome::Pushed { bytes, hash } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "resolved",
                        "bytes_uploaded": bytes,
                        "hash": hash,
                    }))?
                );
            } else {
                let how = match &decision {
                    Decision::Merge { .. } => {
                        format!("merged and pushed (conflicting values from {side})")
                    }
                    Decision::Replace { .. } => "the hub now has this device's data".to_string(),
                    Decision::Restore { .. } => {
                        "this device and the hub now have the data from the backup".to_string()
                    }
                };
                eprintln!("{} Resolved: {how}, {}", "✓".green(), format_bytes(bytes));
            }
        }
        PushOutcome::NoChanges => {
            if json {
                println!("{}", serde_json::json!({ "status": "no_changes" }));
            } else {
                eprintln!("{} Nothing to resolve — already in sync.", "✓".green());
            }
        }
        PushOutcome::TookHubData { bytes, hash } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "took_hub_data",
                        "bytes_downloaded": bytes,
                        "hash": hash,
                    }))?
                );
            } else {
                eprintln!("{} This device now has the hub's data.", "✓".green());
            }
        }
        PushOutcome::CantMerge { hub_hash, reason } => print_cant_merge(&hub_hash, &reason, json)?,
        PushOutcome::Conflict { .. } | PushOutcome::NoBaseSnapshot { .. } => {
            anyhow::bail!("Unexpected conflict outcome while resolving — please retry.");
        }
    }
    Ok(())
}

fn run_push(json: bool, force: bool) -> Result<()> {
    let treeline_dir = get_treeline_dir();
    let ctx = get_context()?;
    let client = HubClient::new(treeline_dir.clone());

    if !json {
        eprintln!("Pushing to hub...");
    }

    let outcome = client.push(&ctx, force)?;
    let hub_url = HubConfig::load(&treeline_dir)?
        .map(|h| h.url)
        .unwrap_or_default();

    match outcome {
        PushOutcome::Pushed { bytes, hash } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "ok",
                        "bytes_uploaded": bytes,
                        "hash": hash,
                    }))?
                );
            } else {
                eprintln!(
                    "{} Pushed {} to {}",
                    "✓".green(),
                    format_bytes(bytes),
                    hub_url
                );
            }
        }
        PushOutcome::AutoMerged { bytes, hash } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "auto_merged",
                        "bytes_uploaded": bytes,
                        "hash": hash,
                    }))?
                );
            } else {
                eprintln!(
                    "{} Hub had diverged — auto-merged and pushed {} to {}",
                    "✓".green(),
                    format_bytes(bytes),
                    hub_url
                );
            }
        }
        PushOutcome::Conflict {
            hub_hash,
            conflicts,
        } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "conflict",
                        "hub_hash": hub_hash,
                        "conflicts": conflicts,
                    }))?
                );
            } else {
                print_conflicts(&conflicts);
                eprintln!();
                eprintln!("Inspect with 'tl hub conflicts', then resolve:");
                eprintln!(
                    "  tl hub resolve local   (conflicting values take this device's version)"
                );
                eprintln!("  tl hub resolve hub     (conflicting values take the hub's version)");
            }
        }
        PushOutcome::NoBaseSnapshot { hub_hash } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "no_base_snapshot",
                        "hub_hash": hub_hash,
                    }))?
                );
            } else {
                eprintln!(
                    "{} The hub already has data, and hasn't synced with this device before.",
                    "Nothing was pushed.".yellow().bold()
                );
                eprintln!("See what each has with 'tl hub conflicts'.");
                eprintln!();
                print_whole_choice(false);
            }
        }
        PushOutcome::CantMerge { hub_hash, reason } => print_cant_merge(&hub_hash, &reason, json)?,
        PushOutcome::TookHubData { .. } => unreachable!("a push never pulls"),
        PushOutcome::NoChanges => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "no_changes",
                    }))?
                );
            } else {
                eprintln!("{} Already up to date.", "✓".green());
            }
        }
    }

    Ok(())
}

fn run_pull(json: bool, force: bool) -> Result<()> {
    let treeline_dir = get_treeline_dir();
    let client = HubClient::new(treeline_dir.clone());

    if !json {
        eprintln!("Pulling from hub...");
    }

    let pulled = match force {
        true => Some(client.pull()?),
        false => client.pull_if_synced(get_context)?,
    };
    let Some(PullOutcome { bytes, .. }) = pulled else {
        if json {
            println!("{}", serde_json::json!({ "status": "unsynced_changes" }));
        } else {
            eprintln!(
                "{} This device has changes that aren't on the hub yet.",
                "Nothing was pulled.".yellow().bold()
            );
            eprintln!("  tl hub push           (combine them with what's on the hub)");
            eprintln!(
                "  tl hub pull --force   (drop them, after a backup, and use the hub's data)"
            );
        }
        std::process::exit(1);
    };
    let hub_url = HubConfig::load(&treeline_dir)?
        .map(|h| h.url)
        .unwrap_or_default();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "status": "ok",
                "bytes_downloaded": bytes,
            }))?
        );
    } else {
        eprintln!(
            "{} Pulled {} from {}",
            "✓".green(),
            format_bytes(bytes),
            hub_url
        );
    }

    Ok(())
}

fn run_status(json: bool) -> Result<()> {
    let treeline_dir = get_treeline_dir();

    match HubConfig::load(&treeline_dir)? {
        None => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "linked": false,
                    }))?
                );
            } else {
                eprintln!("Not linked to any hub.");
                eprintln!("Run 'tl hub link --url <url>' to connect.");
            }
        }
        Some(hub) => {
            // Check if hub is reachable
            let reachable = reqwest::blocking::Client::new()
                .get(format!("{}/health", hub.url))
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .map(|r| r.status().is_success())
                .unwrap_or(false);

            if json {
                let result = serde_json::json!({
                    "linked": true,
                    "url": hub.url,
                    "reachable": reachable,
                    "last_push": hub.last_push,
                    "last_pull": hub.last_pull,
                });
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                eprintln!("{} {}", "Hub:".bold(), hub.url);
                eprintln!(
                    "{} {}",
                    "Status:".bold(),
                    if reachable {
                        "reachable".green().to_string()
                    } else {
                        "unreachable".red().to_string()
                    }
                );
                eprintln!(
                    "{} {}",
                    "Last push:".bold(),
                    hub.last_push
                        .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                        .unwrap_or_else(|| "never".to_string())
                );
                eprintln!(
                    "{} {}",
                    "Last pull:".bold(),
                    hub.last_pull
                        .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                        .unwrap_or_else(|| "never".to_string())
                );
            }
        }
    }

    Ok(())
}

fn run_watch(debounce_secs: u64, poll_secs: u64) -> Result<()> {
    let treeline_dir = get_treeline_dir();
    let ctx = get_context().context("Failed to unlock database")?;
    let client = HubClient::new(treeline_dir);

    let opts = WatchOptions {
        debounce: Duration::from_secs(debounce_secs),
        poll: Duration::from_secs(poll_secs),
        ..Default::default()
    };

    // Ctrl+C terminates the process; the watch loop's stop flag is here for
    // the desktop integration (which signals stop on app quit).
    let stop = Arc::new(AtomicBool::new(false));

    eprintln!(
        "Watching for changes (debounce: {}s, poll: {}s). Press Ctrl+C to stop.",
        debounce_secs, poll_secs
    );

    let mut observer = StderrWatchObserver;
    client.watch(&ctx, opts, &mut observer, stop)
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn print_conflicts(conflicts: &[ConflictDescription]) {
    eprintln!(
        "{} {} conflicting changes:",
        "Conflicts:".red().bold(),
        conflicts.len()
    );
    for c in conflicts {
        let kind_label = match c.kind {
            ConflictKind::ModifiedSameColumns => "modified same columns",
            ConflictKind::BothAdded => "both sides added",
            ConflictKind::DeletedVsModified => "deleted vs. modified",
        };
        eprintln!("  {} ({}): {}", c.table.bold(), kind_label, c.detail);
    }
}

/// Watch observer that prints events to stderr in a format consistent with
/// the rest of the CLI (one-line `[watch] ...` updates).
struct StderrWatchObserver;

impl WatchObserver for StderrWatchObserver {
    fn on_event(&mut self, event: WatchEvent) {
        match event {
            WatchEvent::Started { hub_url } => {
                eprintln!("[watch] Hub: {}", hub_url);
            }
            WatchEvent::Ready => {
                eprintln!("[watch] Ready.");
            }
            WatchEvent::LocalChangeDetected => {
                eprintln!("[watch] Local change detected, debouncing...");
            }
            WatchEvent::Pushing => {
                eprintln!("[watch] Pushing...");
            }
            WatchEvent::Pushed { bytes } => {
                eprintln!("[watch] {} Pushed {}", "✓".green(), format_bytes(bytes));
            }
            WatchEvent::AutoMerged { bytes } => {
                eprintln!(
                    "[watch] {} Auto-merged and pushed {}",
                    "✓".green(),
                    format_bytes(bytes)
                );
            }
            WatchEvent::Pulling => {
                eprintln!("[watch] Hub changed, pulling...");
            }
            WatchEvent::Pulled { bytes } => {
                eprintln!("[watch] {} Pulled {}", "✓".green(), format_bytes(bytes));
            }
            WatchEvent::Conflict {
                hub_hash,
                conflicts,
            } => {
                eprintln!(
                    "[watch] {} {} conflicts vs hub hash {}. Inspect with 'tl hub conflicts', resolve with 'tl hub resolve local|hub'.",
                    "Conflict:".red().bold(),
                    conflicts,
                    &hub_hash[..hub_hash.len().min(12)]
                );
            }
            WatchEvent::NoBaseSnapshot { .. } => {
                eprintln!(
                    "[watch] {} The hub already has data, and hasn't synced with this device before. Choose which to keep with 'tl hub resolve local|hub'.",
                    "Conflict:".red().bold()
                );
            }
            WatchEvent::CantMerge { reason, .. } => {
                eprintln!(
                    "[watch] {} This device and the hub both changed, and merging them doesn't work: {reason}. Choose which to keep with 'tl hub resolve local|hub --replace'.",
                    "Conflict:".red().bold()
                );
            }
            WatchEvent::Error { message } => {
                eprintln!("[watch] {} {}", "Error:".red(), message);
            }
            WatchEvent::Stopped => {
                eprintln!("[watch] Stopped.");
            }
        }
    }
}
