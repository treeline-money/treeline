//! Query command - execute SQL queries against the database

use std::io::{self, IsTerminal, Read};
use std::path::Path;

use anyhow::{Context, Result};
use comfy_table::{ContentArrangement, Table};

use super::get_context;
use treeline_core::adapters::duckdb::QueryResult;

pub fn run(
    sql: Option<&str>,
    file: Option<&Path>,
    format: &str,
    allow_writes: bool,
    preview: bool,
) -> Result<()> {
    // Get SQL from: argument, file, or stdin
    let sql_content = if let Some(sql) = sql {
        sql.to_string()
    } else if let Some(file_path) = file {
        std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read SQL file: {:?}", file_path))?
    } else if !std::io::stdin().is_terminal() {
        // Read from stdin if not a TTY
        let mut buffer = String::new();
        io::stdin()
            .read_to_string(&mut buffer)
            .context("Failed to read SQL from stdin")?;
        buffer
    } else {
        anyhow::bail!(
            "No SQL query provided. Use positional argument, --file, or pipe from stdin."
        );
    };

    let ctx = get_context()?;
    let result = if preview {
        ctx.query_service.preview_write(&sql_content)?
    } else if allow_writes {
        eprintln!("Warning: Write access enabled. Changes to the database are permanent.");
        ctx.query_service.execute_sql(&sql_content)?
    } else {
        ctx.query_service.execute_readonly(&sql_content).map_err(|e| {
            if e.to_string().contains("read-only") {
                anyhow::anyhow!("This query requires write access. Re-run with --allow-writes to modify the database.")
            } else {
                e
            }
        })?
    };

    print_result(&result, format)
}

pub fn print_result(result: &QueryResult, format: &str) -> Result<()> {
    match format {
        "json" => {
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        "csv" => {
            // CSV output
            println!("{}", result.columns.join(","));
            for row in &result.rows {
                let values: Vec<String> = row.iter().map(value_to_csv).collect();
                println!("{}", values.join(","));
            }
        }
        _ => {
            // Table output
            println!("{}", as_table(result));
            println!();
            println!("{} row(s) returned", result.row_count);
        }
    }

    Ok(())
}

fn as_table(result: &QueryResult) -> Table {
    let mut table = Table::new();
    table.set_content_arrangement(ContentArrangement::Dynamic);
    table.set_header(&result.columns);
    for row in &result.rows {
        let values: Vec<String> = row.iter().map(value_to_string).collect();
        table.add_row(values);
    }
    table
}

/// A few rows that are too wide for the terminal are easier to read one below the other.
pub fn print_rows(result: &QueryResult) {
    let table = as_table(result);
    let widths = table.column_max_content_widths();
    let needed: usize = widths.iter().map(|w| usize::from(*w) + 3).sum::<usize>() + 1;
    let nested = |v: &serde_json::Value| v.is_array() || v.is_object();
    let any_nested = result.rows.iter().flatten().any(nested);
    let fits = !any_nested && table.width().is_none_or(|w| needed <= usize::from(w));
    if result.rows.is_empty() {
        println!("Nothing there yet.");
    } else if fits || (!any_nested && result.rows.len() > 10) {
        println!("{table}");
    } else {
        let longest = result.columns.iter().map(|c| c.len()).max().unwrap_or(0);
        for (i, row) in result.rows.iter().enumerate() {
            if i > 0 {
                println!();
            }
            for (column, value) in result.columns.iter().zip(row) {
                // What's in a list goes below each other, and names before their values.
                let named = |entries: &serde_json::Map<String, serde_json::Value>| {
                    let mut entries: Vec<_> = entries.iter().filter(|e| !e.1.is_null()).collect();
                    entries.sort_by_key(|(k, _)| *k != "name");
                    let parts = entries.iter().map(|(k, v)| format!("{k} {}", plain(v)));
                    parts.collect::<Vec<String>>()
                };
                let lines = match value {
                    serde_json::Value::Null => vec!["-".to_string()],
                    serde_json::Value::Object(entries) => named(entries),
                    serde_json::Value::Array(all) => all
                        .iter()
                        .map(|v| match v {
                            serde_json::Value::Object(entries) => named(entries).join(", "),
                            other => plain(other),
                        })
                        .collect(),
                    other => vec![plain(other)],
                };
                for (i, line) in lines.iter().enumerate() {
                    let column = if i == 0 { column.as_str() } else { "" };
                    println!("{column:<longest$}  {line}");
                }
            }
        }
    }
}

/// 62 instead of 62.0
fn plain(v: &serde_json::Value) -> String {
    let text = value_to_string(v);
    let whole = v.is_f64().then(|| text.strip_suffix(".0")).flatten();
    whole.map(String::from).unwrap_or(text)
}

fn value_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "NULL".to_string(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        _ => v.to_string(),
    }
}

fn value_to_csv(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "".to_string(),
        serde_json::Value::String(s) => {
            if s.contains(',') || s.contains('"') || s.contains('\n') {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.clone()
            }
        }
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        _ => v.to_string(),
    }
}
