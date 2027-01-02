//! Hub service - manages database sync for hub operations
//!
//! Handles accepting pushed databases, serving pulls, and
//! token-based authentication for the hub server.
//!
//! The hub treats sync bundles as opaque blobs — it doesn't
//! need to open or understand the contents to accept pushes
//! or serve pulls.
//!
//! Conflict detection uses SHA-256 hashes of the database file.
//! The hub stores the current hash, and clients track which hash
//! they're based on. Pushes are rejected if the hub has changed
//! since the client last synced.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;

use super::plugin::{version_compare, PluginManifest};
use super::replace_database::{self, finish_replacing, follow_note, replace_database, DATABASE};
use crate::adapters::duckdb::{has_unfinished_changes, lock_database, lock_database_shared};
use crate::services::BackupService;

/// Files the producer includes in sync bundles.
/// These are the files that define a Treeline instance's state. The receiver
/// does NOT enforce a positive allowlist — see `is_safe_path` /
/// `DEVICE_LOCAL_DENYLIST` for what the receiver rejects.
const SYNC_FILES: &[&str] = &["treeline.duckdb", "encryption.json", "settings.json"];

/// Directories the producer includes in sync bundles (recursive).
const SYNC_DIRS: &[&str] = &["plugins"];

/// `settings.json` paths whose values sync across devices ("bundle wins" on
/// receive). Anything not under one of these prefixes is treated as
/// per-device: kept local if already set, bootstrapped from the bundle only
/// when the local key is missing.
///
/// **When adding a new shared setting**, add its path here. Otherwise the
/// new field defaults to per-device behavior.
const SHARED_SETTING_PATHS: &[&str] = &[
    "app.currency",
    "app.experimentalFeatures",
    "plugins",
    "disabledPlugins",
    "importProfiles",
];

/// Files that must never be overwritten by a bundle, regardless of what the
/// producer chose to include. These are device-local: hub credentials, the
/// hub's own sync metadata, the DuckDB lock file, the local 3-way-merge
/// snapshot, and the legacy per-device log database. Defense in depth — a
/// correct producer won't include any of these, but the receiver enforces it
/// anyway. `logs.duckdb` is no longer written, but old installs still have one
/// on disk and it must never ride along in a bundle.
const DEVICE_LOCAL_DENYLIST: &[&str] = &[
    "hub.json",
    "hub-token",
    "hub-sync.json",
    "treeline.duckdb.lock",
    replace_database::COMMON,
    replace_database::NEXT_COMMON,
    "logs.duckdb",
    replace_database::NOTE,
];

/// How a hub without a database answers a pull. Devices look for these words.
pub(crate) const NO_HUB_DATABASE: &str = "No database on hub yet";

/// Where the master hub token came from at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// `TL_HUB_TOKEN` — the operator chose it, so it is never printed.
    Env,
    /// An existing token file from a previous run.
    File(PathBuf),
    /// Generated just now (first run); printed once so the operator can copy it.
    Generated(PathBuf),
}

/// Hub service for managing database sync
pub struct HubService {
    treeline_dir: PathBuf,
    db_filename: String,
}

/// Result of attempting a push
#[derive(Debug, Serialize)]
#[serde(tag = "status")]
pub enum PushOutcome {
    /// Push accepted, no conflict
    #[serde(rename = "ok")]
    Accepted {
        backup_name: Option<String>,
        bytes_received: u64,
        new_hash: String,
    },
    /// Push rejected — hub has changed since client last synced
    #[serde(rename = "conflict")]
    Conflict { hub_hash: String },
}

/// Hub sync metadata — stored in hub-sync.json on the hub
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HubSyncMeta {
    /// SHA-256 hash of the current database file
    pub current_hash: Option<String>,
}

/// Sync bundle — a zip archive containing the allowlisted files/dirs
pub struct SyncBundle;

