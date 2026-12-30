//! Whether a transaction is there whole or in parts, after two devices did something
//! with it. If both were there, it would count twice.
//!
//! What's promised here is proven, for any number of parts: see `core/proofs`. That's why
//! this is a file of its own, with only what the translation to Lean understands.
#![allow(clippy::match_like_matches_macro)]

/// Whether a row is there
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Missing,
    /// Deleted, split, or a part of a split that was undone. With the time.
    Hidden(u64),
    Shown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Local,
    Hub,
}

/// The same row in the last common version, on this device and on the hub
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Versions {
    pub base: Row,
    pub local: Row,
    pub hub: Row,
    /// Whether somebody changed something else about it there
    pub local_edited: bool,
    pub hub_edited: bool,
}

/// A transaction, and every part it was ever split into
pub struct Family {
    pub whole: Versions,
    pub parts: Vec<Versions>,
}

/// What it is after both sides came together
pub struct Merged {
    pub whole: Row,
    pub parts: Vec<Row>,
}

/// Bring both sides together. None if somebody has to decide who wins.
pub fn merge(family: &Family) -> Option<Merged> {
    let whole = merge_row(family.whole, split_since(&family.parts));
    let parts = merge_parts(&family.parts);
    match (whole, parts) {
        (Some(whole), Some(parts)) => {
            if shown(whole) && any_shown(&parts) {
                None // It would count twice.
            } else {
                Some(Merged { whole, parts })
            }
        }
        _ => None,
    }
}

/// Whoever wins, wins all of it.
pub fn take(family: &Family, side: Side) -> Merged {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < family.parts.len() {
        parts.push(on(side, family.parts[i]));
        i += 1;
    }
    Merged {
        whole: on(side, family.whole),
        parts,
    }
}

/// What becomes of one row by itself. None if somebody has to be asked. `split`: whether
/// one side has split it since.
pub fn merge_row(row: Versions, split: bool) -> Option<Row> {
    let local_changed = !same(row.base, row.local);
    let hub_changed = !same(row.base, row.hub);
    if same(row.local, row.hub) {
        Some(row.local)
    } else if !hub_changed {
        // It's gone here, but somebody did more with it there.
        if row.hub_edited && !shown(row.local) {
            None
        } else {
            Some(row.local)
        }
    } else if !local_changed {
        if row.local_edited && !shown(row.hub) {
            None
        } else {
            Some(row.hub)
        }
    } else {
        match (row.local, row.hub) {
            // Deleted on both, only not at the same moment
            (Row::Hidden(a), Row::Hidden(b)) if !split => {
                Some(Row::Hidden(if a > b { a } else { b }))
            }
            // It was deleted before, and on one side it isn't even there anymore.
            (Row::Missing, Row::Hidden(_)) if !split && hidden(row.base) && !row.hub_edited => {
                Some(Row::Missing)
            }
            (Row::Hidden(_), Row::Missing) if !split && hidden(row.base) && !row.local_edited => {
                Some(Row::Missing)
            }
            _ => None,
        }
    }
}

/// Each part by itself. None if somebody has to be asked about one of them.
fn merge_parts(parts: &[Versions]) -> Option<Vec<Row>> {
    let mut merged = Vec::new();
    let mut asks = false;
    let mut i = 0;
    while i < parts.len() {
        match merge_row(parts[i], false) {
            Some(row) => merged.push(row),
            None => asks = true,
        }
        i += 1;
    }
    if asks {
        None
    } else {
        Some(merged)
    }
}

/// Whether one side has parts that weren't there before
pub fn split_since(parts: &[Versions]) -> bool {
    let mut found = false;
    let mut i = 0;
    while i < parts.len() {
        let part = parts[i];
        if same(part.base, Row::Missing)
            && !(same(part.local, Row::Missing) && same(part.hub, Row::Missing))
        {
            found = true;
        }
        i += 1;
    }
    found
}

pub fn shown(row: Row) -> bool {
    match row {
        Row::Shown => true,
        _ => false,
    }
}

fn hidden(row: Row) -> bool {
    match row {
        Row::Hidden(_) => true,
        _ => false,
    }
}

fn any_shown(rows: &[Row]) -> bool {
    let mut found = false;
    let mut i = 0;
    while i < rows.len() {
        if shown(rows[i]) {
            found = true;
        }
        i += 1;
    }
    found
}

fn on(side: Side, row: Versions) -> Row {
    match side {
        Side::Local => row.local,
        Side::Hub => row.hub,
    }
}

fn same(a: Row, b: Row) -> bool {
    match (a, b) {
        (Row::Missing, Row::Missing) => true,
        (Row::Hidden(a), Row::Hidden(b)) => a == b,
        (Row::Shown, Row::Shown) => true,
        _ => false,
    }
}
