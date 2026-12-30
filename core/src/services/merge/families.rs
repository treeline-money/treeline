//! Transactions that both sides did something with, together with their parts. What comes
//! of them is decided in `together`. This finds what it needs to know.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use diffy_duck::{Diff3ChangeOrigin as Origin, Diff3Report, Diff3RowChange, Diff3Side, Row};
use duckdb::Connection;

use crate::adapters::duckdb::DuckDbRepository;

use super::together::{self, Family, Merged, Side, Versions};
use super::{changed_by_hand, is_bookkeeping, only, other, text};

pub(super) struct Families {
    /// By the id of the original. Only those that aren't the same everywhere.
    all: HashMap<String, Known>,
    /// The original of each part
    whole: HashMap<String, String>,
}

struct Known {
    family: Family,
    /// The ids of its parts, in the same order
    parts: Vec<String>,
    /// The accounts it's in, on either side
    accounts: HashSet<String>,
    /// What somebody has to be asked about. If there's something, it's about all of it.
    questions: Vec<String>,
}

impl Families {
    /// Find them in the attached databases `base`, `local` and `hub`.
    pub fn find(conn: &Connection) -> Result<Self> {
        let of = |name: &str| {
            format!(
                "(SELECT transaction_id, account_id, parent_transaction_id AS parent,
                         coalesce(epoch_us(deleted_at)::VARCHAR, 'shown') AS state
                  FROM {name}.sys_transactions)"
            )
        };
        let sql = format!(
            "WITH rows AS (
                 SELECT transaction_id AS id,
                        coalesce(h.parent, l.parent, b.parent, transaction_id) AS whole,
                        coalesce(b.state, 'missing') AS base,
                        coalesce(l.state, 'missing') AS local,
                        coalesce(h.state, 'missing') AS hub,
                        coalesce(l.account_id, b.account_id, h.account_id) AS mine,
                        coalesce(h.account_id, b.account_id, l.account_id) AS theirs
                 FROM {} b FULL JOIN {} l USING (transaction_id) FULL JOIN {} h USING (transaction_id))
             SELECT whole, id, base, local, hub, mine, theirs FROM rows
             WHERE whole IN (SELECT whole FROM rows WHERE base <> local OR base <> hub)
             ORDER BY whole, id",
            of("base"),
            of("local"),
            of("hub")
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map([], |row| {
            let state = |i: usize| -> duckdb::Result<together::Row> {
                Ok(match row.get::<_, String>(i)?.as_str() {
                    "missing" => together::Row::Missing,
                    "shown" => together::Row::Shown,
                    time => together::Row::Hidden(time.parse().unwrap_or_default()),
                })
            };
            let versions = Versions {
                base: state(2)?,
                local: state(3)?,
                hub: state(4)?,
                local_edited: false,
                hub_edited: false,
            };
            let accounts: [String; 2] = [row.get(5)?, row.get(6)?];
            let (whole, id): (String, String) = (row.get(0)?, row.get(1)?);
            Ok((whole, id, versions, accounts))
        })?;