impl SyncBundle {
    /// Create a sync bundle from a treeline directory.
    ///
    /// Holds a shared lock on `treeline.duckdb.lock` while reading, so a
    /// concurrent DuckDB write (which takes the lock exclusively per-op)
    /// can't checkpoint underneath us and produce a torn database inside
    /// the bundle.
    pub fn create(treeline_dir: &Path) -> Result<Vec<u8>> {
        finish_replacing(treeline_dir)?;
        let _lock = lock_database_shared(&treeline_dir.join(DATABASE))?;
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

            // Add individual files
            for filename in SYNC_FILES {
                let path = treeline_dir.join(filename);
                if path.exists() {
                    zip.start_file(*filename, options)?;
                    let mut f = fs::File::open(&path)?;
                    let mut contents = Vec::new();
                    f.read_to_end(&mut contents)?;
                    zip.write_all(&contents)?;
                }
            }

            // Add directories recursively
            for dir_name in SYNC_DIRS {
                let dir_path = treeline_dir.join(dir_name);
                if dir_path.is_dir() {
                    add_dir_to_zip(&mut zip, &dir_path, dir_name, options)?;
                }
            }

            zip.finish()?;
        }
        Ok(buf)
    }

    /// Read the raw `treeline.duckdb` bytes out of a bundle without
    /// extracting it. Returns `None` if the bundle carries no database.
    /// Reading the full entry also verifies it against the zip's CRC-32,
    /// so a torn upload fails here rather than being silently accepted.
    pub fn db_entry_bytes(data: &[u8]) -> Result<Option<Vec<u8>>> {
        Self::entry_bytes(data, "treeline.duckdb")
    }

    /// Fails if the database in here has a password, but not what's needed to open it.
    pub(crate) fn check_can_be_opened(data: &[u8]) -> Result<()> {
        let Some(database) = Self::db_entry_bytes(data)? else {
            return Ok(());
        };
        let encryption = Self::entry_bytes(data, "encryption.json")?;
        replace_database::check_can_be_opened(&database, encryption.as_deref())
    }

    fn entry_bytes(data: &[u8], name: &str) -> Result<Option<Vec<u8>>> {
        let cursor = std::io::Cursor::new(data);
        let mut archive = zip::ZipArchive::new(cursor).context("Failed to read sync bundle")?;
        let result = match archive.by_name(name) {
            Ok(mut entry) => {
                let mut buf = Vec::new();
                entry
                    .read_to_end(&mut buf)
                    .with_context(|| format!("Failed to read {name} from sync bundle"))?;
                Some(buf)
            }
            Err(zip::result::ZipError::FileNotFound) => None,
            Err(e) => return Err(e.into()),
        };
        Ok(result)
    }

    /// Extract a sync bundle into a treeline directory.
    ///
    /// **Receive semantics (asymmetric vs. the producer):**
    ///
    /// - **Top-level files**: the receiver writes whatever the bundle
    ///   contains; it never deletes a top-level file the bundle omits. Path
    ///   safety + `DEVICE_LOCAL_DENYLIST` are enforced.
    /// - **`treeline.duckdb` and `encryption.json`**: replaced together, see
    ///   `replace_database`. Without a password, `encryption.json` goes.
    /// - **`settings.json`**: special-cased. Shared paths
    ///   (`SHARED_SETTING_PATHS`) overwrite the local value; per-device paths
    ///   are kept locally and only bootstrapped from the bundle when the
    ///   local key is missing. If `settings.json` doesn't exist locally, the
    ///   bundle's bytes are written verbatim (first-pull bootstrap).
    /// - **`plugins/<id>/`**: per-plugin replacement. For each plugin id
    ///   present in the bundle, the local `plugins/<id>/` directory is
    ///   cleared before extraction (so upgrades don't leak old files). Local
    ///   plugin directories that aren't in the bundle are left alone —
    ///   uninstalls do NOT propagate. The reasoning: plugins are software
    ///   that may legitimately differ across devices (one spouse uses Goals,
    ///   the other doesn't). A newer version than the bundle's stays too: a
    ///   device that hasn't been updated yet doesn't undo an update.
    ///
    /// Acquires the DuckDB filesystem lock (`treeline.duckdb.lock`) for the
    /// duration of the extraction. This prevents `treeline.duckdb` from
    /// being overwritten while another process holds a DuckDB operation
    /// against it (e.g. the desktop app mid-query, or `tl hub watch` running
    /// alongside an open app).
    pub fn extract(data: &[u8], treeline_dir: &Path) -> Result<()> {
        Self::extract_if_still(None, data, treeline_dir).map(|_| ())
    }

    /// The same, but only if the database there still has this hash. Returns false, and
    /// changes nothing, if something was saved in the meantime.
    pub fn extract_if_still(hash: Option<&str>, data: &[u8], treeline_dir: &Path) -> Result<bool> {
        fs::create_dir_all(treeline_dir)?;
        let database = treeline_dir.join(DATABASE);
        let _lock = lock_database(&database)?;
        if let Some(hash) = hash {
            if has_unfinished_changes(&database) || compute_file_hash(&database)? != hash {
                return Ok(false);
            }
        }

        // Sweep any orphan `.incoming` files left by a prior crashed extract.
        // Any *.incoming in treeline_dir is ours — produced by `atomic_write`
        // and only deleted on the rename step. If we see one, the previous
        // extract didn't reach commit; the live file is the old, intact copy
        // and the staging file should be discarded.
        // Except for the note that says the database was replaced, but not yet
        // what belongs with it.
        follow_note(treeline_dir)?;
        cleanup_orphan_incoming(treeline_dir);

        let cursor = std::io::Cursor::new(data);
        let mut archive = zip::ZipArchive::new(cursor).context("Failed to read sync bundle")?;

        // First pass: scan the bundle to figure out which directories to
        // clear before writing entries. We need this up front so that
        // pre-existing local files don't survive a per-plugin replace.
        let mut bundle_plugin_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let name = entry.name();
            if !is_safe_path(name) || is_denylisted(name) {
                continue;
            }
            if let Some(rest) = name.strip_prefix("plugins/") {
                if let Some(slash) = rest.find('/') {
                    let plugin_id = &rest[..slash];
                    if !plugin_id.is_empty() {
                        bundle_plugin_ids.insert(plugin_id.to_string());
                    }
                }
            }
        }

        // Pre-extract cleanup: per-plugin replace.
        // Skip plugins that are newer here, and those whose bundle content is
        // byte-identical to disk: a rewrite would only churn mtimes, and file
        // watchers (desktop plugin hot-reload) treat that as a real change. Most
        // pulls carry data changes, not plugin changes, so this keeps them quiet.
        let plugins_to_keep = plugins_to_keep(&mut archive, treeline_dir, &bundle_plugin_ids)?;
        for plugin_id in &bundle_plugin_ids {
            if plugins_to_keep.contains(plugin_id) {
                continue;
            }
            let plugin_dir = treeline_dir.join("plugins").join(plugin_id);
            if plugin_dir.exists() {
                fs::remove_dir_all(&plugin_dir)
                    .with_context(|| format!("Failed to clear {}", plugin_dir.display()))?;
            }
        }

        // Second pass: write entries. Defer the database with encryption.json, and
        // settings.json — accumulate the bundle's bytes and apply them at the end.
        // Top-level files are written atomically: a crash mid-write leaves the live
        // file intact and an orphan `.incoming` for the next extract to sweep up.
        let mut database: Option<Vec<u8>> = None;
        let mut encryption: Option<Vec<u8>> = None;
        let mut bundled_settings: Option<Vec<u8>> = None;
        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            let name = file.name().to_string();

            if !is_safe_path(&name) || is_denylisted(&name) {
                continue;
            }

            let for_later = match name.as_str() {
                "treeline.duckdb" => Some(&mut database),
                "encryption.json" => Some(&mut encryption),
                "settings.json" => Some(&mut bundled_settings),
                _ => None,
            };
            if let Some(for_later) = for_later {
                file.read_to_end(for_later.insert(Vec::new()))?;
                continue;
            }

            if let Some(rest) = name.strip_prefix("plugins/") {
                if let Some(slash) = rest.find('/') {
                    if plugins_to_keep.contains(&rest[..slash]) {
                        continue;
                    }
                }
            }

            let target = treeline_dir.join(&name);
            let is_top_level = !name.contains('/');
            if file.is_dir() {
                fs::create_dir_all(&target)?;
            } else if is_top_level {
                let mut buf = Vec::new();
                file.read_to_end(&mut buf)?;
                atomic_write(&target, &buf)?;
            } else {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut outfile = fs::File::create(&target)?;
                std::io::copy(&mut file, &mut outfile)?;
            }
        }

        if let Some(database) = database {
            replace_database(treeline_dir, &database, encryption.as_deref())?;
        }
        if let Some(bytes) = bundled_settings {
            merge_settings_into_local(&bytes, treeline_dir)?;
        }

        Ok(true)
        // _lock drops here — releases the file lock.
    }
}

