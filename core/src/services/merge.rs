//! Merging two devices' data when both changed since they last had the same.
//!
//! diffy-duck finds what changed, row by row. This is what the changes mean: which
//! rows are the same thing, what's only bookkeeping, and which changes belong
//! together. Nobody is asked about anything they didn't do themselves.

mod structure;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use diffy_duck::{
    DatabaseConfig, Diff3ChangeOrigin as Origin, Diff3Conflict, Diff3Report, Diff3RowChange,
    Diff3Side as Side, DiffOptions, Merge3Strategy, Row, TableRef,
};
use duckdb::Connection;
use serde_json::Value;

use crate::adapters::duckdb::{
    base_config, ensure_encryption_support, has_unfinished_changes, is_encrypted_file,
    DuckDbRepository,
};
use crate::services::import::generate_fingerprint;
use crate::services::EncryptionService;

/// In here, side A is this device and side B the hub.
pub(crate) struct Merge {
    files: Files,
    report: Diff3Report,
    /// For each part of a split, the transaction that was split
    parts: HashMap<String, String>,
}

struct Files {
    /// Starts as a copy of the last common version.
    merged: PathBuf,
    local: PathBuf,
    hub: PathBuf,
    key: Option<String>,
    _dir: tempfile::TempDir,
}

impl Merge {
    /// Compare both versions with the last one they had in common. `local` and
    /// `hub` have to be copies, because they get changed.
    /// `key`: of this device's database, if it's encrypted. The others may not be.
    /// `restored`: whether a backup was restored on this device since then.
    pub fn new([base, local, hub]: [&Path; 3], key: Option<&str>, restored: bool) -> Result<Self> {
        let dir = tempfile::TempDir::new()?;
        let files = Files {
            merged: dir.path().join("merged.duckdb"),
            local: local.to_path_buf(),
            hub: hub.to_path_buf(),
            key: key.map(str::to_string),
            _dir: dir,
        };
        std::fs::copy(base, &files.merged)?;
        // What comes out replaces the database of this device, so it's encrypted
        // if that is.
        if key.is_some() && !is_encrypted_file(&files.merged) {
            let folder = files._dir.path().to_path_buf();
            EncryptionService::new(folder, files.merged.clone()).rewrite(
                &files.merged,
                None,
                key,
            )?;
        }
        // One of them can come from an older version, with other columns.
        for path in [&files.merged, &files.local, &files.hub] {
            DuckDbRepository::new(path, files.key(path))?.ensure_schema()?;
        }
        files
            .match_rows(restored)
            .context("Failed to match the databases")?;

        let mut report = diffy_duck::diff3(
            &files.config(&files.merged),
            &files.config(&files.local),
            &files.config(&files.hub),
            &DiffOptions::default(),
        )
        .map_err(|e| anyhow::anyhow!("Failed to diff databases: {}", e))?;
        let ask = Ask::find(&report);
        ask.mark(&mut report);
        report.resolve(|table, conflict| ask.settle(table, conflict));
        let parts = files.parts()?;
        Ok(Self {
            files,
            report,
            parts,
        })
    }

    /// What changed on each side, and what somebody has to decide.
    pub fn report(&self) -> &Diff3Report {
        &self.report
    }

    pub fn has_changes(&self) -> bool {
        let Diff3Report {
            summary,
            new_tables,
            dropped_tables,
            ..
        } = &self.report;
        summary.total_non_conflicting + summary.total_conflicts > 0
            || !new_tables.is_empty()
            || !dropped_tables.is_empty()
    }

    /// Merge both sides' changes into one database. `winner` is who wins what's in
    /// conflict. Without one, there can't be any.
    pub fn finish(self, winner: Option<Side>) -> Result<Vec<u8>> {
        let Self {
            files,
            mut report,
            parts,
        } = self;
        keep_together(&mut report, &parts, winner);
        if let Some(side) = winner {
            report.resolve(|_, _| Some(side));
        }
        // For tables the last common version didn't have
        let strategy = match winner {
            None => Merge3Strategy::FailOnConflict,
            Some(Side::A) => Merge3Strategy::AcceptA,
            Some(Side::B) => Merge3Strategy::AcceptB,
        };
        let merged = diffy_duck::merge3_report(
            &files.config(&files.merged),
            &files.config(&files.local),
            &files.config(&files.hub),
            &report,
            &strategy,
        );
        match merged {
            // Everything that changed was put aside
            Ok(_) | Err(diffy_duck::DiffError::NothingToMerge) => {}
            Err(e) => anyhow::bail!("Failed to merge: {}", e),
        }
        // If there's no space, a change can be next to the file instead of in it, and
        // nobody says so. This does.
        let merged = DuckDbRepository::new(&files.merged, files.key(&files.merged))?;
        merged
            .checkpoint()
            .context("Failed to finish the merged database")?;
        anyhow::ensure!(
            !has_unfinished_changes(&files.merged),
            "Failed to finish the merged database"
        );
        Ok(std::fs::read(&files.merged)?)
    }
}

