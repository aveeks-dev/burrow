use std::collections::BTreeMap;

use burrow::rng::Rng;
use burrow::{Database, Value};

fn read_all(db: &mut Database) -> BTreeMap<i64, String> {
    db.query("SELECT k, v FROM kv ORDER BY k")
        .unwrap()
        .rows
        .into_iter()
        .map(|r| match (&r[0], &r[1]) {
            (Value::Int(k), Value::Text(v)) => (*k, v.clone()),
            o => panic!("{o:?}"),
        })
        .collect()
}

/// Failing statements inside explicit transactions, checked against a model.
#[test]
fn failed_statements_roll_back_only_themselves() {
    for seed in 0..300 {
        let mut r = Rng::new(seed);
        let mut db = Database::open_memory().unwrap();
        db.pager.checkpoint_frames = 4 + r.below(20);
        db.pager.cache_capacity = 8 + r.below(32) as usize;
        db.execute("CREATE TABLE kv (k INTEGER PRIMARY KEY, v TEXT NOT NULL); CREATE INDEX kv_v ON kv(v);")
            .unwrap();
        let mut model: BTreeMap<i64, String> = BTreeMap::new();
        for _ in 0..30 {
            db.execute("BEGIN").unwrap();
            let mut m = model.clone();
            for _ in 0..1 + r.below(10) {
                // multi-row insert; sometimes the last row collides -> whole stmt fails
                let n = 1 + r.below(12) as i64;
                let base = r.range(0, 400);
                let mut rows = Vec::new();
                let mut fresh = Vec::new();
                let mut fail = false;
                for j in 0..n {
                    let k = base + j * 7;
                    let v = format!("{}-{}", "y".repeat(r.below(250) as usize), r.below(1000));
                    if m.contains_key(&k) || fresh.iter().any(|(kk, _)| *kk == k) {
                        fail = true;
                    }
                    rows.push(format!("({k}, '{v}')"));
                    fresh.push((k, v));
                }
                let sql = format!("INSERT INTO kv VALUES {}", rows.join(", "));
                let res = db.execute(&sql);
                assert_eq!(res.is_err(), fail, "seed {seed}: {sql}");
                if !fail {
                    for (k, v) in fresh {
                        m.insert(k, v);
                    }
                }
                if r.below(3) == 0 {
                    let k = r.range(0, 400);
                    db.execute(&format!("DELETE FROM kv WHERE k BETWEEN {k} AND {}", k + 20))
                        .unwrap();
                    m.retain(|kk, _| !(k..=k + 20).contains(kk));
                }
            }
            if r.below(5) == 0 {
                db.execute("ROLLBACK").unwrap();
            } else {
                db.execute("COMMIT").unwrap();
                model = m;
            }
            db.integrity_check().unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            assert_eq!(read_all(&mut db), model, "seed {seed}");
        }
    }
}