/// Constant-time string equality for credential checks. The xor-fold
/// touches every byte regardless of where the first mismatch is, so timing
/// doesn't leak how much of a guessed token was correct.
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Build the staging path used for atomic writes (`<target>.incoming`).
/// Same filesystem as the target so the final `rename` is atomic on
/// Linux/macOS/Windows.
fn incoming_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".incoming");
    PathBuf::from(s)
}

/// Write `contents` to `target` atomically: stage to `<target>.incoming`,
/// fsync, then rename. `std::fs::rename` is an atomic file replacement on
/// all three platforms when source and destination are on the same
/// filesystem (we always stage inside `treeline_dir`).
///
/// On crash before the rename, the live file at `target` is untouched.
/// The orphan staging file is swept up by `cleanup_orphan_incoming` at
/// the start of the next extract.
pub(crate) fn atomic_write(target: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let staging = incoming_path(target);
    {
        let mut f = fs::File::create(&staging)
            .with_context(|| format!("Failed to create staging file {}", staging.display()))?;
        f.write_all(contents)
            .with_context(|| format!("Failed to write staging file {}", staging.display()))?;
        f.sync_all()
            .with_context(|| format!("Failed to fsync staging file {}", staging.display()))?;
    }
    fs::rename(&staging, target).with_context(|| {
        format!(
            "Failed to atomically rename {} → {}",
            staging.display(),
            target.display()
        )
    })?;
    Ok(())
}

