//! CLI update command
//!
//! `tl update` - Check for updates and install the latest version

use std::env::consts::{ARCH, OS};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use colored::Colorize;
use serde::{Deserialize, Serialize};

use super::get_treeline_dir;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Update state stored in ~/.treeline/update-state.json
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateState {
    /// Last time we checked for updates
    pub last_check: Option<DateTime<Utc>>,
    /// Latest version found during last check
    pub latest_version: Option<String>,
    /// Whether user has been notified about this version
    pub notified_version: Option<String>,
}

impl UpdateState {
    fn path() -> PathBuf {
        get_treeline_dir().join("update-state.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        if path.exists() {
            fs::read_to_string(&path)
                .ok()
                .and_then(|content| serde_json::from_str(&content).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        let content = serde_json::to_string_pretty(self)?;
        // Write then rename, so a concurrent reader (hub MCP calls run in
        // parallel) never sees a half-written file.
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp, content)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// Where the releases are. Tests point it at a server of their own.
fn releases_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("TL_RELEASES_URL") {
        return url;
    }
    "https://github.com/treeline-money/treeline/releases".to_string()
}

/// Get the artifact name for the current platform
fn get_artifact_name() -> Result<&'static str> {
    match (OS, ARCH) {
        ("linux", "x86_64") => Ok("tl-linux-x64"),
        ("macos", "aarch64") => Ok("tl-macos-arm64"),
        ("macos", "x86_64") => Ok("tl-macos-x64"),
        ("windows", "x86_64") => Ok("tl-windows-x64.exe"),
        _ => bail!("Unsupported platform: {} {}", OS, ARCH),
    }
}

/// How often to look for a new version, and how soon to look again if that failed.
const CHECK_EVERY_HOURS: i64 = 24;
const RETRY_AFTER_HOURS: i64 = 2;

/// When to look for a new version. If this one is newer than the latest one known, that's
/// from before the update, or this one isn't out for everybody yet.
fn check_every(current: &str, latest_known: Option<&str>) -> i64 {
    match latest_known {
        Some(latest) if is_newer_version(latest, current) => RETRY_AFTER_HOURS,
        _ => CHECK_EVERY_HOURS,
    }
}

static RUNNING_AS_HUB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make this process check for updates as a hub. Called once by `tl serve`.
pub fn check_as_hub() {
    RUNNING_AS_HUB.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The file on each promoted release that says which version it is.
///
/// GitHub shows how often a release file is downloaded. That total is the only
/// way Treeline knows roughly how many hubs and command lines are in use, which
/// is why the two have a file each. Nothing about the user or computer is sent.
fn version_file() -> &'static str {
    if RUNNING_AS_HUB.load(std::sync::atomic::Ordering::Relaxed) {
        "hub.json"
    } else {
        "cli.json"
    }
}

/// Ask which version is the latest one promoted to everyone. Fails between a
/// release and its promotion, when there's nothing to announce yet.
fn fetch_latest_version(releases_url: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct Latest {
        version: String,
    }
    let latest: Latest = reqwest::blocking::Client::builder()
        .user_agent("treeline-cli")
        .timeout(std::time::Duration::from_secs(10))
        .build()?
        .get(format!(
            "{}/latest/download/{}",
            releases_url,
            version_file()
        ))
        .send()
        .context("Failed to check for updates")?
        .error_for_status()
        .context("Failed to check for updates")?
        .json()
        .context("Failed to read the latest version")?;
    Ok(latest.version)
}

fn update_checks_disabled() -> bool {
    std::env::var("TREELINE_DISABLE_UPDATE_CHECKS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// True for builds that aren't a release: the `0.0.0-dev` placeholder or a
/// stamped development build like `26.12.2002-dev.g10130fa`.
pub fn is_dev_build(version: &str) -> bool {
    version.contains("-dev")
}

/// The latest released version, refreshed from GitHub when the cached value
/// is more than a day old, or older than this version. Falls back to the cached value if the refresh fails,
/// and never touches the network when TREELINE_DISABLE_UPDATE_CHECKS is set.
pub fn latest_known_version() -> Option<String> {
    let mut state = UpdateState::load();
    let every = check_every(CURRENT_VERSION, state.latest_version.as_deref());
    let stale = state
        .last_check
        .map(|last| Utc::now().signed_duration_since(last).num_hours() >= every)
        .unwrap_or(true);
    if stale && !update_checks_disabled() {
        match fetch_latest_version(&releases_url()) {
            Ok(version) => {
                state.last_check = Some(Utc::now());
                state.latest_version = Some(version);
            }
            // Don't slow down every command while offline.
            Err(_) => {
                let wait = chrono::Duration::hours(every - RETRY_AFTER_HOURS);
                state.last_check = Some(Utc::now() - wait);
            }
        }
        let _ = state.save();
    }
    state.latest_version
}

/// A newer release than this build, from the cached update check only (no
/// network): `Some(latest)` when one is known.
pub fn cached_update_available() -> Option<String> {
    let latest = UpdateState::load().latest_version?;
    is_newer_version(env!("CARGO_PKG_VERSION"), &latest).then_some(latest)
}

/// Compare two CalVer versions (e.g., "26.2.301" vs "26.2.302")
/// Returns true if `latest` is newer than `current`. A development build
/// (`26.12.2002-dev.g10130fa`) compares as the release it was built after.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    // Strip 'v' prefix and any pre-release suffix
    let current = current.strip_prefix('v').unwrap_or(current);
    let latest = latest.strip_prefix('v').unwrap_or(latest);
    let current = current.split('-').next().unwrap_or(current);
    let latest = latest.split('-').next().unwrap_or(latest);

    let current_parts = parse_version(current);
    let latest_parts = parse_version(latest);

    // Compare component by component
    for (c, l) in current_parts.iter().zip(latest_parts.iter()) {
        if l > c {
            return true;
        }
        if l < c {
            return false;
        }
    }

    // If all compared parts are equal, longer version is newer
    latest_parts.len() > current_parts.len()
}

/// Parse a version string into numeric components
fn parse_version(v: &str) -> Vec<u32> {
    v.split('.')
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

/// Download a version and put it in place of the running program.
fn install_update(version: &str) -> Result<()> {
    let artifact_name = get_artifact_name()?;
    println!("Downloading {}...", artifact_name);
    let program = reqwest::blocking::Client::builder()
        .user_agent("treeline-cli")
        .timeout(std::time::Duration::from_secs(600))
        .build()?
        .get(format!(
            "{}/download/{}/{}",
            releases_url(),
            version,
            artifact_name
        ))
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.bytes())
        .context("Failed to download the update")?;

    let running = std::env::current_exe().context("Failed to find the running program")?;
    replace_program(&running, &program)?;

    let mut state = UpdateState::load();
    state.notified_version = state.latest_version.clone();
    let _ = state.save();
    Ok(())
}

/// Replace a program that is running, so that it's never missing or half
/// written: the new one is saved next to it, then renamed over it.
fn replace_program(path: &Path, new: &[u8]) -> Result<()> {
    let temp = path.with_file_name(".tl-update-tmp");
    match fs::write(&temp, new) {
        Ok(()) => {}
        #[cfg(unix)]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return replace_program_with_sudo(path, new);
        }
        Err(e) => return Err(e).context("Failed to save the update"),
    }

    let replaced = make_executable(&temp).and_then(|_| rename_over_running(&temp, path));
    if replaced.is_err() {
        let _ = fs::remove_file(&temp);
    }
    replaced.context("Failed to replace the current version")
}

#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn rename_over_running(new: &Path, path: &Path) -> std::io::Result<()> {
    fs::rename(new, path)
}

