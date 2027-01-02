//! Plugins with queries and commands: without the app, for people and for AIs

mod common;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use common::Treeline;
use serde_json::{json, Value};
use treeline_core::services::{BackupService, EncryptionService};

/// A plugin that remembers notes
fn write_plugin(dir: &Path) {
    let files = [
        ("dist/index.js", "export const plugin = {}"),
        ("INSTRUCTIONS.md", "Notes are short."),
        (
            "migrations/001_create_notes.sql",
            "CREATE TABLE plugin_notes.notes (text VARCHAR, day DATE, stars DOUBLE)",
        ),
        (
            "migrations/002_add_color.sql",
            "ALTER TABLE plugin_notes.notes ADD COLUMN color VARCHAR; -- for later",
        ),
        (
            "migrations/003_add_ways_to_look.sql",
            "CREATE VIEW plugin_notes.accounts_noted AS SELECT a.name FROM main.accounts a LEFT JOIN plugin_notes.notes n ON n.text = a.name;
             CREATE MACRO plugin_notes.noted(x) AS (SELECT CASE count(*) WHEN 0 THEN error('There is no note called ' || x) ELSE x END FROM plugin_notes.notes WHERE text = x);
             CREATE MACRO plugin_notes.starred(least_stars) AS TABLE SELECT text FROM plugin_notes.notes WHERE stars >= least_stars",
        ),
        (
            "commands/add-all.sql",
            "INSERT INTO plugin_notes.notes (text, stars, color)
             SELECT n->>'text', (n->>'stars')::DOUBLE, $currency FROM (SELECT unnest($notes::JSON[]) AS n) WHERE NOT list_contains(coalesce($skip, []), n->>'text');
             SELECT plugin_notes.noted($last)",
        ),
        (
            "queries/all.sql",
            "SELECT text, day::VARCHAR AS day, stars, '$text' AS literal, $today::VARCHAR AS today -- $nothing\nFROM plugin_notes.notes ORDER BY text",
        ),
        (
            "commands/add.sql",
            "INSERT INTO plugin_notes.notes (text, day, stars) VALUES ($text, $day, $stars)",
        ),
        (
            "commands/remove.sql",
            "DELETE FROM plugin_notes.notes WHERE text = $text",
        ),
    ];
    for (name, content) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    std::fs::write(dir.join("manifest.json"), manifest().to_string()).unwrap();
}

fn manifest() -> Value {
    json!({
        "id": "notes", "name": "Notes", "version": "1.0.0", "description": "Short notes",
        "permissions": { "read": ["accounts"] },
        "queries": { "all": { "description": "All notes" } },
        "commands": {
            "add": { "description": "Add a note", "params": {
                "text": { "type": "text" },
                "day": { "type": "date", "optional": true },
                "stars": { "type": "number", "min": 1, "max": 5, "optional": true }
            } },
            "add-all": { "description": "Add several notes", "then": "all", "params": {
                "notes": { "type": "list", "fields": {
                    "text": { "type": "text" },
                    "stars": { "type": "number", "max": 5, "optional": true }
                } },
                "skip": { "type": "list", "optional": true },
                "last": { "type": "text", "choices": ["b", "c"] }
            } },
            "remove": { "description": "Remove a note", "params": { "text": { "type": "text" } } }
        }
    })
}

fn with_notes() -> Treeline {
    let treeline = Treeline::new();
    let source = tempfile::tempdir().unwrap();
    write_plugin(source.path());
    treeline.tl(&["plugin", "install", source.path().to_str().unwrap()]);
    treeline
}

fn said(treeline: &Treeline, args: &[&str]) -> (bool, String) {
    let out = treeline.command(args).output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(text).unwrap())
}

fn all(treeline: &Treeline) -> Value {
    let (ok, text) = said(treeline, &["notes", "all", "--json"]);
    assert!(ok, "{text}");
    serde_json::from_str::<Value>(&text).unwrap()["rows"].clone()
}