impl Files {
    /// The hub's data isn't encrypted yet if this device just turned that on.
    fn key(&self, path: &Path) -> Option<&str> {
        self.key.as_deref().filter(|_| is_encrypted_file(path))
    }

    fn config(&self, path: &Path) -> DatabaseConfig {
        let config = DatabaseConfig::new(path.to_string_lossy());
        match self.key(path) {
            Some(key) => config.with_key(key),
            None => config,
        }
    }

    fn parts(&self) -> Result<HashMap<String, String>> {
        let repo = DuckDbRepository::new(&self.merged, self.key(&self.merged))?;
        let parts = repo.execute_query(
            "SELECT transaction_id, parent_transaction_id FROM sys_transactions
             WHERE parent_transaction_id IS NOT NULL",
        )?;
        let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
        let rows = parts.rows.iter();
        Ok(rows.map(|row| (text(&row[0]), text(&row[1]))).collect())
    }

    /// Both devices can get the same account or transaction from the bank, and give
    /// it an id of their own. Give this device's the hub's id, and act as if both had
    /// started with what the bank sent. Then they're one row, with what people
    /// changed on either side.
    fn match_rows(&self, restored: bool) -> Result<()> {
        let conn = Connection::open_in_memory_with_flags(base_config()?)?;
        if self.key.is_some() {
            ensure_encryption_support(&conn)?;
        }
        for (path, name) in [
            (&self.merged, "base"),
            (&self.local, "local"),
            (&self.hub, "hub"),
        ] {
            let key = self.key(path);
            let key = key.map_or(String::new(), |key| format!(" (ENCRYPTION_KEY '{key}')"));
            let path = path.display().to_string().replace('\'', "''");
            conn.execute_batch(&format!("ATTACH '{path}' AS {name}{key}"))?;
        }

        structure::align(&conn)?;

        let same = same_from_bank(&conn, "sys_accounts", "account_id")?;
        conn.execute_batch(
            "CREATE TEMP TABLE found_again AS
             SELECT theirs AS account_id,
                    CASE WHEN b.account_id = mine THEN 'hub' ELSE 'local' END AS side
             FROM same JOIN base.sys_accounts b ON b.account_id IN (mine, theirs)",
        )?;
        if same > 0 {
            for name in ["local", "base"] {
                // An id that's referred to can't be changed.
                conn.execute_batch(&format!(
                    "INSERT INTO {name}.sys_accounts
                     SELECT a.* REPLACE (theirs AS account_id)
                     FROM {name}.sys_accounts a JOIN same ON account_id = mine"
                ))?;
                change_ids(&conn, name, "account_id", &["account_id"], "sys_accounts")?;
                conn.execute_batch(&format!(
                    "DELETE FROM {name}.sys_accounts WHERE account_id IN (SELECT mine FROM same)"
                ))?;
            }
            start_from_bank(
                &conn,
                "sys_accounts",
                "account_id",
                &[
                    ("name", "coalesce(h.sf_name, h.lf_name, h.name)"),
                    (
                        "currency",
                        "coalesce(h.sf_currency, h.lf_currency, h.currency)",
                    ),
                ],
            )?;
        }
        know_accounts_of_both(&conn)?;
        if same_from_bank(&conn, "sys_transactions", "transaction_id")? > 0 {
            start_together(
                &conn,
                &[
                    // Somebody can have moved it to an account that only they have.
                    (
                        "account_id",
                        "CASE WHEN h.account_id IN (SELECT account_id FROM base.sys_accounts)
                              THEN h.account_id ELSE l.account_id END",
                    ),
                    (
                        "description",
                        "coalesce(h.sf_description, nullif(trim(h.lf_description), ''), h.lf_merchant)",
                    ),
                    (
                        "amount",
                        "coalesce(try_cast(h.sf_amount AS DECIMAL(15,2)), h.lf_amount, h.amount)",
                    ),
                    ("transaction_date", "h.posted_date"),
                ],
            )?;
        }
        if same_from_file(&conn)? > 0 {
            start_together(
                &conn,
                &[
                    ("account_id", "same.account_id"),
                    ("description", "same.description"),
                    ("amount", "same.amount"),
                    ("transaction_date", "same.day"),
                ],
            )?;
        }
        // The balances in a file are the same on both too.
        conn.execute_batch(
            "DELETE FROM local.sys_balance_snapshots AS l USING hub.sys_balance_snapshots h
             WHERE (l.account_id, l.snapshot_time, l.balance, l.source)
                 = (h.account_id, h.snapshot_time, h.balance, h.source)
               AND l.source IN ('csv_import', 'backfill') AND l.snapshot_id <> h.snapshot_id
               AND l.snapshot_id NOT IN (SELECT snapshot_id FROM base.sys_balance_snapshots)
               AND h.snapshot_id NOT IN (SELECT snapshot_id FROM base.sys_balance_snapshots)",
        )?;
        if restored {
            started_over(&conn, "local", "true")?;
        }
        for side in ["local", "hub"] {
            let accounts = format!("SELECT account_id FROM found_again WHERE side = '{side}'");
            started_over(&conn, side, &format!("account_id IN ({accounts})"))?;
        }
        order_tags(&conn)?;
        merge_bank_settings(&conn)
    }
}