        let mut found = Self {
            all: HashMap::new(),
            whole: HashMap::new(),
        };
        for row in rows {
            let (whole, id, versions, accounts) = row?;
            let known = found.all.entry(whole.clone()).or_insert_with(Known::new);
            known.accounts.extend(accounts);
            if id == whole {
                known.family.whole = versions;
            } else {
                known.family.parts.push(versions);
                known.parts.push(id.clone());
                found.whole.insert(id, whole);
            }
        }
        Ok(found)
    }

    /// Add what else both sides changed, and decide what somebody has to be asked about.
    pub fn judge(&mut self, report: &Diff3Report) {
        let tables = report.tables.iter();
        for table in tables.filter(|t| t.table.name == "sys_transactions") {
            for change in &table.changes {
                let (id, edited) = match change {
                    Diff3RowChange::Modified {
                        key,
                        column_changes,
                    } => {
                        let edited = |by: Diff3Side| {
                            column_changes.iter().any(|c| {
                                (c.origin == only(by) || c.origin == Origin::Conflict)
                                    && c.column != "deleted_at"
                                    && !is_bookkeeping(&table.table, &c.column)
                            })
                        };
                        (key, [edited(Diff3Side::A), edited(Diff3Side::B)])
                    }
                    Diff3RowChange::Removed {
                        row,
                        modified_row: Some(modified),
                        removed_by: Some(by),
                        ..
                    } => {
                        let edited = changed_by_hand(&table.table, row, modified);
                        let by_other = |side| edited && other(*by) == side;
                        (row, [by_other(Diff3Side::A), by_other(Diff3Side::B)])
                    }
                    _ => continue,
                };
                if let Some(versions) = self.versions(&text(id, "transaction_id")) {
                    [versions.local_edited, versions.hub_edited] = edited;
                }
            }
        }
        for (whole, known) in &mut self.all {
            known.judge(whole);
        }
    }

    fn versions(&mut self, id: &str) -> Option<&mut Versions> {
        let whole = self.whole.get(id).map_or(id, String::as_str);
        let known = self.all.get_mut(whole)?;
        match known.parts.iter().position(|part| part == id) {
            Some(part) => known.family.parts.get_mut(part),
            None => Some(&mut known.family.whole),
        }
    }

    /// The original transaction this is a part of, or its own id
    pub fn whole(&self, row: &Row) -> String {
        let id = text(row, "transaction_id");
        let parent = text(row, "parent_transaction_id");
        match self.whole.get(&id) {
            Some(whole) => whole.clone(),
            None if !parent.is_empty() => parent,
            None => id,
        }
    }

    /// Whether somebody has to be asked if this transaction is there
    pub fn asks_about(&self, id: &str) -> bool {
        let whole = self.whole.get(id).map_or(id, String::as_str);
        let known = self.all.get(whole);
        known.is_some_and(|known| known.questions.iter().any(|q| q == id))
    }

    /// Whether it's there on both sides, shown or hidden
    pub fn both_have(&self, id: &str) -> bool {
        let whole = self.whole.get(id).map_or(id, String::as_str);
        let Some(known) = self.all.get(whole) else {
            return false;
        };
        let part = known.parts.iter().position(|part| part == id);
        let row = part.map_or(known.family.whole, |part| known.family.parts[part]);
        ![row.local, row.hub].contains(&together::Row::Missing)
    }

    /// The originals of what somebody has to decide
    pub fn undecided(&self) -> impl Iterator<Item = &String> {
        let all = self.all.iter();
        all.filter(|(_, known)| !known.questions.is_empty())
            .map(|(whole, _)| whole)
    }

    /// What isn't as it was decided, after merging. `won`: what somebody was asked about,
    /// by the original, and who wins it. An account that's gone takes everything with it.
    pub fn differs(
        &self,
        merged: &DuckDbRepository,
        won: Option<(&HashSet<String>, Diff3Side)>,
        gone: impl Fn(&String) -> bool,
    ) -> Result<Vec<String>> {
        let rows = merged
            .execute_query("SELECT transaction_id, deleted_at IS NULL FROM sys_transactions")?;
        let shown: HashMap<&str, bool> = (rows.rows.iter())
            .filter_map(|row| Some((row[0].as_str()?, row[1].as_bool()?)))
            .collect();
        let mut differs = Vec::new();
        for (whole, known) in &self.all {
            if known.accounts.iter().any(&gone) {
                continue;
            }
            let decided = match won.filter(|(won, _)| won.contains(whole)) {
                Some((_, Diff3Side::A)) => Some(together::take(&known.family, Side::Local)),
                Some((_, Diff3Side::B)) => Some(together::take(&known.family, Side::Hub)),
                None => together::merge(&known.family),
            };
            let Some(Merged {
                whole: first,
                parts,
            }) = decided
            else {
                differs.push(format!("nobody was asked about {whole}"));
                continue;
            };
            let rows = std::iter::once((whole, first)).chain(known.parts.iter().zip(parts));
            for (id, row) in rows {
                let expected = match row {
                    together::Row::Missing => None,
                    together::Row::Hidden(_) => Some(false),
                    together::Row::Shown => Some(true),
                };
                if shown.get(id.as_str()).copied() != expected {
                    differs.push(format!("{id} of {whole} isn't {row:?}"));
                }
            }
        }
        Ok(differs)
    }
}

impl Known {
    fn new() -> Self {
        let missing = together::Row::Missing;
        Self {
            family: Family {
                whole: Versions {
                    base: missing,
                    local: missing,
                    hub: missing,
                    local_edited: false,
                    hub_edited: false,
                },
                parts: Vec::new(),
            },
            parts: Vec::new(),
            accounts: HashSet::new(),
            questions: Vec::new(),
        }
    }

    fn judge(&mut self, whole: &str) {
        self.questions.clear();
        if together::merge(&self.family).is_some() {
            return;
        }
        let split = together::split_since(&self.family.parts);
        let first = together::merge_row(self.family.whole, split);
        if first.is_none() {
            self.questions.push(whole.to_string());
        }
        let parts = self.parts.iter().zip(&self.family.parts);
        let asked = parts.filter(|(_, part)| together::merge_row(**part, false).is_none());
        self.questions.extend(asked.map(|(id, _)| id.clone()));
        // Every row for itself would be fine, but it would be there whole and in parts.
        if self.questions.is_empty() {
            self.questions.push(whole.to_string());
            self.questions.extend(self.parts.iter().cloned());
        }
    }
}