#[test]
fn it_works_without_the_app() {
    let treeline = with_notes();
    assert_eq!(all(&treeline), json!([]));
    let add = [
        "notes",
        "add",
        "--text",
        "It's $5; really",
        "--day",
        "2026-02-03",
        "--stars",
        "4",
    ];
    assert!(said(&treeline, &add).0);
    let today = chrono::Local::now().date_naive().to_string();
    let row = json!([["It's $5; really", "2026-02-03", 4.0, "$text", today]]);
    assert_eq!(all(&treeline), row);
    assert!(said(&treeline, &["--help"]).1.contains("Short notes"));
    assert!(said(&treeline, &["notes", "--help"])
        .1
        .contains("Notes are short."));
}

#[test]
fn several_steps_happen_together_or_not_at_all() {
    let treeline = with_notes();
    let notes = r#"[{"text": "a"}, {"text": 7, "stars": 2}, {"text": "b", "stars": null}]"#;
    let add = [
        "notes", "add-all", "--notes", notes, "--skip", "a", "--skip", "x", "--last",
    ];
    let (ok, text) = said(&treeline, &[&add[..], &["c"]].concat());
    assert!(!ok && text.trim() == "There is no note called c", "{text}");
    assert_eq!(all(&treeline), json!([]));

    // It answers with the query that the manifest names.
    let (ok, text) = said(&treeline, &[&add[..], &["b", "--json"]].concat());
    assert!(ok, "{text}");
    let rows = serde_json::from_str::<Value>(&text).unwrap()["rows"].clone();
    assert_eq!(rows, all(&treeline));
    assert_eq!(
        (&rows[0][0], &rows[0][2], &rows[1][0]),
        (&json!("7"), &json!(2.0), &json!("b"))
    );
    assert_eq!(
        treeline.value("SELECT min(color) FROM plugin_notes.notes"),
        "USD"
    );

    for (notes, reason) in [
        (r#"[{"stars": 2}]"#, "notes: \"text\" is missing"),
        (
            r#"[{"text": "a", "star": 2}]"#,
            "notes: there's no \"star\", only stars, text",
        ),
        (
            r#"[{"text": "a", "stars": 6}]"#,
            "notes: \"stars\" can't be more than 5",
        ),
        (r#"["a"]"#, "notes: it has to be a list of objects"),
        (r#"{"text": "a"}"#, "\"notes\" has to be a list"),
    ] {
        let (ok, text) = said(
            &treeline,
            &["notes", "add-all", "--notes", notes, "--last", "b"],
        );
        assert!(!ok && text.contains(reason), "{notes}: {text}");
    }
    let (ok, text) = said(
        &treeline,
        &["notes", "add-all", "--notes", "[]", "--last", "z"],
    );
    assert!(
        !ok && text.contains("\"last\" has to be one of b, c"),
        "{text}"
    );
}

/// Treeline can have more words of its own later, without breaking a plugin.
#[test]
fn a_plugins_own_parameter_wins() {
    let treeline = Treeline::new();
    let source = tempfile::tempdir().unwrap();
    write_plugin(source.path());
    let sql = "SELECT $currency AS currency, $today::VARCHAR AS today";
    std::fs::write(source.path().join("queries/all.sql"), sql).unwrap();
    let mut manifest = manifest();
    manifest["queries"]["all"]["params"] =
        json!({ "currency": { "type": "text", "optional": true } });
    std::fs::write(source.path().join("manifest.json"), manifest.to_string()).unwrap();
    treeline.tl(&["plugin", "install", source.path().to_str().unwrap()]);
    let text = treeline.tl(&["notes", "all", "--currency", "CHF", "--json"]);
    let rows = serde_json::from_str::<Value>(&text).unwrap()["rows"].clone();
    let today = chrono::Local::now().date_naive().to_string();
    assert_eq!(rows, json!([["CHF", today]]));
}

/// Encrypting writes the whole database again, with the plugin's views and functions.
#[test]
fn encrypting_keeps_what_plugins_have() {
    let treeline = with_notes();
    said(&treeline, &["notes", "add", "--text", "b", "--stars", "5"]);
    let database = treeline.path().join("treeline.duckdb");
    let backups = BackupService::new(treeline.path().into(), "treeline.duckdb".into());
    let encryption = EncryptionService::new(treeline.path().into(), database);
    encryption.encrypt("the password", &backups).unwrap();
    let sql = "SELECT (SELECT count(*) FROM plugin_notes.accounts_noted), plugin_notes.noted('b'), (SELECT min(text) FROM plugin_notes.starred(4))";
    for args in [
        vec!["query", sql, "--json"],
        vec!["notes", "add-all", "--notes", "[]", "--last", "b", "--json"],
    ] {
        let out = treeline
            .command(&args)
            .env("TL_DB_PASSWORD", "the password")
            .output()
            .unwrap();
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(
            text.contains("\"b\"") || text.contains("Nothing was changed"),
            "{text}"
        );
    }
}

#[test]
fn mistakes_change_nothing_and_are_explained() {
    let treeline = with_notes();
    for (args, reason) in [
        (vec!["notes", "add"], "--text"),
        (
            vec!["notes", "add", "--text", "a", "--stars", "6"],
            "can't be more than 5",
        ),
        (
            vec!["notes", "add", "--text", "a", "--stars", "many"],
            "has to be a number",
        ),
        (
            vec!["notes", "add", "--text", "a", "--day", "2026-02-30"],
            "a date like",
        ),
        (
            vec!["notes", "remove", "--text", "a"],
            "Nothing was changed",
        ),
        (vec!["notes", "nothing"], "unrecognized subcommand"),
        (vec!["nothing"], "unrecognized subcommand 'nothing'"),
    ] {
        let (ok, text) = said(&treeline, &args);
        assert!(!ok && text.contains(reason), "{args:?}: {text}");
    }
    assert_eq!(all(&treeline), json!([]));
}

#[test]
fn an_ai_gets_the_same() {
    let treeline = with_notes();
    let ask = |messages: &[Value]| {
        let mut command = treeline.command(&["mcp"]);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for (i, (method, params)) in messages.iter().map(|m| (&m[0], &m[1])).enumerate() {
            writeln!(
                input,
                "{}",
                json!({ "jsonrpc": "2.0", "id": i, "method": method, "params": params })
            )
            .unwrap();
        }
        drop(input);
        let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        out.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["result"].clone())
            .collect::<Vec<_>>()
    };
    let call = |name: &str, args: Value| json!(["tools/call", { "name": name, "arguments": args }]);
    let answers = ask(&[
        json!(["initialize", { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }]),
        json!(["tools/list", {}]),
        call("notes_add", json!({ "text": "From an AI", "stars": 5 })),
        call("notes_add", json!({ "text": "Too good", "stars": 6 })),
        call("notes_add", json!({ "txt": "Typo" })),
    ]);
    assert!(answers[0]["instructions"]
        .as_str()
        .unwrap()
        .contains("Notes are short."));
    let tools = answers[1]["tools"].as_array().unwrap();
    let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    assert_eq!(tool("notes_all")["annotations"]["readOnlyHint"], true);
    assert_eq!(tool("notes_add")["annotations"]["readOnlyHint"], false);
    assert_eq!(
        tool("notes_add")["inputSchema"]["required"],
        json!(["text"])
    );
    assert_eq!(
        tool("notes_add")["inputSchema"]["properties"]["stars"],
        json!({ "type": "number", "minimum": 1.0, "maximum": 5.0 })
    );
    let notes = &tool("notes_add_all")["inputSchema"]["properties"]["notes"];
    assert_eq!(notes["items"]["required"], json!(["text"]));
    assert_eq!(notes["items"]["properties"]["stars"]["maximum"], 5.0);
    let more = tool("notes_add_all")["inputSchema"]["properties"].clone();
    assert_eq!(
        (&more["skip"]["items"]["type"], &more["last"]["enum"]),
        (&json!("string"), &json!(["b", "c"]))
    );
    assert_eq!(answers[3]["isError"], true);
    assert_eq!(answers[4]["isError"], true);
    let rows = all(&treeline);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0][0], "From an AI");
}

