# Burrow

A relational database written from scratch in Rust. The engine stores rows in B+trees on 4 KB pages and recovers transactions from a write-ahead log. It has no external dependencies.

[Run SQL in your browser](https://aveeks-dev.github.io/burrow/) · [Design, tests and limits](docs/design.md)

- **[Why didn’t ROLLBACK run?](https://aveeks-dev.github.io/burrow/?demo=batch)** A duplicate checkout stops statement 5 of 6. Review the first four outputs and choose **Check pending rows** to see whether the other insert survived. Click **Roll back** to discard the pending transaction. Browsing earlier statements never runs the SQL again.
- **[Follow a lookup](https://aveeks-dev.github.io/burrow/#pages)**. The highlighted leaf holds book 2024. Select another page to compare its keys, space usage and path from the root.
- **[Cut power during a commit](https://aveeks-dev.github.io/burrow/?cut=2-fresh#plug)**. Compare a partial write with a confirmed commit, or choose **Test 24 patterns** to run 48 recoveries. [Retry a fully written batch](https://aveeks-dev.github.io/burrow/?cut=3-fresh#plug). New IDs duplicate 400 loans. The original IDs prevent a second insert.
- **[Compare query plans](https://aveeks-dev.github.io/burrow/?members=1-50#index-experiment)**. Why does the index read one extra page for members 1–50? Open **Trace the reads** to see the 18 data pages it skips and the 19 pages it adds.

## Run locally

```sh
cargo test --release
cargo run --release -- library.db
```

For the browser demo, use Node 24 and run `node scripts/serve.mjs`. The repository includes a WebAssembly build. Run `node --test scripts/*.test.mjs` to verify the browser experiments.
