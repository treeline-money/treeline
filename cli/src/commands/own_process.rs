//! On a hub, what an AI asks for can need more memory than there is. So that only the answer
//! is lost then and not the hub, each of these questions has a process of its own: `tl mcp`
//! with one request.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use treeline_core::adapters::duckdb::{memory_of_this_computer, MEMORY_LIMIT_ENV};

use super::mcp::{JsonRpcRequest, JsonRpcResponse};

const MB: u64 = 1_000_000;
/// Whoever asked has given up long before that.
const LONGEST: Duration = Duration::from_secs(5 * 60);

pub struct OwnProcess {
    tl: PathBuf,
    /// In bytes
    most_memory: u64,
}

impl OwnProcess {
    /// With a limit like 500MB or 2GB. Without one, it's 70% of what there is: the hub itself
    /// and the system need the rest.
    pub fn new(limit: Option<&str>) -> Result<Self> {
        let most_memory = match limit.map(str::trim).filter(|l| !l.is_empty()) {
            Some(limit) => parse_size(limit)?,
            None => memory_of_this_computer()? / 10 * 7,
        };
        Ok(Self {
            tl: std::env::current_exe()?,
            most_memory,
        })
    }

    pub fn limit(&self) -> String {
        format!("{} MB", self.most_memory / MB)
    }

    pub fn answer(&self, req: &JsonRpcRequest) -> Option<JsonRpcResponse> {
        let no_memory = |answer: &JsonRpcResponse| {
            let error = answer.said_error();
            error.is_some_and(|e| e.contains("Out of Memory Error"))
        };
        let text = match self.run(req) {
            Ok(Ended::Answered(answer)) if !no_memory(&answer) => return Some(answer),
            Ok(Ended::Answered(_) | Ended::TooBig) => format!(
                "This needs more memory than one question may use on this hub ({}). Ask for less \
                 at once, for example a shorter time or fewer rows, and check that joins have a \
                 condition. Whoever runs the hub can change the limit: \
                 https://docs.treeline.money/remote-access/always-on/#memory",
                self.limit()
            ),
            Ok(Ended::TooLong) => format!(
                "This took longer than {} minutes, so the hub stopped it. Ask for less at once, \
                 and check that joins have a condition.",
                LONGEST.as_secs() / 60
            ),
            Err(e) => format!("The hub couldn't answer: {e:#}"),
        };
        Some(JsonRpcResponse::tool_error(
            req.id.clone().unwrap_or_default(),
            text,
        ))
    }

    fn run(&self, req: &JsonRpcRequest) -> Result<Ended> {
        // What DuckDB can't keep in memory goes to the folder it's started in. If it's killed,
        // it can't clean up after itself.
        let folder = tempfile::TempDir::new()?;
        let mut command = Command::new(&self.tl);
        command
            .arg("mcp")
            .current_dir(folder.path())
            .env(
                "TREELINE_DIR",
                std::path::absolute(super::get_treeline_dir())?,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if std::env::var_os(MEMORY_LIMIT_ENV).is_none() {
            // It doesn't count everything it uses.
            let limit = format!("{}MB", self.most_memory / 10 * 7 / MB);
            command.env(MEMORY_LIMIT_ENV, limit);
        }
        // If it's locked, the answer says so.
        if let Ok(Some(key)) = super::database_key() {
            // Working it out again from the password would take a second each time.
            command.env("TL_DB_KEY", key);
        }
        let mut child = Running(command.spawn().context("Failed to start tl")?);
        // If the system runs out of memory all the same, this is what it ends first.
        let _ = std::fs::write(format!("/proc/{}/oom_score_adj", child.0.id()), "1000");

        let mut input = child.0.stdin.take().context("No input")?;
        // It can have ended already. Then there's no answer either.
        let _ = writeln!(input, "{}", serde_json::to_string(req)?);
        drop(input);
        let mut output = child.0.stdout.take().context("No output")?;
        let answer = std::thread::spawn(move || {
            let mut answer = String::new();
            output.read_to_string(&mut answer).map(|_| answer)
        });

        let started = Instant::now();
        let mut pause = Duration::from_millis(2);
        let status = loop {
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            if memory_of(child.0.id()).is_some_and(|used| used > self.most_memory) {
                return Ok(Ended::TooBig);
            }
            if started.elapsed() > LONGEST {
                return Ok(Ended::TooLong);
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(50));
        };
        // Killed by the system, or it couldn't get the memory and gave up
        if status.code().is_none() {
            return Ok(Ended::TooBig);
        }
        let answer = answer.join().ok().context("Failed to read the answer")??;
        let answer = serde_json::from_str(&answer).context("No answer")?;
        Ok(Ended::Answered(answer))
    }
}

enum Ended {
    Answered(JsonRpcResponse),
    TooBig,
    TooLong,
}

/// Ended when nobody waits for it anymore
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What a process uses now, in bytes. Only Linux says so in a file, and that's where small
/// hubs are. Elsewhere there's the limit of DuckDB.
fn memory_of(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("status"));
    let status = status.ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:"))?;
    let kb: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kb * 1024)
}

fn parse_size(text: &str) -> Result<u64> {
    let split = text.find(|c: char| !c.is_ascii_digit() && c != '.');
    let (number, unit) = text.split_at(split.unwrap_or(text.len()));
    let unit = match unit.trim().to_lowercase().as_str() {
        "mb" | "m" | "mib" => MB,
        "gb" | "g" | "gib" => 1000 * MB,
        _ => 0,
    };
    let size = number.parse::<f64>().unwrap_or(0.0) * unit as f64;
    ensure!(
        size >= 50.0 * MB as f64,
        "The memory limit '{text}' has to be a size like 500MB or 2GB, and at least 50MB"
    );
    Ok(size as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_people_write() {
        for (text, mb) in [
            ("500MB", 500),
            ("500 mb", 500),
            ("512m", 512),
            ("1.5GB", 1500),
            ("2g", 2000),
        ] {
            assert_eq!(parse_size(text).unwrap(), mb * MB, "{text}");
        }
        for wrong in ["", "500", "lots", "-1GB", "10MB", "70%", "1.2.3GB"] {
            assert!(parse_size(wrong).is_err(), "{wrong}");
        }
    }
}