/// One side restored a backup, or removed an account and found it at the bank again.
/// What the bank sent before that isn't there, or not yet. That doesn't mean somebody
/// deleted it, so act as if only the other side ever had it.
fn started_over(conn: &Connection, side: &str, accounts: &str) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TEMP TABLE gone_accounts AS
         SELECT account_id FROM base.sys_accounts
         WHERE coalesce(sf_id, lf_id) IS NOT NULL AND {accounts}
           AND account_id NOT IN (SELECT account_id FROM {side}.sys_accounts);
         CREATE OR REPLACE TEMP TABLE gone AS
         SELECT transaction_id FROM base.sys_transactions
         WHERE coalesce(sf_id, lf_id) IS NOT NULL AND {accounts}
           AND transaction_id NOT IN (SELECT transaction_id FROM {side}.sys_transactions);
         DELETE FROM base.sys_transactions
         WHERE transaction_id IN (FROM gone) OR parent_transaction_id IN (FROM gone)
            OR account_id IN (FROM gone_accounts);
         DELETE FROM base.sys_balance_snapshots
         WHERE account_id IN (FROM gone_accounts) OR (source = 'sync' AND {accounts}
           AND snapshot_id NOT IN (SELECT snapshot_id FROM {side}.sys_balance_snapshots));
         DELETE FROM base.sys_holding_snapshots
         WHERE account_id IN (FROM gone_accounts) OR ({accounts}
           AND (account_id, as_of) NOT IN (SELECT (account_id, as_of) FROM {side}.sys_holding_snapshots));
         DELETE FROM base.sys_accounts WHERE account_id IN (FROM gone_accounts);"
    ))?;
    Ok(())
}

/// The settings of all of a bank's accounts are in one column. If both sides changed
/// them, but not for the same account, give both all of it.
fn merge_bank_settings(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT integration_name, b.integration_settings::VARCHAR,
                l.integration_settings::VARCHAR, h.integration_settings::VARCHAR
         FROM base.sys_integrations b
         JOIN local.sys_integrations l USING (integration_name)
         JOIN hub.sys_integrations h USING (integration_name)",
    )?;
    let banks = stmt
        .query_map([], |row| {
            Ok((row.get(0)?, [row.get(1)?, row.get(2)?, row.get(3)?]))
        })?
        .collect::<duckdb::Result<Vec<(String, [String; 3])>>>()?;
    for (bank, settings) in banks {
        let [base, local, hub] = settings.map(|text| serde_json::from_str(&text));
        let Some(merged) = merge_json(&base?, &local?, &hub?) else {
            continue; // That's a question
        };
        for side in ["local", "hub"] {
            conn.execute(
                &format!(
                    "UPDATE {side}.sys_integrations SET integration_settings = ?
                     WHERE integration_name = ?"
                ),
                [&merged.to_string(), &bank],
            )?;
        }
    }
    Ok(())
}

/// None if both changed the same thing, to something else.
fn merge_json(base: &Value, a: &Value, b: &Value) -> Option<Value> {
    // Off is the same as never set.
    let same = |x: &Value, y: &Value| {
        let off = |v: &Value| v.is_null() || *v == Value::Bool(false);
        x == y || (off(x) && off(y))
    };
    if same(a, b) || same(a, base) {
        return Some(b.clone());
    }
    if same(b, base) {
        return Some(a.clone());
    }
    // Before the first setting there's nothing at all.
    let nothing = serde_json::Map::new();
    let inside = |value| match value {
        &Value::Null => Some(&nothing),
        value => value.as_object(),
    };
    let (a, b) = (inside(a)?, inside(b)?);
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let of = |object: &serde_json::Map<String, Value>, key| object.get(key).cloned();
    keys.into_iter()
        .map(|key| {
            let [a, b] = [a, b].map(|side| of(side, key).unwrap_or_default());
            Some((key.clone(), merge_json(&base[key.as_str()], &a, &b)?))
        })
        .collect::<Option<serde_json::Map<_, _>>>()
        .map(|merged| Value::Object(merged.into_iter().filter(|(_, v)| !v.is_null()).collect()))
}

