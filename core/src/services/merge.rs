//! Merging two devices' data when both changed since they last had the same.
//!
//! diffy-duck finds what changed, row by row. This is what the changes mean: which
//! rows are the same thing, what's only bookkeeping, and which changes belong
//! together. Nobody is asked about anything they didn't do themselves.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use diffy_duck::{
    DatabaseConfig, Diff3ChangeOrigin as Origin, Diff3Conflict, Diff3Report, Diff3RowChange,
    Diff3Side as Side, DiffOptions, Merge3Strategy, Row, TableRef,
};
use duckdb::Connection;

use crate::adapters::duckdb::{base_config, ensure_encryption_support, DuckDbRepository};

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
    pub fn new(base: &Path, local: &Path, hub: &Path, key: Option<&str>) -> Result<Self> {
        let dir = tempfile::TempDir::new()?;
        let files = Files {
            merged: dir.path().join("merged.duckdb"),
            local: local.to_path_buf(),
            hub: hub.to_path_buf(),
            key: key.map(str::to_string),
            _dir: dir,
        };
        std::fs::copy(base, &files.merged)?;
        // One of them can come from an older version, with other columns.
        for path in [&files.merged, &files.local, &files.hub] {
            DuckDbRepository::new(path, key)?.ensure_schema()?;
        }
        files
            .match_rows()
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
        Ok(std::fs::read(&files.merged)?)
    }
}

impl Files {
    fn config(&self, path: &Path) -> DatabaseConfig {
        let config = DatabaseConfig::new(path.to_string_lossy());
        match &self.key {
            Some(key) => config.with_key(key),
            None => config,
        }
    }

    fn parts(&self) -> Result<HashMap<String, String>> {
        let repo = DuckDbRepository::new(&self.merged, self.key.as_deref())?;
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
    fn match_rows(&self) -> Result<()> {
        let conn = Connection::open_in_memory_with_flags(base_config()?)?;
        if self.key.is_some() {
            ensure_encryption_support(&conn)?;
        }
        let key = self.key.as_ref();
        let key = key.map_or(String::new(), |key| format!(" (ENCRYPTION_KEY '{key}')"));
        for (path, name) in [
            (&self.merged, "base"),
            (&self.local, "local"),
            (&self.hub, "hub"),
        ] {
            let path = path.display().to_string().replace('\'', "''");
            conn.execute_batch(&format!("ATTACH '{path}' AS {name}{key}"))?;
        }

        if same_from_bank(&conn, "sys_accounts", "account_id")? > 0 {
            // An id that's referred to can't be changed.
            conn.execute_batch(
                "INSERT INTO local.sys_accounts
                 SELECT a.* REPLACE (theirs AS account_id)
                 FROM local.sys_accounts a JOIN same ON account_id = mine",
            )?;
            change_ids(&conn, "account_id", &["account_id"], "sys_accounts")?;
            conn.execute_batch(
                "DELETE FROM local.sys_accounts WHERE account_id IN (SELECT mine FROM same)",
            )?;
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
        if same_from_bank(&conn, "sys_transactions", "transaction_id")? > 0 {
            let columns = ["transaction_id", "parent_transaction_id"];
            change_ids(&conn, "transaction_id", &columns, "")?;
            // Rules tag on both sides, maybe not in the same order.
            conn.execute_batch(
                "UPDATE local.sys_transactions AS l SET tags = h.tags
                 FROM hub.sys_transactions h JOIN same ON h.transaction_id = theirs
                 WHERE l.transaction_id = theirs AND list_sort(l.tags) = list_sort(h.tags)",
            )?;
            start_from_bank(
                &conn,
                "sys_transactions",
                "transaction_id",
                &[
                    ("account_id", "h.account_id"),
                    (
                        "description",
                        "coalesce(h.sf_description, nullif(trim(h.lf_description), ''), h.lf_merchant)",
                    ),
                    (
                        "amount",
                        "coalesce(try_cast(h.sf_amount AS DECIMAL(15,2)), h.lf_amount, h.amount)",
                    ),
                    ("transaction_date", "h.posted_date"),
                    (
                        "tags",
                        // Tags that a rule gave it are how it started.
                        "CASE WHEN h.tags_auto_applied AND NOT coalesce(l.tags_auto_applied, false) THEN h.tags
                              WHEN l.tags_auto_applied AND NOT coalesce(h.tags_auto_applied, false) THEN l.tags
                              ELSE [t FOR t IN coalesce(h.tags, []) IF list_contains(coalesce(l.tags, []), t)] END",
                    ),
                ],
            )?;
        }
        Ok(())
    }
}

/// Find what both sides got from the bank since the last common version. Fills the
/// table `same` with this device's and the hub's id for each. Returns how many.
fn same_from_bank(conn: &Connection, table: &str, id: &str) -> Result<usize> {
    let new = |side: &str, other: &str| {
        format!(
            "SELECT {id} AS id, coalesce('sf:' || sf_id, 'lf:' || lf_id) AS bank_id
             FROM {side}.{table}
             WHERE bank_id IS NOT NULL
               AND {id} NOT IN (SELECT {id} FROM base.{table})
               AND {id} NOT IN (SELECT {id} FROM {other}.{table})
             QUALIFY row_number() OVER (PARTITION BY bank_id ORDER BY {id}) = 1"
        )
    };
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TEMP TABLE same AS
         SELECT l.id AS mine, h.id AS theirs, bank_id
         FROM ({}) l JOIN ({}) h USING (bank_id)
         WHERE bank_id NOT IN (
             SELECT coalesce('sf:' || sf_id, 'lf:' || lf_id, '') FROM base.{table}
         )",
        new("local", "hub"),
        new("hub", "local"),
    ))?;
    Ok(conn.query_row("SELECT count(*) FROM same", [], |row| row.get(0))?)
}

/// Replace this device's ids by the hub's, in every table with one of these columns,
/// also the plugins'.
fn change_ids(conn: &Connection, id: &str, columns: &[&str], except: &str) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT c.schema_name, c.table_name, c.column_name
         FROM duckdb_columns() c JOIN duckdb_tables() t USING (database_name, schema_name, table_name)
         WHERE c.database_name = 'local' AND c.table_name <> ?",
    )?;
    let found = stmt
        .query_map([except], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<duckdb::Result<Vec<(String, String, String)>>>()?;
    for (schema, table, column) in found {
        if columns.contains(&column.as_str()) {
            conn.execute_batch(&format!(
                "UPDATE local.\"{schema}\".\"{table}\" SET \"{column}\" = theirs
                 FROM same WHERE \"{column}\" = mine"
            ))
            .with_context(|| format!("Failed to change {id} in {schema}.{table}"))?;
        }
    }
    Ok(())
}

/// Add rows both sides got from the bank to the last common version: with what both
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
    conn.execute_batch(&format!(
        "INSERT INTO base.{table} ({})
         SELECT {}
         FROM same
         JOIN local.{table} l ON l.{id} = theirs
         JOIN hub.{table} h ON h.{id} = theirs",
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
    let mut changed = after
        .iter()
        .filter(|(name, v)| before.get(*name) != Some(v));
    changed.any(|(name, _)| !is_bookkeeping(table, name))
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
        "sys_holding_snapshots" => false,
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
            Diff3RowChange::Removed {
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
            let lost =
                |winner: Side| *origin == only(other(winner)) && decided.contains(&whole(row));
            !(transactions && is_added && winner.is_some_and(lost))
        });
    }
}

#[cfg(test)]
mod tests;