/// Remove any `*.incoming` entries directly under `treeline_dir`. These
/// only come from a prior crashed `atomic_write`. Best-effort: errors are
/// swallowed because we'd rather proceed with the new extract than abort
/// over a stale staging file.
fn cleanup_orphan_incoming(treeline_dir: &Path) {
    let Ok(entries) = fs::read_dir(treeline_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.ends_with(".incoming") {
            continue;
        }
        let path = entry.path();
        let _ = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
    }
}

/// Reject paths that would escape the destination directory (zip slip) or
/// that are absolute. The receiver trusts the producer's contents but never
/// the structure of the paths inside the zip.
/// Which of `plugin_ids` are newer on disk than in the bundle, or have
/// `plugins/<id>/` content byte-identical to the bundle's — same recursive file
/// set, same bytes. Any read error on either side counts as "changed" so the
/// pull falls back to a full rewrite.
fn plugins_to_keep<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    treeline_dir: &Path,
    plugin_ids: &std::collections::HashSet<String>,
) -> Result<std::collections::HashSet<String>> {
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    let mut bundle_files: BTreeMap<String, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if !is_safe_path(&name) || is_denylisted(&name) {
            continue;
        }
        let Some(rest) = name.strip_prefix("plugins/") else {
            continue;
        };
        let Some(slash) = rest.find('/') else {
            continue;
        };
        let (id, rel) = (&rest[..slash], &rest[slash + 1..]);
        if rel.is_empty() || entry.is_dir() || !plugin_ids.contains(id) {
            continue;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        bundle_files
            .entry(id.to_string())
            .or_default()
            .insert(rel.to_string(), buf);
    }

    let version = |manifest: &[u8]| {
        let manifest: PluginManifest = serde_json::from_slice(manifest).ok()?;
        Some(manifest.version).filter(|v| !v.is_empty())
    };
    let mut keep = HashSet::new();
    for (id, files) in &bundle_files {
        let plugin_dir = treeline_dir.join("plugins").join(id);
        if !plugin_dir.is_dir() {
            continue;
        }
        let manifest_here = fs::read(plugin_dir.join("manifest.json")).ok();
        let versions = [manifest_here.as_ref(), files.get("manifest.json")].map(|m| version(m?));
        if let [Some(here), Some(incoming)] = versions {
            // An earlier version of Treeline doesn't have all files of the same version.
            let complete = |manifest: Option<&Vec<u8>>| {
                let manifest =
                    manifest.and_then(|m| serde_json::from_slice::<PluginManifest>(m).ok());
                manifest.is_some_and(|m| m.complete)
            };
            let more_here =
                complete(manifest_here.as_ref()) && !complete(files.get("manifest.json"));
            let order = version_compare(&here, &incoming);
            if order > 0 || order == 0 && more_here {
                keep.insert(id.clone());
                continue;
            }
        }
        let mut disk_paths = BTreeSet::new();
        if collect_rel_file_paths(&plugin_dir, "", &mut disk_paths).is_err() {
            continue;
        }
        if disk_paths.iter().ne(files.keys()) {
            continue;
        }
        let all_equal = files
            .iter()
            .all(|(rel, bytes)| fs::read(plugin_dir.join(rel)).is_ok_and(|d| d == *bytes));
        if all_equal {
            keep.insert(id.clone());
        }
    }
    Ok(keep)
}