/// Find what both sides got from the bank, but have under another id. Mostly that's
/// new since the last common version. If a backup was restored or an account removed,
/// one side can also have got something from before again. Fills the table `same` with
/// this device's and the hub's id for each. Returns how many.
fn same_from_bank(conn: &Connection, table: &str, id: &str) -> Result<usize> {
    let only_on = |side: &str, other: &str| {
        format!(
            "SELECT {id} AS id, coalesce('sf:' || sf_id, 'lf:' || lf_id) AS bank_id
             FROM {side}.{table}
             WHERE bank_id IS NOT NULL AND {id} NOT IN (SELECT {id} FROM {other}.{table})
             QUALIFY row_number() OVER (PARTITION BY bank_id ORDER BY {id}) = 1"
        )
    };
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TEMP TABLE same AS
         SELECT l.id AS mine, h.id AS theirs, bank_id
         FROM ({}) l JOIN ({}) h USING (bank_id)
         WHERE (SELECT count(*) FROM base.{table} WHERE {id} IN (l.id, h.id)) < 2",
        only_on("local", "hub"),
        only_on("hub", "local"),
    ))?;
    Ok(conn.query_row("SELECT count(*) FROM same", [], |row| row.get(0))?)
}

/// If a sync was cut off after one side got everything, both have the same new account,
/// but the last common version doesn't. Everything that's in it needs the account there.
/// If they call it differently, there's no telling who changed that, so it's a question.
fn know_accounts_of_both(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE OR REPLACE TEMP TABLE same AS
         SELECT account_id AS mine, account_id AS theirs
         FROM local.sys_accounts JOIN hub.sys_accounts USING (account_id)
         WHERE account_id NOT IN (SELECT account_id FROM base.sys_accounts)",
    )?;
    let originals = [
        ("name", "coalesce(h.sf_name, h.lf_name, '')"),
        ("currency", "coalesce(h.sf_currency, h.lf_currency, '')"),
    ];
    start_from_bank(conn, "sys_accounts", "account_id", &originals)
}

