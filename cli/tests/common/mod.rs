//! Driving the real `tl` binary against a Treeline folder of its own.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

pub struct Treeline {
    dir: TempDir,
}

#[allow(dead_code)] // Each test file uses only some of these.
impl Treeline {
    pub fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.command_from(Path::new(env!("CARGO_BIN_EXE_tl")), args)
    }

    /// A command run from some other copy of `tl`.
    pub fn command_from(&self, program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .env("TREELINE_DIR", self.dir.path())
            .env("TL_KEYCHAIN_SERVICE", "treeline-test")
            .env("TREELINE_DISABLE_UPDATE_CHECKS", "1")
            .env_remove("LUNCHFLOW_API_KEY")
            .env_remove("LUNCHFLOW_BASE_URL")
            .env_remove("TL_HUB_TOKEN")
            .env_remove("TL_DB_PASSWORD");
        command
    }

    /// A command on a disk that's full: no file can get larger than `limit` bytes.
    #[cfg(unix)]
    pub fn on_a_full_disk(&self, limit: u64, args: &[&str]) -> Output {
        let blocks = (limit / 512).to_string();
        let script = "trap '' XFSZ; ulimit -f $0; exec \"$@\"";
        let program = env!("CARGO_BIN_EXE_tl");
        let args = [&["-c", script, &blocks, program], args].concat();
        self.command_from(Path::new("/bin/sh"), &args)
            .output()
            .unwrap()
    }

    pub fn try_tl(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Run a command that has to succeed, and return what it printed.
    pub fn tl(&self, args: &[&str]) -> String {
        let out = self.try_tl(args);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        // Only the subcommand is named: later arguments can be setup tokens.
        assert!(
            out.status.success(),
            "tl {} failed\n{}\n{}",
            args[0],
            stdout,
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    /// The first column of the first row.
    pub fn value(&self, sql: &str) -> Value {
        let out: Value = serde_json::from_str(&self.tl(&["query", sql, "--json"])).unwrap();
        out["rows"][0][0].clone()
    }

    pub fn number(&self, sql: &str) -> i64 {
        let value = self.value(sql);
        value
            .as_i64()
            .unwrap_or_else(|| panic!("not a number: {value}"))
    }
}
