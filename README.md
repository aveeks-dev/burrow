# Burrow

A relational database written from scratch in Rust. The engine stores rows in B+trees on 4 KB pages and recovers transactions from a write-ahead log. It has no external dependencies.

[Run SQL in your browser](https://aveeks-dev.github.io/burrow/) · [Design, tests and limits](docs/design.md)

- **[Follow a lookup](https://aveeks-dev.github.io/burrow/#pages)**. The highlighted leaf holds book 2024. Select another page to compare its keys, space usage and path from the root.
- **[Cut power during a commit](https://aveeks-dev.github.io/burrow/?cut=2-fresh#plug)**. Compare a partial write with a confirmed commit, or choose **Test 24 patterns** to run 48 recoveries. [Retry a fully written batch](https://aveeks-dev.github.io/burrow/?cut=3-fresh#plug). New IDs duplicate 400 loans. The original IDs prevent a second insert.
- **[Compare query plans](https://aveeks-dev.github.io/burrow/#index-experiment)**. Looking up member 42 touches 40 pages with an index and 436 without it. Expand the range to all 900 members and the index reads 695 pages.

## Run locally

```sh
cargo test --release
cargo run --release -- library.db
```

For the browser demo, use Node 24 and run `node scripts/serve.mjs`. The repository includes a WebAssembly build. Run `node --test scripts/*.test.mjs` to verify the browser experiments.