fn collect_rel_file_paths(
    dir: &Path,
    prefix: &str,
    out: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".DS_Store" {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{}/{}", prefix, name)
        };
        if path.is_dir() {
            collect_rel_file_paths(&path, &rel, out)?;
        } else {
            out.insert(rel);
        }
    }
    Ok(())
}

fn is_safe_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if std::path::Path::new(path).is_absolute() {
        return false;
    }
    // Reject `..` components in either separator. Zip entries are usually
    // forward-slash, but some producers emit backslashes on Windows.
    for component in path.split(|c| c == '/' || c == '\\') {
        if component == ".." {
            return false;
        }
    }
    true
}

/// Reject paths that point at device-local files (hub credentials, sync
/// metadata, locks, logs). Defense in depth — a correct producer never
/// includes any of these.
fn is_denylisted(path: &str) -> bool {
    DEVICE_LOCAL_DENYLIST.iter().any(|d| path == *d)
}

/// Apply a `settings.json` from a bundle onto the local one.
///
/// - First-pull bootstrap: if the local file doesn't exist, write the
///   bundle's bytes verbatim.
/// - Otherwise: walk the bundle's JSON tree leaf by leaf. For each leaf,
///   "shared" paths (under `SHARED_SETTING_PATHS`) overwrite the local
///   value; "per-device" paths bootstrap into local only when local doesn't
///   already have the key.
fn merge_settings_into_local(bundle_bytes: &[u8], treeline_dir: &Path) -> Result<()> {
    let local_path = treeline_dir.join("settings.json");
    let _changing = crate::files::changing_settings();

    let Some(local_text) = crate::files::read(&local_path)? else {
        atomic_write(&local_path, bundle_bytes)
            .context("Failed to bootstrap settings.json from bundle")?;
        return Ok(());
    };

    let bundle_json: serde_json::Value = serde_json::from_slice(bundle_bytes)
        .context("settings.json in bundle is not valid JSON")?;

    // One with a mistake in it stays as it is, for its owner to fix. That's no
    // reason to stop syncing.
    let Ok(mut local_json) = serde_json::from_str::<serde_json::Value>(&local_text) else {
        return Ok(());
    };

    apply_bundle_to_local(&bundle_json, &mut local_json, "");

    let merged = serde_json::to_string_pretty(&local_json)?;
    atomic_write(&local_path, merged.as_bytes()).context("Failed to write merged settings.json")?;
    Ok(())
}

