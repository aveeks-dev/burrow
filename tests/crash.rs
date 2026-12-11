//! Power-loss testing. A workload runs on a simulated disk that loses power
//! after a random number of I/O operations. The disk then drops or tears
//! every write that was not fsynced, the database is reopened, and the
//! recovered contents must equal the state after some transaction that was
//! at least as new as the last one whose COMMIT returned.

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
    let out = db.query("SELECT k, v FROM kv ORDER BY k").unwrap();
    out.rows
        .into_iter()
        .map(|r| match (&r[0], &r[1]) {
            (Value::Int(k), Value::Text(v)) => (*k, v.clone()),
            other => panic!("unexpected row {other:?}"),
        })
        .collect()
}

fn run_one(seed: u64) -> (usize, bool) {
    let mut rng = Rng::new(seed);
    let power = Rc::new(RefCell::new(SimState::default()));
    let dbf = SimFile::new(power.clone());
    let walf = SimFile::new(power.clone());

    let mut db = open(&dbf, &walf);
    db.pager.checkpoint_frames = 4 + rng.below(20); // checkpoint often
    db.pager.cache_capacity = 8 + rng.below(32) as usize;
    db.execute("CREATE TABLE kv (k INTEGER PRIMARY KEY, v TEXT NOT NULL); CREATE INDEX kv_v ON kv(v);")
        .unwrap();

    let mut committed: Vec<Model> = vec![Model::new()];
    let mut acked = 0;
    let mut attempted: Option<Model> = None;
    power.borrow_mut().ops_left = Some(rng.below(300));

    'outer: for _ in 0..200 {
        let mut model = committed.last().unwrap().clone();
        if db.execute("BEGIN").is_err() {
            break;
        }
        for _ in 0..1 + rng.below(12) {
            let k = rng.range(0, 300);
            // Long values so pages split and transactions span many pages.
            let v = format!("{}-{}", "x".repeat(rng.below(200) as usize), rng.below(1000));
            let op = rng.below(4);
            let sql = match op {
                0 | 1 => {
                    if model.contains_key(&k) {
                        format!("UPDATE kv SET v = '{v}' WHERE k = {k}")
                    } else {
                        format!("INSERT INTO kv VALUES ({k}, '{v}')")
                    }
                }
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
                acked = committed.len() - 1;
                attempted = None;
            }
            Err(_) => break,
        }
    }
    let died = power.borrow().dead;

    // Pull the plug.
    drop(db);
    dbf.disk.borrow_mut().crash(&mut rng);
    walf.disk.borrow_mut().crash(&mut rng);
    *power.borrow_mut() = SimState::default();

    let mut db = open(&dbf, &walf);
    db.integrity_check().unwrap_or_else(|e| panic!("seed {seed}: {e}"));
    let got = read_all(&mut db);
    let ok = committed[acked..].iter().chain(attempted.iter()).any(|m| *m == got);
    assert!(
        ok,
        "seed {seed}: recovered {} rows, which match no state at or after the last acknowledged commit ({acked})",
        got.len()
    );
    // The recovered database keeps working.
    db.execute("INSERT INTO kv VALUES (100000, 'after')").unwrap();
    db.integrity_check().unwrap();
    (acked, died)
}

#[test]
fn survives_power_loss_at_any_point() {
    let runs: u64 = std::env::var("CRASH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let mut died = 0;
    let mut commits = 0;
    for seed in 0..runs {
        let (acked, d) = run_one(seed);
        commits += acked;
        died += d as usize;
    }
    // Make sure the test actually exercised crashes mid-workload.
    assert!(
        died as u64 > runs / 2,
        "only {died} of {runs} runs lost power mid-workload"
    );
    eprintln!("{runs} crash runs, {died} lost power mid-workload, {commits} acknowledged commits checked");
}
