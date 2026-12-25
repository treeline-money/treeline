//! `tl update` replacing the program it's running from. Windows doesn't allow
//! that directly, so it has to be tried with a real one.

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Output;
use std::sync::Mutex;

use common::Treeline;

/// One at a time: on Linux, a program can't start while another test that is
/// starting its own still holds the file open.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const ARTIFACTS: [&str; 4] = [
    "tl-linux-x64",
    "tl-macos-arm64",
    "tl-macos-x64",
    "tl-windows-x64.exe",
];

/// Stands in for GitHub, with a version that may have programs to download.
fn releases(program: Option<&'static str>) -> String {
    let mut files = HashMap::from([(
        "/latest/download/cli.json".to_string(),
        r#"{"version":"99.1.101"}"#,
    )]);
    if let Some(program) = program {
        for name in ARTIFACTS {
            files.insert(format!("/download/99.1.101/{name}"), program);
        }
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while !lines.next().unwrap().unwrap().is_empty() {}
            let (status, body) = match files.get(request.split(' ').nth(1).unwrap()) {
                Some(body) => ("200 OK", *body),
                None => ("404 Not Found", ""),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    url
}

/// Run `tl update` from a copy of the program, in a folder of its own.
fn update(home: &Treeline, releases_url: &str) -> (PathBuf, Output) {
    let folder = home.path().join("bin");
    std::fs::create_dir(&folder).unwrap();
    let program = folder.join(if cfg!(windows) { "tl.exe" } else { "tl" });
    std::fs::copy(env!("CARGO_BIN_EXE_tl"), &program).unwrap();
    let output = home
        .command_from(&program, &["update", "--yes"])
        .env("TL_RELEASES_URL", releases_url)
        .output()
        .unwrap();
    (program, output)
}

#[test]
fn update_replaces_the_running_program() {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let home = Treeline::new();
    let (program, output) = update(&home, &releases(Some("the new version")));
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{printed}");
    assert!(printed.contains("Updated to version"), "{printed}");
    // The folder is the user's own, so there's no reason to ask for more rights.
    assert!(!printed.contains("sudo"), "{printed}");
    assert_eq!(std::fs::read(&program).unwrap(), b"the new version");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&program).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}

#[test]
fn a_failed_update_leaves_the_program_alone() {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let home = Treeline::new();
    let (program, output) = update(&home, &releases(None));
    assert!(!output.status.success());
    let current = std::fs::read(env!("CARGO_BIN_EXE_tl")).unwrap();
    assert!(std::fs::read(&program).unwrap() == current);
    assert_eq!(program.parent().unwrap().read_dir().unwrap().count(), 1);
}
