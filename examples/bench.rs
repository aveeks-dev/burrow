//! cargo run --release --example bench
//!
//! Measures the engine itself on in-memory files (so fsync speed doesn't
//! dominate), then commit throughput on a real file with fsync.

use std::time::Instant;

use burrow::rng::Rng;
use burrow::Database;

fn time<T>(label: &str, n: u64, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let r = f();
    let s = t.elapsed().as_secs_f64();
    println!("{label:<44} {:>9.0} /s   ({n} in {:.2}s)", n as f64 / s, s);
    r
}

fn main() {
    const N: u64 = 200_000;
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE events (id INTEGER PRIMARY KEY, user_id INTEGER, kind TEXT, amount INTEGER)")
        .unwrap();
    let mut rng = Rng::new(1);
    let kinds = ["view", "click", "signup", "purchase", "refund"];

    time("insert rows (one transaction)", N, || {
        db.execute("BEGIN").unwrap();
        for i in 0..N {
            let sql = format!(
                "INSERT INTO events VALUES ({i}, {}, '{}', {})",
                rng.below(5_000),
                kinds[rng.below(5) as usize],
                rng.below(10_000)
            );
            db.execute(&sql).unwrap();
        }
        db.execute("COMMIT").unwrap();
    });
    time("build index on user_id", N, || {
        db.execute("CREATE INDEX events_user ON events(user_id)").unwrap()
    });

    let lookups = 100_000;
    time("point lookup by primary key", lookups, || {
        for _ in 0..lookups {
            let id = rng.below(N);
            let out = db.query(&format!("SELECT amount FROM events WHERE id = {id}")).unwrap();
            assert_eq!(out.rows.len(), 1);
        }
    });
    time("index lookup (user_id = ?)", lookups / 10, || {
        for _ in 0..lookups / 10 {
            db.query(&format!(
                "SELECT count(*) FROM events WHERE user_id = {}",
                rng.below(5_000)
            ))
            .unwrap();
        }
    });
    time("full scan + filter + aggregate (rows)", N * 10, || {
        for _ in 0..10 {
            db.query("SELECT kind, count(*), sum(amount) FROM events WHERE amount > 5000 GROUP BY kind")
                .unwrap();
        }
    });

    // Pages read: index vs no index for the same selective query.
    let before = db.stats().cache_hits + db.stats().disk_reads;
    db.query("SELECT * FROM events WHERE user_id = 42").unwrap();
    let with_index = db.stats().cache_hits + db.stats().disk_reads - before;
    let before = db.stats().cache_hits + db.stats().disk_reads;
    db.query("SELECT * FROM events WHERE user_id + 0 = 42").unwrap();
    let without = db.stats().cache_hits + db.stats().disk_reads - before;
    println!("pages touched for user_id = 42: {with_index} with the index, {without} with a full scan");
    println!("database size: {} pages of 4 KB", db.pager.page_count());

    // Durable commits on a real file: each one is a log append + fsync.
    let path = std::env::temp_dir().join("burrow-bench.db");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(std::env::temp_dir().join("burrow-bench.db-wal"));
    let mut disk = Database::open(&path).unwrap();
    disk.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").unwrap();
    let commits = 2_000;
    time("durable commits on disk (fsync each)", commits, || {
        for i in 0..commits {
            disk.execute(&format!("INSERT INTO t VALUES ({i}, 'row {i}')")).unwrap();
        }
    });
    drop(disk);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(std::env::temp_dir().join("burrow-bench.db-wal"));
}