/// Find what both sides imported from a file since the last common version. That's the
/// same if it looked the same in the file, like when it's imported twice on one device.
/// Fills the table `same`, with what was in the file. Returns how many.
fn same_from_file(conn: &Connection) -> Result<usize> {
    let only_on = |side: &str, other: &str| {
        // The same can be in a file more than once. Then those that still are most alike
        // go together: if both sides deleted one of two, one of them has to be left.
        format!(
            "SELECT *, row_number() OVER (PARTITION BY csv_fingerprint ORDER BY
                 deleted_at IS NULL, coalesce(array_to_string(list_sort(tags), chr(31)), ''),
                 coalesce(notes, ''), transaction_id) AS n
             FROM {side}.sys_transactions
             WHERE csv_fingerprint IS NOT NULL AND coalesce(sf_id, lf_id) IS NULL
               AND transaction_id NOT IN (SELECT transaction_id FROM base.sys_transactions)
               AND transaction_id NOT IN (SELECT transaction_id FROM {other}.sys_transactions)"
        )
    };
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TEMP TABLE same AS
         SELECT l.transaction_id AS mine, h.transaction_id AS theirs, csv_fingerprint,
                h.account_id, h.transaction_date AS day, h.amount, h.description,
                (l.account_id, l.transaction_date, l.amount, l.description)
                    IS DISTINCT FROM (h.account_id, h.transaction_date, h.amount, h.description)
                    AS changed
         FROM ({}) l JOIN ({}) h USING (csv_fingerprint, n)",
        only_on("local", "hub"),
        only_on("hub", "local"),
    ))?;

    // Somebody changed these on one side, or both. The fingerprint says what it was.
    let mut stmt = conn.prepare(
        "SELECT theirs, same.csv_fingerprint, [l.account_id, h.account_id],
                [l.transaction_date::VARCHAR, h.transaction_date::VARCHAR],
                [l.amount::VARCHAR, h.amount::VARCHAR], [l.description, h.description]
         FROM same JOIN local.sys_transactions l ON l.transaction_id = mine
         JOIN hub.sys_transactions h ON h.transaction_id = theirs
         WHERE changed",
    )?;
    let changed = stmt
        .query_map([], |row| {
            let either = |i| -> duckdb::Result<Vec<Option<String>>> {
                let duckdb::types::Value::List(values) = row.get(i)? else {
                    return Ok(Vec::new());
                };
                let text = values.into_iter().map(|v| match v {
                    duckdb::types::Value::Text(text) => Some(text),
                    _ => None,
                });
                Ok(text.collect())
            };
            let id: String = row.get(0)?;
            let fingerprint: String = row.get(1)?;
            Ok((
                id,
                fingerprint,
                [either(2)?, either(3)?, either(4)?, either(5)?],
            ))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    for (id, fingerprint, values) in changed {
        match in_the_file(&fingerprint, &values) {
            Some((account, day, amount, description)) => conn.execute(
                "UPDATE same SET account_id = ?, day = ?, amount = ?, description = ?
                 WHERE theirs = ?",
                duckdb::params![account, day, amount, description, id],
            )?,
            // Both changed too much to tell. Then they stay two.
            None => conn.execute("DELETE FROM same WHERE theirs = ?", [&id])?,
        };
    }
    Ok(conn.query_row("SELECT count(*) FROM same", [], |row| row.get(0))?)
}

/// Which of these accounts, dates, amounts and descriptions were in the file.
fn in_the_file(
    fingerprint: &str,
    [accounts, days, amounts, descriptions]: &[Vec<Option<String>>; 4],
) -> Option<(String, String, String, Option<String>)> {
    let mut found: Option<(String, String, String, Option<String>)> = None;
    for account in accounts.iter().flatten() {
        for day in days.iter().flatten() {
            for amount in amounts.iter().flatten() {
                for description in descriptions {
                    let (Ok(date), Ok(value)) = (day.parse(), amount.parse()) else {
                        continue;
                    };
                    let this = generate_fingerprint(account, &date, &value, description.as_deref());
                    if this != fingerprint {
                        continue;
                    }
                    let description = match &found {
                        // "COFFEE" and "Coffee" are the same for a fingerprint.
                        Some(other) if other.3 != *description => None,
                        _ => description.clone(),
                    };
                    found = Some((account.clone(), day.clone(), amount.clone(), description));
                }
            }
        }
    }
    found
}

/// The same tags in another order aren't a change. Give them the hub's order, or else
/// the one they had.
fn order_tags(conn: &Connection) -> Result<()> {
    for (side, other) in [("base", "hub"), ("local", "base"), ("local", "hub")] {
        conn.execute_batch(&format!(
            "UPDATE {side}.sys_transactions AS t SET tags = o.tags
             FROM {other}.sys_transactions o
             WHERE t.transaction_id = o.transaction_id AND t.tags <> o.tags
               AND list_sort(t.tags) = list_sort(o.tags)"
        ))?;
    }
    Ok(())
}

/// Give this device's transactions in `same` the hub's id, and act as if both had
/// started with the original: what the bank sent, or what was in the file.
fn start_together(conn: &Connection, originals: &[(&str, &str)]) -> Result<()> {
    let columns = ["transaction_id", "parent_transaction_id"];
    for name in ["local", "base"] {
        change_ids(conn, name, "transaction_id", &columns, "")?;
    }
    // One side starts again with the whole. The other may have split it. If both have
    // the same parts, it's not a new start: a backup from before it had this id was
    // restored.
    conn.execute_batch(
        "DELETE FROM base.sys_transactions
         WHERE parent_transaction_id IN (SELECT theirs FROM same)
           AND (transaction_id NOT IN (SELECT transaction_id FROM local.sys_transactions)
             OR transaction_id NOT IN (SELECT transaction_id FROM hub.sys_transactions))",
    )?;
    // Each import has its own number.
    conn.execute_batch(
        "UPDATE local.sys_transactions AS l SET csv_batch_id = h.csv_batch_id
         FROM hub.sys_transactions h JOIN same ON h.transaction_id = theirs
         WHERE l.transaction_id = theirs",
    )?;
    // Tags that a rule gave it are how it started.
    let tags = "CASE WHEN h.tags_auto_applied AND NOT coalesce(l.tags_auto_applied, false) THEN h.tags
                     WHEN l.tags_auto_applied AND NOT coalesce(h.tags_auto_applied, false) THEN l.tags
                     ELSE [t FOR t IN coalesce(h.tags, []) IF list_contains(coalesce(l.tags, []), t)] END";
    let originals = [originals, &[("tags", tags)]].concat();
    start_from_bank(conn, "sys_transactions", "transaction_id", &originals)
}

/// Replace this device's ids by the hub's, in every table with one of these columns,
/// also the plugins'.
fn change_ids(
    conn: &Connection,
    database: &str,
    id: &str,
    columns: &[&str],
    except: &str,
) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT c.schema_name, c.table_name, c.column_name
         FROM duckdb_columns() c JOIN duckdb_tables() t USING (database_name, schema_name, table_name)
         WHERE c.database_name = ? AND c.table_name <> ?",
    )?;
    let found = stmt
        .query_map([database, except], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<duckdb::Result<Vec<(String, String, String)>>>()?;
    for (schema, table, column) in found {
        if columns.contains(&column.as_str()) {
            let table = format!("{database}.\"{schema}\".\"{table}\"");
            let change = format!(
                "UPDATE {table} SET \"{column}\" = theirs FROM same WHERE \"{column}\" = mine"
            );
            // Something can still be there from before the account was removed. What's
            // newer takes its place.
            let make_room =
                format!("DELETE FROM {table} WHERE \"{column}\" IN (SELECT theirs FROM same)");
            conn.execute_batch(&change)
                .or_else(|_| conn.execute_batch(&format!("{make_room}; {change}")))
                .with_context(|| format!("Failed to change {id} in {table}"))?;
        }
    }
    Ok(())
}