/// Windows won't delete or overwrite a running program, but does let it be
/// renamed. The old one is left behind, and deleted by the next update.
#[cfg(windows)]
fn rename_over_running(new: &Path, path: &Path) -> std::io::Result<()> {
    const OLD: &str = ".tl-old-";
    if let Some(files) = path.parent().and_then(|dir| fs::read_dir(dir).ok()) {
        for file in files.flatten() {
            if file.file_name().to_string_lossy().starts_with(OLD) {
                // Fails while it's still running, such as for an AI app.
                let _ = fs::remove_file(file.path());
            }
        }
    }
    let old = path.with_file_name(format!("{OLD}{}.exe", std::process::id()));
    fs::rename(path, &old)?;
    fs::rename(new, path).inspect_err(|_| {
        let _ = fs::rename(&old, path);
    })
}

/// For a program in a folder that only an administrator can change.
#[cfg(unix)]
fn replace_program_with_sudo(path: &Path, new: &[u8]) -> Result<()> {
    println!(
        "{}",
        "Installing to system directory requires sudo...".yellow()
    );
    let mut temp = tempfile::NamedTempFile::new()?;
    temp.write_all(new)?;
    make_executable(temp.path())?;
    let status = Command::new("sudo")
        .args(["install", "-m", "755"])
        .args([temp.path(), path])
        .status()
        .context("Failed to run sudo")?;
    if !status.success() {
        bail!("Installation failed (sudo returned non-zero)");
    }
    Ok(())
}

