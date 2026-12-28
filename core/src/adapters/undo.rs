//! Undoing a save that was cut off halfway.
//!
//! DuckDB never writes over anything the last save needs, so that it's still there if
//! the next one is cut off. That's what it says, but there's one exception (1.4.5, and
//! also 1.5). It keeps what it knows about tables in blocks of 256 KB with 64 pieces
//! each. If some of those are free, it writes the whole block again with new things in
//! them, in the same place. If the power goes off halfway through, or on Linux if the
//! program is killed, the block is half old and half new. Then DuckDB can't read any of
//! it, and with that nothing in the whole database.
//!
//! So after each save, a copy of just those blocks is kept in `treeline.duckdb.undo`.
//! Whoever takes the database's lock puts them back if the save after that didn't get
//! to its end. How big the copy is depends on how much there is to know about the
//! tables, not on how much was saved. It's made while the database is closed: on
//! Windows, nobody else can read the file as long as DuckDB has it open.
//!
//! What makes it safe to put them back:
//! - The last thing a save does is write one of the headers. As long as those are the
//!   ones from the copy, no other save was completed.
//! - A database with a password gets headers that no other has: they're encrypted with
//!   something random. Without a password, two databases can have the same ones. But
//!   there, the pieces that are in use can be compared, and only if those are the same
//!   anything is put back. So that never changes anything but free pieces.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use duckdb::Connection;
use sha2::{Digest, Sha256};

use super::duckdb::has_encrypted_flag;

/// The main header, and two that take turns: each save writes the older one.
const HEADERS: usize = 3 * 4096;
const BLOCK: usize = 256 * 1024;
/// A block starts with its checksum. Then come the pieces.
const CHECKSUM: usize = 8;
const PIECE: usize = 4088;
const PIECES: usize = 64;

const START: &[u8; 8] = b"TLUNDO1\n";
/// Followed by the hash of everything after it
const HASH: usize = 32;
const BEFORE_HEADERS: usize = START.len() + HASH;

/// A block that DuckDB may write over in the next save
pub(super) struct Block {
    id: u64,
    /// A bit for each piece that isn't in use
    free: u64,
}

impl Block {
    fn position(&self) -> u64 {
        HEADERS as u64 + self.id * BLOCK as u64
    }

    /// Whether the pieces that are in use are the same in both. Only without a password.
    fn same_in_use(&self, one: &[u8], other: &[u8]) -> bool {
        (0..PIECES).filter(|i| self.free >> i & 1 == 0).all(|i| {
            let piece = CHECKSUM + i * PIECE..CHECKSUM + (i + 1) * PIECE;
            one[piece.clone()] == other[piece]
        })
    }
}

fn path(db_path: &Path) -> PathBuf {
    with(db_path, ".undo")
}

pub(super) fn exists(db_path: &Path) -> bool {
    path(db_path).exists()
}

/// What it's called until it's complete
fn new_path(db_path: &Path) -> PathBuf {
    with(db_path, ".undo.new")
}

fn with(db_path: &Path, end: &str) -> PathBuf {
    let mut path = db_path.as_os_str().to_owned();
    path.push(end);
    path.into()
}