/// Recursively walk `bundle` and apply leaves to `local`. `prefix` is the
/// current dotted path from the root of settings.json (e.g.,
/// `"app.experimentalFeatures"`). Both arguments must be JSON objects at
/// the root for any work to happen.
fn apply_bundle_to_local(bundle: &serde_json::Value, local: &mut serde_json::Value, prefix: &str) {
    let (Some(bundle_obj), Some(local_obj)) = (bundle.as_object(), local.as_object_mut()) else {
        return;
    };

    for (k, v) in bundle_obj {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{}.{}", prefix, k)
        };

        if v.is_object() {
            // Descend. Ensure local has an object at this key first.
            if !local_obj.get(k).map(|x| x.is_object()).unwrap_or(false) {
                local_obj.insert(k.clone(), serde_json::Value::Object(serde_json::Map::new()));
            }
            let local_child = local_obj.get_mut(k).expect("just inserted");
            apply_bundle_to_local(v, local_child, &path);
        } else if path_under_shared(&path) {
            // Shared leaf — bundle wins.
            local_obj.insert(k.clone(), v.clone());
        } else if !local_obj.contains_key(k) {
            // Per-device leaf — bootstrap only when local has no value.
            local_obj.insert(k.clone(), v.clone());
        }
    }
}

fn path_under_shared(path: &str) -> bool {
    SHARED_SETTING_PATHS
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{}.", p)))
}

/// Recursively add a directory to a zip archive
fn add_dir_to_zip<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    dir_path: &Path,
    prefix: &str,
    options: SimpleFileOptions,
) -> Result<()> {
    for entry in fs::read_dir(dir_path)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name().to_string_lossy() == ".DS_Store" {
            continue;
        }
        let name = format!("{}/{}", prefix, entry.file_name().to_string_lossy());

        if path.is_dir() {
            add_dir_to_zip(zip, &path, &name, options)?;
        } else {
            zip.start_file(&name, options)?;
            let mut f = fs::File::open(&path)?;
            let mut contents = Vec::new();
            f.read_to_end(&mut contents)?;
            zip.write_all(&contents)?;
        }
    }
    Ok(())
}

impl HubService {
    pub fn new(treeline_dir: PathBuf, db_filename: String) -> Self {
        Self {
            treeline_dir,
            db_filename,
        }
    }

    /// Get the path to the hub token file
    pub fn token_path(treeline_dir: &Path) -> PathBuf {
        treeline_dir.join("hub-token")
    }

    /// Write the master token to disk with owner-only permissions (0600 on
    /// Unix). The token authorizes every `/api/*` route including token
    /// issuance and full database pull/push, so on a shared host (homelab,
    /// VPS) it must not be world-readable, must not be created through a
    /// pre-planted symlink, and must never exist even briefly at looser perms.
    #[cfg(unix)]
    fn write_token_file(token_path: &Path, token: &str) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        // First run (the homelab/self-host case, highest local-attacker risk):
        // O_CREAT|O_EXCL creates atomically at 0600 and refuses to open if the
        // path already exists as a file OR a symlink — no world-readable window,
        // no symlink-follow.
        let created = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(token_path);
        match created {
            Ok(mut f) => {
                f.write_all(token.as_bytes()).with_context(|| {
                    format!("Failed to write hub token to {}", token_path.display())
                })?;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Overwrite path (provisioner re-persisting TL_HUB_TOKEN over an
                // existing file). O_NOFOLLOW refuses a token path that was swapped
                // for a symlink; the existing regular file is already 0600 (from
                // creation above or the re-chmod on read), and O_TRUNC replaces
                // its contents in place without widening perms.
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(token_path)
                    .with_context(|| {
                        format!("Failed to open hub token {}", token_path.display())
                    })?;
                f.write_all(token.as_bytes()).with_context(|| {
                    format!("Failed to write hub token to {}", token_path.display())
                })?;
                Ok(())
            }
            Err(e) => Err(anyhow::Error::new(e).context(format!(
                "Failed to create hub token {}",
                token_path.display()
            ))),
        }
    }

