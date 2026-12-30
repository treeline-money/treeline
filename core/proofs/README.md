# What's proven about merging

When two devices sync, `core/src/services/merge/together.rs` decides whether a transaction
is there whole or in parts. `check.sh` translates that file to Lean with
[Aeneas](https://github.com/AeneasVerif/aeneas), and `Proof.lean` proves for any number of
parts, whatever both sides did:

- **It never counts twice** (`never_twice`): unless somebody is asked, a transaction isn't
  there whole and in parts.
- **Whoever wins, wins all of it** (`winner_takes_all`).
- **Nothing gets lost** (`nothing_lost`): what people see on one side, and the other side did
  nothing about, is still there.
- **It doesn't matter who syncs first** (`same_for_both`).

What's not proven is everything around it: the SQL that finds which rows belong together, that
DuckDB does what it's told, and being stopped halfway. In debug builds, every merge looks
whether what came out is what was decided. `scripts/every_order.py` and
`scripts/household.py` do that thousands of times.

If you change `together.rs`, run `./check.sh`. If it fails, either the change breaks a
promise, or the proof has to follow. Most of the time that's `mergeRow` in `Proof.lean`, which
says the same as `merge_row` in the Rust code.