/// Put rows both sides got from the bank in the last common version: with what both
/// agree on, and otherwise what it was before anybody changed it.
fn start_from_bank(
    conn: &Connection,
    table: &str,
    id: &str,
    originals: &[(&str, &str)],
) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT column_name, is_nullable FROM duckdb_columns()
         WHERE database_name = 'base' AND schema_name = 'main' AND table_name = ?
         ORDER BY column_index",
    )?;
    let columns = stmt
        .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<duckdb::Result<Vec<(String, bool)>>>()?;
    let names: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
    let values: Vec<String> = columns
        .iter()
        .map(|(name, nullable)| {
            let original = originals.iter().find(|(column, _)| column == name);
            let original = match original {
                Some((_, sql)) => sql.to_string(),
                None if *nullable => "NULL".to_string(),
                None => format!("h.{name}"),
            };
            format!("CASE WHEN l.{name} IS NOT DISTINCT FROM h.{name} THEN h.{name} ELSE {original} END")
        })
        .collect();
    let rows = format!(
        "FROM same
         JOIN local.{table} l ON l.{id} = theirs
         JOIN hub.{table} h ON h.{id} = theirs"
    );
    let changes: Vec<String> = names
        .iter()
        .zip(&values)
        .filter(|(name, _)| **name != id)
        .map(|(name, value)| format!("{name} = {value}"))
        .collect();
    conn.execute_batch(&format!(
        "UPDATE base.{table} SET {} {rows} WHERE base.{table}.{id} = theirs;
         INSERT INTO base.{table} ({}) SELECT {} {rows}
         WHERE theirs NOT IN (SELECT {id} FROM base.{table})",
        changes.join(", "),
        names.join(", "),
        values.join(", ")
    ))?;
    Ok(())
}

/// Columns that sync, or Treeline itself, keep up to date. Not what people fill in.
fn is_bookkeeping(table: &TableRef, column: &str) -> bool {
    const ANYWHERE: [&str; 6] = [
        "created_at",
        "updated_at",
        "applied_at",
        "last_synced_at",
        "external_ids",
        "tags_auto_applied",
    ];
    let from_bank = match table.name.as_str() {
        "sys_accounts" => {
            ["balance", "institution_url", "institution_domain"].contains(&column)
                || column.starts_with("sf_")
                || column.starts_with("lf_")
        }
        "sys_transactions" => column.starts_with("sf_") || column.starts_with("lf_"),
        _ => false,
    };
    from_bank || ANYWHERE.contains(&column)
}

/// Whether somebody changed this row, other than the bank.
fn changed_by_hand(table: &TableRef, before: &Row, after: &Row) -> bool {
    let deleted = |row: &Row| row.get("deleted_at").is_some_and(|v| !v.is_null());
    // Deleted on both, only not at the same moment
    let still_deleted = deleted(before) && deleted(after);
    let mut changed = after
        .iter()
        .filter(|(name, v)| before.get(*name) != Some(v));
    changed.any(|(name, _)| {
        !(is_bookkeeping(table, name) || (still_deleted && name.as_str() == "deleted_at"))
    })
}

/// Whether somebody added this row, other than a sync.
fn added_by_hand(table: &TableRef, row: &Row) -> bool {
    let has = |column: &str| row.get(column).is_some_and(|v| !v.is_null());
    match table.name.as_str() {
        "sys_transactions" => {
            let by_rule = row.get("tags_auto_applied").and_then(|v| v.as_bool()) == Some(true);
            let tagged = !["null", "[]", "\"[]\""].contains(&row["tags"].to_string().as_str());
            !(has("sf_id") || has("lf_id")) || has("notes") || (tagged && !by_rule)
        }
        "sys_balance_snapshots" => row.get("source").and_then(|s| s.as_str()) != Some("sync"),
        "sys_holding_snapshots" | "sys_account_syncs" => false,
        _ => true,
    }
}

/// The side whose value is newer, for text that sorts by time
fn newer(a: Option<&serde_json::Value>, b: Option<&serde_json::Value>) -> Side {
    let text = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).map(str::to_string);
    if text(a) > text(b) {
        Side::A
    } else {
        Side::B
    }
}

/// What people have to be asked about, although it's not the very same row and
/// column: one side removed something, and the other did more with it.
struct Ask {
    /// Accounts one side removed and somebody used on the other
    accounts: HashSet<String>,
    /// Transactions that either side split
    split: HashSet<String>,
}

