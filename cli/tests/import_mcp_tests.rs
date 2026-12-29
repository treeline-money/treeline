//! An AI importing a file through `tl mcp`

mod common;

use std::io::Write;
use std::process::Stdio;

use common::Treeline;
use serde_json::{json, Value};

const CHASE: &str = "\
Transaction Date,Post Date,Description,Category,Type,Amount,Memo
04/27/2026,04/28/2026,SHELL OIL,Gas,Sale,-41.10,
04/26/2026,04/27/2026,WHOLEFDS,Groceries,Sale,-84.50,
04/20/2026,04/20/2026,Payment Thank You-Mobile,,Payment,125.60,
";
const AMEX: &str = "\
Date,Description,Amount
04/27/2026,SHELL OIL,41.10
04/26/2026,WHOLEFDS,84.50
";

/// What the tool answers: a result, or what went wrong
fn call(tl: &Treeline, tool: &str, args: Value) -> Result<Value, String> {
    let mut mcp = tl
        .command(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    writeln!(mcp.stdin.take().unwrap(), "{request}").unwrap();
    let out = mcp.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    match answer["result"]["isError"].as_bool() {
        Some(true) => Err(text.to_string()),
        _ => Ok(serde_json::from_str(text).unwrap()),
    }
}

fn transactions(tl: &Treeline) -> i64 {
    tl.number("SELECT count(*) FROM transactions")
}

#[test]
fn it_shows_a_preview_first_then_imports_and_can_take_it_back() {
    let tl = Treeline::new();
    let new_card = json!({"csv": CHASE, "account": "Freedom", "create_account": true, "account_type": "credit"});
    let preview = call(&tl, "import_csv", new_card.clone()).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["new"], 3);
    assert_eq!(
        (&preview["money_in"], &preview["money_out"]),
        (&json!("125.60"), &json!("-125.60"))
    );
    assert!(
        preview["notes"].to_string().contains("category_column"),
        "{preview}"
    );
    assert_eq!(
        preview["first_transactions"][0],
        "2026-04-27 -41.10 SHELL OIL"
    );
    assert_eq!(tl.number("SELECT count(*) FROM sys_accounts"), 0);

    let mut for_real = new_card;
    for_real["dry_run"] = json!(false);
    for_real["category_column"] = json!("Category");
    let imported = call(&tl, "import_csv", for_real.clone()).unwrap();
    assert_eq!(imported["imported"], 3, "{imported}");
    let spent = "SELECT string_agg(array_to_string(tags, ',') || amount::DECIMAL(18,2)::VARCHAR, ' ' ORDER BY amount) FROM transactions WHERE amount < 0";
    assert_eq!(tl.value(spent), "groceries-84.50 gas-41.10");

    // The same file again, as after a retry
    let again = call(&tl, "import_csv", for_real).unwrap();
    assert_eq!(
        (&again["imported"], &again["already_there"]),
        (&json!(0), &json!(3))
    );

    call(&tl, "undo_import", json!({"undo": imported["undo"]})).unwrap();
    assert_eq!(transactions(&tl), 0);
}

#[test]
fn it_says_so_when_purchases_would_be_income() {
    let tl = Treeline::new();
    let rows: String = (1..=6)
        .map(|day| format!("04/0{day}/2026,SHOP,9.00\n"))
        .collect();
    let csv = format!("Date,Description,Amount\n{rows}");
    let args = json!({"csv": csv, "account": "Amex", "create_account": true});
    let preview = call(&tl, "import_csv", args).unwrap();
    assert!(
        preview["notes"].to_string().contains("count as income"),
        "{preview}"
    );

    let card =
        json!({"csv": AMEX, "account": "Amex", "create_account": true, "account_type": "credit"});
    let preview = call(&tl, "import_csv", card).unwrap();
    assert_eq!(preview["read_as"]["flip_signs"], true);
    assert_eq!(preview["money_out"], "-125.60");
}

#[test]
fn it_opens_files_a_bank_could_have_written_and_no_others() {
    let tl = Treeline::new();
    let import = |file: &str, content: &str| {
        let path = tl.path().join(file);
        std::fs::write(&path, content).unwrap();
        call(
            &tl,
            "import_csv",
            json!({"path": path, "account": "Checking", "create_account": true}),
        )
    };
    assert_eq!(import("bank.CSV", CHASE).unwrap()["new"], 3);
    let refused = import("id_rsa", "secret").unwrap_err();
    assert!(
        refused.contains(".csv") && !refused.contains("secret"),
        "{refused}"
    );
    let missing = json!({"path": tl.path().join("no.csv"), "account": "Checking"});
    assert!(call(&tl, "import_csv", missing)
        .unwrap_err()
        .contains("no file"));
}

#[test]
fn it_says_what_is_missing() {
    let tl = Treeline::new();
    let no_file = call(&tl, "import_csv", json!({"account": "Checking"})).unwrap_err();
    assert!(no_file.contains("csv"), "{no_file}");
    let no_account = call(
        &tl,
        "import_csv",
        json!({"csv": CHASE, "account": "Checking"}),
    );
    assert!(no_account.unwrap_err().contains("No accounts found"));
    let not_a_bank = json!({"csv": "a,b\n1,2\n", "account": "Checking", "create_account": true});
    assert!(call(&tl, "import_csv", not_a_bank)
        .unwrap_err()
        .contains("The file has: a, b"));
    assert_eq!(tl.number("SELECT count(*) FROM sys_accounts"), 0);

    let status = call(&tl, "status", json!({})).unwrap();
    assert!(
        status["getting_started"].to_string().contains("import_csv"),
        "{status}"
    );
}
