# Burrow

A small relational database I wrote from scratch in Rust. It stores tables in B+trees on 4 KB pages,
uses a write-ahead log so a power cut can't lose committed data, and runs a subset of SQL through a
query planner. No dependencies.

Demo: https://aveeks-dev.github.io/burrow/

The demo runs the real engine compiled to WebAssembly. You can run queries and see which pages each
one reads, add an index and watch the page count drop, and cut the power in the middle of a commit.

The index comparison runs the same aggregate against two copies of the library. A lookup for member 42
touches 40 pages with the index and 436 without it. Expanding to members 1–900 reverses the result:
695 pages with the index and 436 without it. The browser checks that the results from both plans match.
Run `node --test scripts/index-experiment.test.mjs` to check the experiment against the WebAssembly engine.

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
  errors. It covers three-table joins, `GROUP BY` with `HAVING`, `IN` lists with column items, and
  updates that change keys. The last long run did 1,031,069 statements (513,182 queries) with no
  differences. CI runs 1,000 new workloads on every push.
- **Power loss.** `tests/crash.rs` runs workloads on a simulated disk that loses power after a random
  number of writes. Writes that weren't fsynced are then dropped, kept, or torn (including sectors
  landing out of order). After reopening, the data has to match the state after some transaction at
  least as new as the last one whose `COMMIT` returned. To check the test itself, I removed the fsync
  and then the checksum check; it caught each one within a second. `tests/crash_repeated.rs` also
  cuts the power again during recovery, several times in a row.
- **I/O errors.** A failed fsync or a full disk is different from a power cut, because the program
  keeps running. `tests/io_errors.rs` injects these and checks that a `COMMIT` that returned an
  error never shows up after a restart, and that one that returned OK always does. After an error
  the database refuses further writes until it is reopened, so recovery can rebuild its state from
  the files.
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

## Bugs found by review

I had two separate reviews done of the storage layer and the SQL layer once the tests above passed.
They found real bugs, all now fixed with a test each:

- A failed fsync while the log was being reset could lose committed data, and a failed checkpoint
  made `COMMIT` report an error for a transaction that was in fact durable.
- `LEFT JOIN` was parsed as a table alias named `left`, so it silently ran as an inner join.
- `IN` lists ignored SQLite's type conversion rules in some cases, and `<` bound as loosely as `=`.
- A few thousand nested parentheses overflowed the stack. Expressions now have a depth limit.

## Limits

- One connection, one writer.
- No `REAL` or `BLOB`, no outer joins, no subqueries, single-column indexes only. Text like
  `'1.5'` or `'1e3'` stays text where SQLite would turn it into a number.
- `PRIMARY KEY` has to be `INTEGER` (it becomes the row id).
- Rows over about 1,000 bytes are rejected because there are no overflow pages.
- Deletes free space inside a page, but pages are never merged or returned to the file.
