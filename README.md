# Burrow

A small relational database I wrote from scratch in Rust. It stores tables in B+trees on 4 KB pages,
uses a write-ahead log so a power cut can't lose committed data, and runs a subset of SQL through a
query planner. No dependencies.

Demo: https://burrow-db.vercel.app

The demo runs the real engine compiled to WebAssembly. You can run queries and see which pages each
one reads, add an index and watch the page count drop, and cut the power in the middle of a commit.

## What it supports

- `CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`
- `SELECT` with `WHERE`, inner joins, `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT`/`OFFSET`, `DISTINCT`,
  `count/sum/min/max`, and a few scalar functions
- `BEGIN`/`COMMIT`/`ROLLBACK`, with a failed statement inside a transaction undoing only itself
- `EXPLAIN`
- `INTEGER` and `TEXT`, following SQLite's rules for NULLs, integer division and type conversion

## How it works

- **Pager** (`src/pager.rs`): page cache plus write-ahead log. Changed pages stay in memory until
  commit, so rollback is free. Commit appends them to the log with a running CRC-32 and fsyncs.
  Recovery replays frames up to the last commit whose checksums check out and ignores the rest.
  A checkpoint copies the log into the main file every 1,000 frames.
- **B+tree** (`src/btree.rs`): slotted pages, splits, linked leaves for range scans. Keys are
  compared as raw bytes; `src/value.rs` encodes values so byte order matches SQL order, which lets the
  same tree code serve tables and indexes.
- **SQL** (`src/sql/`): hand-written lexer and recursive-descent parser.
- **Planner and executor** (`src/query.rs`): picks a row id lookup, index seek, range scan or full
  scan for each table, turns joins into index nested-loop joins, pushes filters down to the first
  table where they can run, skips the sort when rows already come out in order, and stops scanning
  early for `LIMIT`.

## Testing

- **Against SQLite.** `fuzz/differential.mjs` generates random schemas, data, writes and queries,
  runs every statement on Burrow and on SQLite, and stops at the first difference in results or
  errors. The last long run did 506,562 statements (253,283 queries) with no differences. CI runs
  1,000 new workloads on every push.
- **Power loss.** `tests/crash.rs` runs workloads on a simulated disk that loses power after a random
  number of writes. Writes that weren't fsynced are then dropped, kept, or torn (including sectors
  landing out of order). After reopening, the data has to match the state after some transaction at
  least as new as the last one whose `COMMIT` returned. To check the test itself, I removed the fsync
  and then the checksum check; it caught each one within a second.
- **B+tree.** Random inserts, deletes and range scans compared against Rust's `BTreeMap`, with a
  full invariant check (key order, ranges, equal leaf depth, leaf chain).

## Numbers

From `cargo run --release --example bench` on my laptop (in-memory files, except the last line):

| | |
|---|---|
| insert, one transaction | 87,000 rows/s |
| build an index | 150,000 rows/s |
| primary key lookup | 221,000 queries/s |
| full scan with filter and GROUP BY | 3.6 million rows/s |
| durable commits to disk (fsync each) | 4,000 commits/s |

For `WHERE user_id = 42` on 200,000 rows, the index reads 109 pages and the full scan reads 2,997.

Inserts started at 42,800 rows/s. Two changes doubled that: savepoints used to copy the transaction's
whole list of changed pages before every statement, which I replaced with an undo log of just the
pages the statement touches, and new keys that fit in a leaf are now written in place instead of
decoding and rewriting the page.

## Running it

```
cargo test --release                   # unit, SQL and power-loss tests
cargo run --release -- library.db      # SQL shell; leave out the file for an in-memory db
cargo run --release --example bench

cargo build --release --lib --target wasm32-unknown-unknown
node fuzz/differential.mjs 300 150     # compare with SQLite (needs Node 22+)

sh scripts/build-web.sh && node scripts/serve.mjs   # demo at localhost:4173
```

## Limits

- One connection, one writer.
- No `REAL` or `BLOB`, no outer joins, no subqueries, single-column indexes only.
- `PRIMARY KEY` has to be `INTEGER` (it becomes the row id).
- Rows over about 1,000 bytes are rejected because there are no overflow pages.
- Deletes free space inside a page, but pages are never merged or returned to the file.