    #[cfg(not(unix))]
    fn write_token_file(token_path: &Path, token: &str) -> Result<()> {
        fs::write(token_path, token)
            .with_context(|| format!("Failed to write hub token to {}", token_path.display()))
    }

    /// Load or generate the hub auth token.
    ///
    /// Lookup order:
    /// 1. `TL_HUB_TOKEN` env var — provisioners (e.g. Treeline Cloud) set this
    ///    so they know the value of the master token without having to read
    ///    it back off the machine. The value is persisted to disk so subsequent
    ///    boots without the env var continue to work.
    /// 2. The token file at `treeline_dir/hub-token`.
    /// 3. A freshly generated token (also persisted).
    pub fn load_or_create_token(treeline_dir: &Path) -> Result<String> {
        Self::load_or_create_token_with_source(treeline_dir).map(|(token, _)| token)
    }

    /// Same as [`load_or_create_token`](Self::load_or_create_token), but also
    /// reports where the token came from, so `tl serve` can avoid printing a
    /// token the operator already knows into (often retained) logs.
    pub fn load_or_create_token_with_source(treeline_dir: &Path) -> Result<(String, TokenSource)> {
        let token_path = Self::token_path(treeline_dir);

        if let Ok(env_token) = std::env::var("TL_HUB_TOKEN") {
            let env_token = env_token.trim().to_string();
            if !env_token.is_empty() {
                Self::write_token_file(&token_path, &env_token)
                    .context("Failed to persist TL_HUB_TOKEN to hub token file")?;
                return Ok((env_token, TokenSource::Env));
            }
        }

        if token_path.exists() {
            let token = fs::read_to_string(&token_path)
                .context("Failed to read hub token")?
                .trim()
                .to_string();
            if !token.is_empty() {
                // Tighten perms on an existing token from before this was
                // enforced, so upgrading hubs stop being world-readable.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600));
                }
                return Ok((token, TokenSource::File(token_path)));
            }
        }