/// Run the update command
/// Checks for updates and installs the latest version if available.
pub fn run(yes: bool, check_only: bool) -> Result<()> {
    println!("Checking for updates...");
    println!();

    let latest_version = fetch_latest_version(&releases_url())?;

    // Update state
    let mut state = UpdateState::load();
    state.last_check = Some(Utc::now());
    state.latest_version = Some(latest_version.clone());
    let _ = state.save();

    let update_available = is_newer_version(CURRENT_VERSION, &latest_version);

    println!("Current version: {}", CURRENT_VERSION.cyan());
    println!(
        "Latest version:  {}",
        if update_available {
            latest_version.green()
        } else {
            latest_version.normal()
        }
    );
    println!();

    if !update_available {
        println!("{}", "You're on the latest version.".green());
        return Ok(());
    }

    if check_only {
        println!("{}", "Update available!".green().bold());
        println!("Run {} to install.", "tl update".cyan());
        println!();
        println!("Release notes: {}/tag/{}", releases_url(), latest_version);
        return Ok(());
    }

    // Confirmation prompt
    if !yes {
        print!("Install version {}? [Y/n] ", latest_version);
        std::io::stdout().flush()?;

        let mut input = String::new();
        std::io::stdin().read_line(&mut input)?;

        let input = input.trim().to_lowercase();
        if !input.is_empty() && !matches!(input.as_str(), "y" | "yes") {
            println!("Update cancelled.");
            return Ok(());
        }
    }

    println!();
    install_update(&latest_version)?;

    println!();
    println!(
        "{} Updated to version {}",
        "Success!".green().bold(),
        latest_version.green()
    );

    Ok(())
}

/// Check for updates (called after other commands), and say so once for each
/// new version.
pub fn maybe_notify_update() {
    if update_checks_disabled() {
        return;
    }
    let Some(latest) = latest_known_version() else {
        return;
    };
    let mut state = UpdateState::load();
    if is_newer_version(CURRENT_VERSION, &latest)
        && state.notified_version.as_deref() != Some(latest.as_str())
    {
        print_update_notification(&latest);
        state.notified_version = Some(latest);
        let _ = state.save();
    }
}