/// The blocks that have something in use and something free. DuckDB doesn't write over
/// others: without anything free it has no reason to, and without anything in use it
/// doesn't matter.
pub(super) fn blocks(conn: &Connection) -> Result<Vec<Block>> {
    let mut stmt = conn.prepare(
        "SELECT block_id, array_to_string(free_list, ',') FROM pragma_metadata_info()
         WHERE free_blocks > 0",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?;
    rows.map(|row| {
        let (id, free) = row?;
        let free = free.split(',').map(str::parse::<u32>);
        let free = free.map(|i| 1u64.checked_shl(i?).context("No such piece"));
        let free = free.sum::<Result<u64>>()?;
        Ok(Block { id, free })
    })
    .collect()
}

/// Whether the copy is from the last save
pub(super) fn is_current(db_path: &Path) -> bool {
    let copy = File::open(path(db_path)).and_then(|mut file| {
        file.seek(SeekFrom::Start(BEFORE_HEADERS as u64))?;
        read(&mut file, HEADERS)
    });
    let now = File::open(db_path).and_then(|mut file| read(&mut file, HEADERS));
    matches!((copy, now), (Ok(copy), Ok(now)) if copy == now)
}

/// Keep a copy of these blocks. The caller holds the lock, and the database is closed.
pub(super) fn keep(db_path: &Path, blocks: &[Block]) -> Result<()> {
    let mut db = File::open(db_path)?;
    let size = db.metadata()?.len();
    let mut copy = vec![0; BEFORE_HEADERS];
    copy.extend(read(&mut db, HEADERS)?);
    for block in blocks {
        // Something made with another block size, so not by Treeline
        let end = block.position() + BLOCK as u64;
        anyhow::ensure!(end <= size, "There's no block {}", block.id);
        copy.extend(block.id.to_le_bytes());
        copy.extend(block.free.to_le_bytes());
        db.seek(SeekFrom::Start(block.position()))?;
        copy.extend(read(&mut db, BLOCK)?);
    }
    let hash = Sha256::digest(&copy[BEFORE_HEADERS..]);
    copy[..START.len()].copy_from_slice(START);
    copy[START.len()..BEFORE_HEADERS].copy_from_slice(&hash);

    let (new, path) = (new_path(db_path), path(db_path));
    let mut file = File::create(&new)?;
    file.write_all(&copy)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, &path)?;
    // Also that it's this file which has the name now
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// Before the database is replaced by another one. The caller holds the lock.
pub(super) fn forget(db_path: &Path) -> std::io::Result<()> {
    for path in [new_path(db_path), path(db_path)] {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// If the last save was cut off halfway, put back what it wrote over. What it was going
/// to save is still in the `.wal` file. The caller holds the lock.
pub(super) fn undo_half_save(db_path: &Path) -> Result<()> {
    let blocks = half_written(db_path);
    if blocks.is_empty() {
        return Ok(());
    }
    let put_back = || -> std::io::Result<()> {
        let mut db = OpenOptions::new().write(true).open(db_path)?;
        for (position, block) in &blocks {
            db.seek(SeekFrom::Start(*position))?;
            db.write_all(block)?;
        }
        db.sync_all()
    };
    put_back().context("Failed to undo a save that was cut off halfway")
}

/// Whether there's anything for [`undo_half_save`] to do
pub(super) fn is_half_saved(db_path: &Path) -> bool {
    !half_written(db_path).is_empty()
}

/// What to put back, and where
type Different = Vec<(u64, Vec<u8>)>;

/// If there's no copy, or something about it isn't right,
/// that's nothing. Then it's up to DuckDB whether it can open the database.
fn half_written(db_path: &Path) -> Different {
    compare(db_path).ok().flatten().unwrap_or_default()
}

/// None if the copy isn't for this database, the way it is now
fn compare(db_path: &Path) -> std::io::Result<Option<Different>> {
    let (mut copy, mut db) = (File::open(path(db_path))?, File::open(db_path)?);
    let start = read(&mut copy, BEFORE_HEADERS)?;
    let headers = read(&mut copy, HEADERS)?;
    if &start[..START.len()] != START || headers != read(&mut db, HEADERS)? {
        return Ok(None);
    }

    let has_password = has_encrypted_flag(&headers);
    let mut different = vec![];
    let mut blocks = vec![];
    copy.read_to_end(&mut blocks)?;
    for saved in blocks.chunks(16 + BLOCK) {
        if saved.len() != 16 + BLOCK {
            return Ok(None);
        }
        let number = |at: usize| u64::from_le_bytes(saved[at..at + 8].try_into().unwrap());
        let block = Block {
            id: number(0),
            free: number(8),
        };
        let saved = &saved[16..];
        db.seek(SeekFrom::Start(block.position()))?;
        let now = read(&mut db, BLOCK)?;
        if now != saved {
            if !has_password && !block.same_in_use(&now, saved) {
                return Ok(None); // It's from another database.
            }
            different.push((block.position(), saved.to_vec()));
        }
    }
    // Only now, because usually there's nothing to put back.
    let hash = || Sha256::new().chain_update(&headers).chain_update(&blocks);
    if !different.is_empty() && hash().finalize()[..] != start[START.len()..] {
        return Ok(None);
    }
    Ok(Some(different))
}

fn read(file: &mut File, length: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}
