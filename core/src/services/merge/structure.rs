//! Treeline or a plugin can be newer on one side: then that has tables, columns and views
//! the other one and the last common version don't. Rows can only be compared if they have
//! the same columns, and what comes out has to have everything the newer side set up,
//! because that isn't done again.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use duckdb::Connection;

const ALL: [&str; 3] = ["base", "local", "hub"];
const SIDES: [&str; 2] = ["local", "hub"];

/// Something in each of the databases that has it: database -> how it's made
type Made = BTreeMap<String, String>;

/// Give all three attached databases what either side added.
pub(super) fn align(conn: &Connection) -> Result<()> {
    for (name, made) in list(
        conn,
        "SELECT database_name, schema_name || '.' || table_name, sql FROM duckdb_tables()
         WHERE NOT temporary",
    )? {
        // If it was there before and one side doesn't have it anymore, that's how it is.
        if made.contains_key("base") {
            continue;
        }
        let schema = name.split('.').next().unwrap_or_default();
        let Some(sql) = newer_first(conn, schema)?.iter().find_map(|s| made.get(*s)) else {
            continue;
        };
        for database in ALL.iter().filter(|d| !made.contains_key(**d)) {
            conn.execute_batch(&format!(
                "USE {database}; CREATE SCHEMA IF NOT EXISTS {}; {sql}",
                quoted(schema)
            ))
            .with_context(|| format!("Failed to add the table {name}"))?;
        }
    }
    add_columns(conn)?;

    // What's merged starts from the base, so that's what needs the rest. If something can't
    // be made there, because it needs what one side removed, that's no reason not to sync.
    let others = [
        "SELECT database_name, schema_name || '.' || index_name, sql FROM duckdb_indexes()
         WHERE NOT is_unique",
        "SELECT database_name, schema_name || '.' || view_name,
                replace(sql, 'CREATE VIEW', 'CREATE OR REPLACE VIEW')
         FROM duckdb_views() WHERE NOT internal",
        r#"SELECT database_name, schema_name || '.' || function_name,
                format('CREATE OR REPLACE MACRO "{}"."{}"({}) AS {} {}', schema_name, function_name,
                    array_to_string(parameters, ', '),
                    CASE function_type WHEN 'table_macro' THEN 'TABLE' ELSE '' END, macro_definition)
         FROM duckdb_functions() WHERE NOT internal AND macro_definition IS NOT NULL"#,
    ];
    let mut missing = Vec::new();
    for sql in others {
        for (name, made) in list(conn, sql)? {
            let schema = name.split('.').next().unwrap_or_default();
            let sides = newer_first(conn, schema)?;
            let new = sides.iter().find_map(|side| {
                let sql = made.get(*side)?;
                (Some(sql) != made.get("base")).then_some(sql)
            });
            missing.extend(new.cloned());
        }
    }
    conn.execute_batch("USE base")?;
    // A view can need another one.
    loop {
        let before = missing.len();
        missing.retain(|sql| conn.execute_batch(sql).is_err());
        if missing.is_empty() || missing.len() == before {
            break;
        }
    }
    conn.execute_batch("USE memory")?;
    Ok(())
}

fn add_columns(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT c.schema_name, c.table_name, c.column_name, c.database_name, c.data_type,
                c.column_default
         FROM duckdb_columns() c
         JOIN duckdb_tables() t USING (database_name, schema_name, table_name)
         WHERE NOT t.temporary ORDER BY c.column_index",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            (row.get(0)?, row.get(1)?),
            row.get(2)?,
            row.get(3)?,
            (row.get(4)?, row.get(5)?),
        ))
    })?;
    type Column = (String, Option<String>);
    let mut tables: BTreeMap<(String, String), BTreeMap<String, Vec<(String, Column)>>> =
        BTreeMap::new();
    for row in rows {
        let (table, column, database, made): (_, String, String, Column) = row?;
        let databases = tables.entry(table).or_default();
        databases.entry(database).or_default().push((column, made));
    }
    for ((schema, table), databases) in &tables {
        for (database, has) in databases {
            let mut known: BTreeSet<&String> = has.iter().map(|(name, _)| name).collect();
            for (name, (kind, default)) in databases.values().flatten() {
                if !known.insert(name) {
                    continue;
                }
                let default = default
                    .as_ref()
                    .map_or(String::new(), |d| format!(" DEFAULT {d}"));
                conn.execute_batch(&format!(
                    "ALTER TABLE {database}.{}.{} ADD COLUMN {} {kind}{default}",
                    quoted(schema),
                    quoted(table),
                    quoted(name),
                ))
                .with_context(|| format!("Failed to add the column {table}.{name}"))?;
            }
        }
    }
    Ok(())
}

fn list(conn: &Connection, sql: &str) -> Result<BTreeMap<String, Made>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let mut found: BTreeMap<String, Made> = BTreeMap::new();
    for row in rows {
        let (database, name, sql): (String, String, String) = row?;
        found.entry(name).or_default().insert(database, sql);
    }
    Ok(found)
}

/// The side where more was set up in this schema comes first. Of two that are the same,
/// the hub.
fn newer_first(conn: &Connection, schema: &str) -> Result<[&'static str; 2]> {
    let table = match schema {
        "main" => "sys_migrations",
        _ => "schema_migrations",
    };
    let mut done = [0i64; 2];
    for (side, done) in SIDES.iter().zip(&mut done) {
        // Not every schema has this.
        let sql = format!("SELECT count(*) FROM {side}.{}.{table}", quoted(schema));
        *done = conn.query_row(&sql, [], |row| row.get(0)).unwrap_or(0);
    }
    let [local, hub] = done;
    Ok(match local > hub {
        true => ["local", "hub"],
        false => ["hub", "local"],
    })
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