impl Ask {
    fn find(report: &Diff3Report) -> Self {
        // An account somebody still used on the other side
        let removed = removed_accounts(report);
        let mut used: HashSet<String> = HashSet::new();
        for table in &report.tables {
            for change in &table.changes {
                let (row, by, by_hand) = match change {
                    Diff3RowChange::Added { row, origin, .. } => {
                        (row, origin, added_by_hand(&table.table, row))
                    }
                    Diff3RowChange::Removed {
                        row,
                        origin: origin @ Origin::Conflict,
                        modified_row: Some(modified),
                        ..
                    } => (row, origin, changed_by_hand(&table.table, row, modified)),
                    _ => continue,
                };
                let account = text(row, "account_id");
                if let Some((side, _)) = removed.get(&account) {
                    if by_hand && *by != only(*side) {
                        used.insert(account);
                    }
                }
            }
        }
        Self {
            accounts: used,
            split: parents(report),
        }
    }

    /// Make conflicts of them. diffy-duck doesn't see those by itself.
    fn mark(&self, report: &mut Diff3Report) {
        let mut added = 0;
        for table in &mut report.tables {
            let before = table.summary.conflicts;
            for change in &mut table.changes {
                match change {
                    Diff3RowChange::Removed {
                        row,
                        origin,
                        modified_row,
                        ..
                    } if table.table.name == "sys_accounts"
                        && *origin != Origin::Conflict
                        && self.accounts.contains(&text(row, "account_id")) =>
                    {
                        match origin {
                            Origin::OnlyA => table.summary.removed_a -= 1,
                            _ => table.summary.removed_b -= 1,
                        }
                        *origin = Origin::Conflict;
                        *modified_row = Some(row.clone());
                        table.summary.conflicts += 1;
                    }
                    // A transaction one side deleted or split, and the other changed
                    Diff3RowChange::Modified { column_changes, .. }
                        if table.table.name == "sys_transactions" =>
                    {
                        let by_hand = |by: Side| {
                            column_changes.iter().any(|c| {
                                (c.origin == only(by) || c.origin == Origin::Conflict)
                                    && !is_bookkeeping(&table.table, &c.column)
                            })
                        };
                        let deleted = column_changes.iter().position(|c| {
                            c.column == "deleted_at"
                                && match c.origin {
                                    Origin::OnlyA => !c.a_value.is_null() && by_hand(Side::B),
                                    Origin::OnlyB => !c.b_value.is_null() && by_hand(Side::A),
                                    _ => false,
                                }
                        });
                        if let Some(deleted) = deleted {
                            if !column_changes.iter().any(|c| c.origin == Origin::Conflict) {
                                table.summary.modified_both -= 1;
                                table.summary.conflicts += 1;
                            }
                            column_changes[deleted].origin = Origin::Conflict;
                        }
                    }
                    _ => {}
                }
            }
            added += table.summary.conflicts - before;
        }
        report.summary.total_conflicts += added;
        report.summary.total_non_conflicting -= added;
    }

    /// Decide what nobody needs to be asked about.
    fn settle(&self, table: &TableRef, conflict: Diff3Conflict) -> Option<Side> {
        // Both updated Treeline or a plugin, at different times
        if ["sys_migrations", "schema_migrations"].contains(&table.name.as_str()) {
            return Some(Side::B);
        }
        match conflict {
            Diff3Conflict::Column {
                key,
                change,
                row_changes,
            } => {
                // Deleted on both, only not at the same moment
                if table.name == "sys_transactions" && change.column == "deleted_at" {
                    let both = !change.a_value.is_null() && !change.b_value.is_null();
                    let split = self.split.contains(&text(key, "transaction_id"));
                    return (both && !split)
                        .then(|| newer(Some(&change.a_value), Some(&change.b_value)));
                }
                if !is_bookkeeping(table, &change.column) {
                    return None;
                }
                if change.column.ends_with("_at") {
                    return Some(newer(Some(&change.a_value), Some(&change.b_value)));
                }
                // What the bank said last
                let updated = row_changes.iter().find(|c| c.column == "updated_at");
                Some(updated.map_or(Side::B, |c| match c.origin {
                    Origin::OnlyA => Side::A,
                    Origin::Conflict => newer(Some(&c.a_value), Some(&c.b_value)),
                    _ => Side::B,
                }))
            }
            Diff3Conflict::Added { a, b } => {
                // Both split it, each in their own way
                let split = table.name == "sys_transactions"
                    && a.get("deleted_at") != b.get("deleted_at")
                    && self.split.contains(&text(a, "transaction_id"));
                if split {
                    return None;
                }
                let same = table.name == "sys_holding_snapshots" || !changed_by_hand(table, a, b);
                let times = ["created_at", "applied_at"].into_iter();
                let time = times.into_iter().find(|t| a.contains_key(*t))?;
                same.then(|| newer(a.get(time), b.get(time)))
            }
            Diff3Conflict::Removed {
                row,
                removed_by,
                modified,
            } => {
                let used = table.name == "sys_accounts"
                    && self.accounts.contains(&text(row, "account_id"));
                (!used && !changed_by_hand(table, row, modified)).then_some(removed_by)
            }
        }
    }
}