        // Generate a new token
        let token = Self::generate_token();
        Self::write_token_file(&token_path, &token)?;
        Ok((token, TokenSource::Generated(token_path)))
    }

    /// Generate a random auth token
    fn generate_token() -> String {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let bytes: Vec<u8> = (0..32).map(|_| rng.gen()).collect();
        hex::encode(bytes)
    }

    /// Validate an auth token
    pub fn validate_token(treeline_dir: &Path, token: &str) -> Result<bool> {
        let expected = fs::read_to_string(Self::token_path(treeline_dir))
            .unwrap_or_default()
            .trim()
            .to_string();
        Ok(!expected.is_empty() && ct_eq(&expected, token))
    }

    /// Accept a pushed sync bundle with conflict detection.
    ///
    /// If `base_hash` is provided, the hub checks whether its current
    /// database hash matches. If not, the push is rejected with
    /// `PushOutcome::Conflict` so the client can diff and merge.
    ///
    /// If `base_hash` is None (first push, or force push), the push is accepted
    /// unconditionally. The device checks before a first push that it won't
    /// replace anything.
    pub fn accept_push(&self, data: &[u8], base_hash: Option<&str>) -> Result<PushOutcome> {
        let db_path = self.treeline_dir.join(&self.db_filename);

        // Validate before touching anything. Reading the entry checks it
        // against the zip CRC (catches torn uploads); the magic check
        // catches a well-formed zip wrapping a non-DuckDB file. Works for
        // encrypted databases too — DuckDB keeps the main header magic in
        // plaintext. The hub can't open the DB to validate deeper (it may
        // not have the encryption key), but it can see whether anybody could.
        if let Some(db_bytes) = SyncBundle::db_entry_bytes(data)? {
            if !looks_like_duckdb(&db_bytes) {
                anyhow::bail!("Pushed bundle's database is not a valid DuckDB file");
            }
            SyncBundle::check_can_be_opened(data)?;
        }
        // The backup has to have what belongs together.
        finish_replacing(&self.treeline_dir)?;

        // Check for conflicts
        if let Some(base_hash) = base_hash {
            let hub_hash = self.current_hash()?;
            if let Some(ref hub_hash) = hub_hash {
                if hub_hash != base_hash {
                    return Ok(PushOutcome::Conflict {
                        hub_hash: hub_hash.clone(),
                    });
                }
            }
        }

        let bytes_received = data.len() as u64;

        // Back up current database before replacing (if one exists)
        let backup_name = if db_path.exists() {
            let backup_service =
                BackupService::new(self.treeline_dir.clone(), self.db_filename.clone());
            match backup_service.create(Some(20)) {
                Ok(backup) => Some(backup.name),
                Err(e) => {
                    anyhow::bail!("Failed to create backup before accepting push: {}", e);
                }
            }
        } else {
            None
        };

        // Extract the sync bundle
        SyncBundle::extract(data, &self.treeline_dir)?;

        // Update the hash
        let new_hash = self.compute_and_store_hash()?;

        Ok(PushOutcome::Accepted {
            backup_name,
            bytes_received,
            new_hash,
        })
    }

    /// Get the current sync bundle for a pull
    pub fn get_bundle_for_pull(&self) -> Result<Vec<u8>> {
        let db_path = self.treeline_dir.join(&self.db_filename);

        if !db_path.exists() {
            anyhow::bail!("{NO_HUB_DATABASE}. Push a database first.");
        }

        // Whoever gets this pushes with its hash. The one from the last change can be of
        // another file: after an update, just looking something up changes the schema.
        finish_replacing(&self.treeline_dir)?;
        self.compute_and_store_hash()?;
        SyncBundle::create(&self.treeline_dir)
    }

    /// Check if the hub has a database file
    pub fn has_database(&self) -> bool {
        self.treeline_dir.join(&self.db_filename).exists()
    }

    /// Get the current database hash (from stored metadata)
    pub fn current_hash(&self) -> Result<Option<String>> {
        let meta = self.load_sync_meta()?;
        Ok(meta.current_hash)
    }

    /// Compute the SHA-256 hash of the database file and store it
    pub fn compute_and_store_hash(&self) -> Result<String> {
        let db_path = self.treeline_dir.join(&self.db_filename);
        let hash = compute_file_hash(&db_path)?;

        let mut meta = self.load_sync_meta()?;
        meta.current_hash = Some(hash.clone());
        self.save_sync_meta(&meta)?;

        Ok(hash)
    }

    fn sync_meta_path(&self) -> PathBuf {
        self.treeline_dir.join("hub-sync.json")
    }

    fn load_sync_meta(&self) -> Result<HubSyncMeta> {
        let path = self.sync_meta_path();
        if !path.exists() {
            return Ok(HubSyncMeta::default());
        }
        let content = fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&content).unwrap_or_default())
    }

    fn save_sync_meta(&self, meta: &HubSyncMeta) -> Result<()> {
        let path = self.sync_meta_path();
        crate::files::save(&path, serde_json::to_string_pretty(meta)?)
    }
}

/// DuckDB main-header check: bytes 8..12 of the file are the magic "DUCK"
/// (preceded by an 8-byte checksum). Present for both plain and encrypted
/// databases — encryption starts at the block level, not the main header.
fn looks_like_duckdb(bytes: &[u8]) -> bool {
    bytes.len() > 12 && &bytes[8..12] == b"DUCK"
}

/// Compute SHA-256 hash of in-memory bytes. Matches `compute_file_hash` for
/// the same content — used to derive the hub's file hash from bundle entry
/// bytes without writing them to disk first.
pub fn compute_bytes_hash(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Compute SHA-256 hash of a file
pub fn compute_file_hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("Failed to open file for hashing: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