/// Whoever makes a plugin hears about it when it's installed, not whoever uses it later.
#[test]
fn a_plugin_with_a_mistake_isnt_installed() {
    let cases: [(&str, &str, &str); 15] = [
        (
            "migrations/004_more.sql",
            "DELETE FROM sys_transactions",
            "cannot write",
        ),
        (
            "migrations/004_more.sql",
            "COPY plugin_notes.notes TO '/tmp/notes.csv'",
            "can only create and change tables",
        ),
        (
            "commands/remove.sql",
            "DELETE FROM plugin_notes.notes WHERE text = $text; COPY plugin_notes.notes TO '/tmp/notes.csv'",
            "can only read and change data",
        ),
        (
            "commands/remove.sql",
            "DELETE FROM plugin_notes.notes WHERE text = $text; DROP TABLE plugin_notes.notes",
            "can only read and change data",
        ),
        (
            "migrations/004_more.sql",
            "ALTER TABLE plugin_notes.notes ADD COLUMN x VARCHAR; -- with; semicolons",
            "doesn't work in the app",
        ),
        (
            "migrations/004_more.sql",
            "CREATE MACRO plugin_notes.long(x) AS list_filter(x, lambda t: len(t) > 9)",
            "doesn't work in the app",
        ),
        ("queries/all.sql", "SELECT 1; SELECT 2", "one statement"),
        (
            "queries/all.sql",
            "SELECT * FROM read_csv('/etc/hosts')",
            "cannot read",
        ),
        (
            "commands/add.sql",
            "INSERT INTO plugin_notes.notes (text) VALUES ($txt)",
            "$txt",
        ),
        (
            "commands/add.sql",
            "INSERT INTO plugin_notes.notes (text) VALUES ($text)",
            "doesn't use $day",
        ),
        ("queries/extra.sql", "SELECT 1", "isn't described"),
        (
            "queries/all.sql",
            "DELETE FROM plugin_notes.notes",
            "changes something",
        ),
        (
            "queries/all.sql",
            "SELECT * FROM transactions",
            "cannot read",
        ),
        (
            "commands/remove.sql",
            "DELETE FROM sys_accounts WHERE name = $text",
            "cannot write",
        ),
        ("migrations/2_More.sql", "SELECT 1", "001_create_goals.sql"),
    ];
    for (file, sql, reason) in cases {
        let treeline = Treeline::new();
        let source = tempfile::tempdir().unwrap();
        write_plugin(source.path());
        std::fs::write(source.path().join(file), sql).unwrap();
        let (ok, text) = said(
            &treeline,
            &["plugin", "install", source.path().to_str().unwrap()],
        );
        assert!(!ok && text.contains(reason), "{file}: {text}");
        assert!(!treeline.path().join("plugins/notes").exists());
    }
}