fn text(row: &Row, column: &str) -> String {
    let value = row.get(column).and_then(|v| v.as_str());
    value.unwrap_or_default().to_string()
}

fn other(side: Side) -> Side {
    match side {
        Side::A => Side::B,
        Side::B => Side::A,
    }
}

fn only(side: Side) -> Origin {
    match side {
        Side::A => Origin::OnlyA,
        Side::B => Origin::OnlyB,
    }
}

/// Transactions that either side split
fn parents(report: &Diff3Report) -> HashSet<String> {
    let tables = report.tables.iter();
    tables
        .filter(|t| t.table.name == "sys_transactions")
        .flat_map(|t| &t.changes)
        .filter_map(|change| match change {
            Diff3RowChange::Added { row, .. } => Some(text(row, "parent_transaction_id")),
            _ => None,
        })
        .filter(|id| !id.is_empty())
        .collect()
}

/// Accounts one side removed, with who did
fn removed_accounts(report: &Diff3Report) -> HashMap<String, (Side, bool)> {
    let tables = report.tables.iter();
    tables
        .filter(|t| t.table.name == "sys_accounts")
        .flat_map(|t| &t.changes)
        .filter_map(|change| match change {
            Diff3RowChange::Removed {
                row,
                origin,
                removed_by: Some(side),
                ..
            } => Some((
                text(row, "account_id"),
                (*side, *origin == Origin::Conflict),
            )),
            _ => None,
        })
        .collect()
}

/// Some rows only make sense together. Without an account there can't be its
/// transactions, and a split transaction would count twice if its parts did too. So
/// whoever wins one of them wins the others as well.
fn keep_together(report: &mut Diff3Report, parts: &HashMap<String, String>, winner: Option<Side>) {
    let whole = |row: &Row| {
        let id = text(row, "transaction_id");
        let parent = text(row, "parent_transaction_id");
        match parts.get(&id) {
            Some(whole) => whole.clone(),
            None if !parent.is_empty() => parent,
            None => id,
        }
    };
    let accounts = removed_accounts(report);
    let decided: HashSet<String> = report
        .tables
        .iter()
        .filter(|t| t.table.name == "sys_transactions")
        .flat_map(|t| &t.changes)
        .filter_map(|change| match change {
            Diff3RowChange::Modified {
                key,
                column_changes,
            } => column_changes
                .iter()
                .any(|c| c.column == "deleted_at" && c.origin == Origin::Conflict)
                .then(|| whole(key)),
            Diff3RowChange::Added {
                row,
                origin: Origin::Conflict,
                ..
            }
            | Diff3RowChange::Removed {
                row,
                origin: Origin::Conflict,
                ..
            } => Some(whole(row)),
            _ => None,
        })
        .collect();

    for table in &mut report.tables {
        if table.table.name == "sys_accounts" {
            continue;
        }
        let transactions = table.table.name == "sys_transactions";
        table.changes.retain_mut(|change| {
            let is_added = matches!(change, Diff3RowChange::Added { .. });
            let (row, origin) = match change {
                Diff3RowChange::Added { row, origin, .. } => (row, origin),
                Diff3RowChange::Removed { row, origin, .. } => (row, origin),
                Diff3RowChange::Modified {
                    key,
                    column_changes,
                } => {
                    if let Some(winner) = winner.filter(|_| transactions) {
                        let deleted = column_changes.iter_mut().find(|c| c.column == "deleted_at");
                        if let Some(deleted) = deleted.filter(|_| decided.contains(&whole(key))) {
                            deleted.origin = only(winner);
                        }
                    }
                    return true;
                }
            };
            if let Some((removed_by, conflict)) = accounts.get(&text(row, "account_id")) {
                let stays = *conflict && winner == Some(other(*removed_by));
                // Still there with everything in it, or gone with everything in it
                let dropped = if stays {
                    !is_added && *origin == only(*removed_by)
                } else {
                    is_added && *origin == only(other(*removed_by))
                };
                if dropped {
                    return false;
                }
            }
            // What the other side added or removed doesn't happen
            let lost =
                |winner: Side| *origin == only(other(winner)) && decided.contains(&whole(row));
            !(transactions && winner.is_some_and(lost))
        });
    }
}

#[cfg(test)]
mod tests;