fn print_update_notification(version: &str) {
    eprintln!();
    eprintln!(
        "{}",
        format!(
            "  A new version of Treeline is available: {} -> {}",
            CURRENT_VERSION, version
        )
        .yellow()
    );
    eprintln!("{}", "  Run 'tl update' to update.".yellow());
    eprintln!();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answer one request like GitHub would, and return the path it asked for.
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while !lines.next().unwrap().unwrap().is_empty() {}
            stream.write_all(response.as_bytes()).unwrap();
            request.split(' ').nth(1).unwrap().to_string()
        });
        (url, server)
    }

    #[test]
    fn cli_and_hub_ask_for_their_own_version_file() {
        const FOUND: &str = "HTTP/1.1 200 OK\r\nContent-Length: 24\r\nConnection: close\r\n\r\n\
                             {\"version\":\"26.12.2301\"}";
        let (url, server) = serve_once(FOUND);
        assert_eq!(fetch_latest_version(&url).unwrap(), "26.12.2301");
        assert_eq!(server.join().unwrap(), "/latest/download/cli.json");

        check_as_hub();
        let (url, server) = serve_once(FOUND);
        assert_eq!(fetch_latest_version(&url).unwrap(), "26.12.2301");
        assert_eq!(server.join().unwrap(), "/latest/download/hub.json");
    }

    #[test]
    fn a_release_that_is_not_promoted_yet_is_not_announced() {
        let (url, server) = serve_once(
            "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
        );
        assert!(fetch_latest_version(&url).is_err());
        server.join().unwrap();
    }

    #[test]
    fn right_after_an_update_it_looks_again_soon() {
        let every = |known| check_every("26.12.2801", known);
        assert_eq!(every(Some("26.12.2606")), RETRY_AFTER_HOURS);
        assert_eq!(every(Some("26.12.2801")), CHECK_EVERY_HOURS);
        assert_eq!(every(Some("26.12.2901")), CHECK_EVERY_HOURS);
        assert_eq!(every(None), CHECK_EVERY_HOURS);
        let dev = |known| check_every("26.12.2801-dev.g10130fa", Some(known));
        assert_eq!(dev("26.12.2801"), CHECK_EVERY_HOURS);
        assert_eq!(
            check_every("0.0.0-dev", Some("26.12.2801")),
            CHECK_EVERY_HOURS
        );
    }

    #[test]
    fn test_version_comparison_same() {
        assert!(!is_newer_version("26.2.301", "26.2.301"));
    }

    #[test]
    fn test_version_comparison_newer_patch() {
        assert!(is_newer_version("26.2.301", "26.2.302"));
        assert!(is_newer_version("26.2.301", "26.2.400"));
    }

    #[test]
    fn test_version_comparison_newer_minor() {
        assert!(is_newer_version("26.2.301", "26.3.100"));
        assert!(is_newer_version("26.2.301", "26.12.1"));
    }

    #[test]
    fn test_version_comparison_newer_major() {
        assert!(is_newer_version("26.2.301", "27.1.100"));
        assert!(is_newer_version("26.2.301", "27.0.0"));
    }

    #[test]
    fn test_version_comparison_older() {
        assert!(!is_newer_version("26.2.301", "26.2.300"));
        assert!(!is_newer_version("26.2.301", "26.1.999"));
        assert!(!is_newer_version("26.2.301", "25.12.999"));
    }

    #[test]
    fn test_version_comparison_with_v_prefix() {
        assert!(is_newer_version("v26.2.301", "v26.2.302"));
        assert!(is_newer_version("26.2.301", "v26.2.302"));
        assert!(is_newer_version("v26.2.301", "26.2.302"));
        assert!(!is_newer_version("v26.2.301", "v26.2.301"));
    }

    #[test]
    fn test_version_comparison_dev_builds() {
        // A dev build compares as the release it was built after.
        assert!(!is_newer_version("26.12.2002-dev.g10130fa", "26.12.2002"));
        assert!(is_newer_version("26.12.2002-dev.g10130fa", "26.12.2003"));
        assert!(!is_newer_version("26.12.2002", "26.8.1901"));
        assert!(is_dev_build("0.0.0-dev"));
        assert!(is_dev_build("26.12.2002-dev.g10130fa"));
        assert!(!is_dev_build("26.12.2002"));
    }

    #[test]
    fn test_version_parsing() {
        assert_eq!(parse_version("26.2.301"), vec![26, 2, 301]);
        assert_eq!(parse_version("1.0.0"), vec![1, 0, 0]);
        assert_eq!(parse_version("0.1.0"), vec![0, 1, 0]);
    }

    #[test]
    fn test_update_state_default() {
        let state = UpdateState::default();
        assert!(state.last_check.is_none());
        assert!(state.latest_version.is_none());
        assert!(state.notified_version.is_none());
    }

    #[test]
    fn test_update_state_serialization() {
        let state = UpdateState {
            last_check: Some(Utc::now()),
            latest_version: Some("26.2.302".to_string()),
            notified_version: None,
        };

        let json = serde_json::to_string(&state).unwrap();
        let parsed: UpdateState = serde_json::from_str(&json).unwrap();

        assert_eq!(state.latest_version, parsed.latest_version);
        assert_eq!(state.notified_version, parsed.notified_version);
    }

    #[test]
    fn each_computer_gets_the_program_built_for_it() {
        let expected = if cfg!(windows) {
            "tl-windows-x64.exe"
        } else if cfg!(target_os = "linux") {
            "tl-linux-x64"
        } else if cfg!(target_arch = "x86_64") {
            "tl-macos-x64"
        } else {
            "tl-macos-arm64"
        };
        assert_eq!(get_artifact_name().unwrap(), expected);
    }
}
