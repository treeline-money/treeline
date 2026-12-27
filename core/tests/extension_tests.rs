//! The part of DuckDB that encryption needs gets downloaded the first time.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fs2::FileExt;
use treeline_core::adapters::duckdb::ensure_encryption_support;

/// Set in the copies of this program that the tests start
const COPY: &str = "TREELINE_TEST_COPY";

/// Start a copy of this program with a home folder of its own, which only does `load`.
fn start_copy(home: &Path) -> Child {
    let mut copy = Command::new(std::env::current_exe().unwrap());
    copy.args(["--exact", "load"])
        .env(COPY, "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdout(Stdio::piped());
    copy.spawn().unwrap()
}

/// Nothing to see here, except in a copy.
#[test]
fn load() {
    if std::env::var_os(COPY).is_some() {
        let config = duckdb::Config::default().enable_autoload_extension(false);
        let conn = duckdb::Connection::open_in_memory_with_flags(config.unwrap()).unwrap();
        ensure_encryption_support(&conn).unwrap();
    }
}

/// The app, `tl` and a sync can all start for the first time at once. DuckDB replaced the
/// file then while others loaded it, so some failed, and on a Mac some never finished.
#[test]
fn only_one_program_installs_it_at_a_time() {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(home.path().join(".duckdb")).unwrap();
    let lock = std::fs::File::create(home.path().join(".duckdb/treeline-install.lock")).unwrap();
    lock.lock_exclusive().unwrap();

    let mut copies: Vec<Child> = (0..6).map(|_| start_copy(home.path())).collect();
    std::thread::sleep(Duration::from_secs(5));
    let extensions = home.path().join(".duckdb/extensions");
    let waiting = copies.iter_mut().all(|c| c.try_wait().unwrap().is_none());
    let installed = extensions.exists();
    fs2::FileExt::unlock(&lock).unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while copies.iter_mut().any(|c| c.try_wait().unwrap().is_none()) {
        if Instant::now() > deadline {
            copies.iter_mut().for_each(|c| drop(c.kill()));
            panic!("some never finished");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(waiting && !installed, "they didn't wait");
    for copy in copies {
        let out = copy.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{said}");
    }
}
