# Burrow internals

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

## Reading an EXPLAIN plan

A range scan shows which comparisons set the cursor bounds. For example, `id BETWEEN 2 AND 3` supplies both endpoints and appears once. In `id > 0 AND id BETWEEN 2 AND 3`, the first lower bound wins. The plan shows `RANGE (id > 0 AND id <= 3) FILTER id >= 2`. The filter excludes row 1 even though the cursor can visit it.

The planner tracks each comparison’s source predicate through access selection. This keeps quoted strings containing `AND` intact and lets the [SQL tests](../tests/sql.rs) check when the other half of a range must wait for a joined table. The executor still evaluates the full predicate.

## Browser experiments

A [dedicated worker](../web/console.js) builds the library and runs one SQL batch at a time. Each reply pairs the result with its tree snapshot. The elapsed query time covers execution in the WebAssembly wrapper, excluding schema inspection, message delivery and rendering. Browsers that block worker startup can run the console on the main thread. An engine crash discards the in-memory database and reloads the samples without resubmitting the query.

Run **Loans by one member**, choose **Begin transaction**, then **Index that column**. Repeat the lookup to see 396 fewer pages. Choose **Roll back** and run the lookup once more. The plan returns to a scan. The console compares leaf cell counts before and after each batch to show row-count changes without issuing extra queries.

The [console](../web/results.js) keeps the most recent run’s outputs in memory. Try **Undo with ROLLBACK** on a fresh library. Statement 3 sees 18,274 loans inside the transaction and statement 5 sees 25,000 after rollback. Switching statements or browsing the first 500 rows never executes the SQL again.

Choose **Browse the catalog** and filter the preview by a title or year. Matching cells are highlighted. Filtering looks for literal text inside each cell, ignoring case, and only considers rows already in the preview. Use a SQL `WHERE` clause to search the entire table. **One row at a time** stacks fields for narrow screens. Each statement keeps its own position, filter and layout until the next execution.

Counters cover the whole run, including work later rolled back. Each statement has its own output and plan. If execution fails, the engine returns an error and the transaction state. Earlier statements may already have changed the database.

The [index experiment](../web/index-experiment.js) runs the same aggregate on two copies of the 25,000 loans. The worker skips unrelated tables and indexes. A regression test compares all nine chart samples with the full library, including plans, rows examined and distinct page counts. After checking the results agree, the worker sends the requested comparison first, then computes the remaining chart samples. These counts describe the sample library. The 200,000-row benchmark below uses a separate data set.

Open **Trace the reads** for [members 1–50](https://aveeks-dev.github.io/burrow/?members=1-50#index-experiment). The full scan follows linked leaves, reading 434 data pages and two branch pages. Looking up the same rows through the index skips 18 data pages but needs 17 index pages and two additional table branches. That makes the indexed query one page more expensive even though it examines only 1,417 rows.

The map matches the engine’s distinct page numbers to a snapshot of each tree. It orders leaves by loan ID, independent of physical page allocation. Choose **Next skipped**, then select 900 members. The same leaf stays selected so you can see that both plans now visit it. These counts describe logical page visits, not physical disk I/O or elapsed time.

[Power-cut trials](../web/recovery.js) run in two fresh instances of the Rust engine. They share a simulated disk pattern and start with the same 400 indexed loans. One loses power during commit and the other immediately after acknowledgement. Every trial checks the recovered rows against the original or extended data set and runs the engine’s tree integrity checks. Acknowledged writes must survive. The SQL console is separate, so open transactions there stay open.

Choose **Test 24 patterns** to run 48 recoveries in a worker. The worker finishes a pair before starting the next. Stopping keeps verified results available without affecting the SQL session. Each tile reopens its two snapshots, and a shared link computes just that pair on the recipient’s device. If the browser blocks workers, single pairs still run locally.

With this workload, the unacknowledged commit disappeared in seven cases, tore in eight and survived in nine. All 24 acknowledged commits survived. These are outcomes for a particular set of seeds, with no claim about the likelihood of real hardware failures. [The test](../scripts/recovery.test.mjs) checks both phases and the retry counts across all seeds.

When the client gets no acknowledgement, the demo runs two more transactions on the recovered database. Each retries the 400 loans, reads every row, rolls back and verifies the starting snapshot. Fresh IDs produce 1,200 loans if the original write survived. Reusing IDs hits a primary key conflict in that case. The demo only treats this as a successful earlier write after matching all stored values. This assumes stable loan IDs and an immutable batch. A key collision alone cannot establish what the first request wrote.

The slider follows any one of the 400 inputs through restart and both retries. It pairs the original and replacement keys by their position in the submitted batch, then looks up those keys in each snapshot read from Burrow. Two loans with the same member and day could be separate requests, so those fields never determine identity.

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

rustup target add wasm32-unknown-unknown
sh scripts/build-web.sh
node --test scripts/*.test.mjs
node fuzz/differential.mjs 300 150     # compare with SQLite (needs Node 22+)

node scripts/serve.mjs   # demo at localhost:4173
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
