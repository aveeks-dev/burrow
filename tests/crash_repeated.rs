use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use burrow::rng::Rng;
use burrow::vfs::{SimFile, SimState};
use burrow::{Database, Value};

type Model = BTreeMap<i64, String>;

fn open(db: &SimFile, wal: &SimFile) -> Database {
    Database::open_with(Box::new(db.clone()), Box::new(wal.clone())).expect("reopen after crash")
}

fn read_all(db: &mut Database) -> Model {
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

/// Several crash/recover cycles per run, including power loss during the
/// reopen/recovery itself.
fn run_one(seed: u64) {
    let mut rng = Rng::new(seed);
    let power = Rc::new(RefCell::new(SimState::default()));
    let dbf = SimFile::new(power.clone());
    let walf = SimFile::new(power.clone());
    let mut db = open(&dbf, &walf);
    db.execute("CREATE TABLE kv (k INTEGER PRIMARY KEY, v TEXT NOT NULL); CREATE INDEX kv_v ON kv(v);")
        .unwrap();
    let mut start = Model::new();
    for cycle in 0..6 {
        db.pager.checkpoint_frames = 2 + rng.below(12);
        db.pager.cache_capacity = 4 + rng.below(32) as usize;
        let mut committed = vec![start.clone()];
        let mut attempted: Option<Model> = None;
        power.borrow_mut().ops_left = Some(rng.below(200));
        'outer: for _ in 0..100 {
            let mut model = committed.last().unwrap().clone();
            if db.execute("BEGIN").is_err() {
                break;
            }
            for _ in 0..1 + rng.below(12) {
                let k = rng.range(0, 300);
                let v = format!("{}-{}", "x".repeat(rng.below(200) as usize), rng.below(1000));
                let op = rng.below(4);
                let sql = match op {
                    0 | 1 if model.contains_key(&k) => format!("UPDATE kv SET v = '{v}' WHERE k = {k}"),
                    0 | 1 => format!("INSERT INTO kv VALUES ({k}, '{v}')"),
                    2 => format!("DELETE FROM kv WHERE k = {k}"),
                    _ => format!("DELETE FROM kv WHERE k BETWEEN {k} AND {}", k + 5),
                };
                if db.execute(&sql).is_err() {
                    break 'outer;
                }
                match op {
                    0 | 1 => {
                        model.insert(k, v);
                    }
                    2 => {
                        model.remove(&k);
                    }
                    _ => model.retain(|key, _| !(k..=k + 5).contains(key)),
                }
            }
            if rng.below(8) == 0 {
                if db.execute("ROLLBACK").is_err() {
                    break;
                }
                continue;
            }
            attempted = Some(model.clone());
            match db.execute("COMMIT") {
                Ok(_) => {
                    committed.push(model);
                    attempted = None;
                }
                Err(_) => break,
            }
        }
        drop(db);
        dbf.disk.borrow_mut().crash(&mut rng);
        walf.disk.borrow_mut().crash(&mut rng);
        *power.borrow_mut() = SimState::default();
        // Sometimes lose power again during recovery.
        loop {
            power.borrow_mut().ops_left = Some(rng.below(4));
            let r = Database::open_with(Box::new(dbf.clone()), Box::new(walf.clone()));
            let dead = power.borrow().dead;
            if let (Ok(_), false) = (&r, dead) {
                break;
            }
            drop(r);
            dbf.disk.borrow_mut().crash(&mut rng);
            walf.disk.borrow_mut().crash(&mut rng);
            *power.borrow_mut() = SimState::default();
        }
        *power.borrow_mut() = SimState::default();
        db = open(&dbf, &walf);
        db.integrity_check()
            .unwrap_or_else(|e| panic!("seed {seed} cycle {cycle}: {e}"));
        let got = read_all(&mut db);
        let last = committed.last().unwrap();
        assert!(
            *last == got || attempted.as_ref() == Some(&got),
            "seed {seed} cycle {cycle}: lost data"
        );
        start = got;
    }
}

#[test]
fn survives_repeated_power_loss() {
    let runs: u64 = std::env::var("CRASH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    for seed in 0..runs {
        run_one(seed);
    }
}