#[test]
fn an_id_cant_be_a_path() {
    let treeline = Treeline::new();
    let source = tempfile::tempdir().unwrap();
    write_plugin(source.path());
    let mut manifest = manifest();
    manifest["id"] = json!("../../notes");
    manifest["permissions"]["schemaName"] = json!("plugin_notes");
    std::fs::write(source.path().join("manifest.json"), manifest.to_string()).unwrap();
    let args = ["plugin", "install", source.path().to_str().unwrap()];
    let (ok, text) = said(&treeline, &args);
    assert!(!ok && text.contains("can't be the ID"), "{text}");
}

/// The app runs the same setup from the plugin's page, and both remember it in the same table.
#[test]
fn what_the_app_has_set_up_isnt_done_again() {
    let treeline = with_notes();
    for sql in [
        "CREATE SCHEMA plugin_notes",
        "CREATE TABLE plugin_notes.schema_migrations (version INTEGER PRIMARY KEY, name VARCHAR NOT NULL, executed_at TIMESTAMP)",
        "CREATE TABLE plugin_notes.notes (text VARCHAR, day DATE, stars DOUBLE)",
        "INSERT INTO plugin_notes.notes (text) VALUES ('From before')",
        "INSERT INTO plugin_notes.schema_migrations VALUES (1, 'create_notes', now()::TIMESTAMP)",
    ] {
        treeline.tl(&["query", "--allow-writes", sql]);
    }
    assert_eq!(all(&treeline)[0][0], "From before");
    let done = "SELECT list(version ORDER BY version)::VARCHAR FROM plugin_notes.schema_migrations";
    let (_, text) = said(&treeline, &["query", done, "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["rows"][0][0],
        "[1, 2, 3]"
    );
}
