//! I/O errors where the process keeps running (a failed fsync, a full disk),
//! as opposed to power loss. The rules: a COMMIT that returned Ok survives a
//! reopen, a COMMIT that returned Err never shows up later, and after an error
//! the handle refuses to keep going on a view that may not match the files.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use burrow::vfs::{File, MemFile};
use burrow::{Database, Value};

#[derive(Default)]
struct Plan {
    /// Fail the next sync / write once.
    fail_sync: bool,
    fail_write: bool,
}

#[derive(Clone)]
struct Faulty {
    inner: MemFile,
    plan: Rc<RefCell<Plan>>,
}

impl File for Faulty {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(off, buf)
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        if std::mem::take(&mut self.plan.borrow_mut().fail_write) {
            return Err(io::Error::other("EIO"));
        }
        self.inner.write_at(off, data)
    }
    fn sync(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.plan.borrow_mut().fail_sync) {
            return Err(io::Error::other("EIO"));
        }
        Ok(())
    }
    fn len(&mut self) -> io::Result<u64> {
        self.inner.len()
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }
}

struct Setup {
    db: Database,
    dbm: MemFile,
    walm: MemFile,
    dplan: Rc<RefCell<Plan>>,
    wplan: Rc<RefCell<Plan>>,
}

fn setup() -> Setup {
    let (dbm, walm) = (MemFile::new(), MemFile::new());
    let dplan = Rc::new(RefCell::new(Plan::default()));
    let wplan = Rc::new(RefCell::new(Plan::default()));
    let mut db = Database::open_with(
        Box::new(Faulty {
            inner: dbm.clone(),
            plan: dplan.clone(),
        }),
        Box::new(Faulty {
            inner: walm.clone(),
            plan: wplan.clone(),
        }),
    )
    .unwrap();
    db.pager.checkpoint_frames = 1_000_000;
    db.execute("CREATE TABLE t (k INTEGER PRIMARY KEY, v TEXT)").unwrap();
    Setup {
        db,
        dbm,
        walm,
        dplan,
        wplan,
    }
}

fn reopen(s: Setup) -> Database {
    drop(s.db);
    let mut db = Database::open_with(Box::new(s.dbm), Box::new(s.walm)).unwrap();
    db.integrity_check().unwrap();
    db
}

fn count(db: &mut Database) -> i64 {
    match db.query("SELECT count(*) FROM t").unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
}

#[test]
fn failed_log_reset_during_checkpoint_loses_nothing() {
    let mut s = setup();
    for i in 0..50 {
        s.db.execute(&format!("INSERT INTO t VALUES ({i}, '{}')", "x".repeat(300)))
            .unwrap();
    }
    // The main file sync succeeds; the log sync inside the reset fails.
    s.wplan.borrow_mut().fail_sync = true;
    assert!(s.db.pager.checkpoint().is_err());
    // The handle is poisoned: later writes and checkpoints fail instead of
    // building on a log that may no longer match memory.
    assert!(s.db.execute("INSERT INTO t VALUES (100, 'y')").is_err());
    assert!(s.db.pager.checkpoint().is_err());
    let mut db = reopen(s);
    assert_eq!(count(&mut db), 50);
    db.execute("INSERT INTO t VALUES (100, 'after reopen')").unwrap();
}

#[test]
fn checkpoint_failure_does_not_turn_a_durable_commit_into_an_error() {
    let mut s = setup();
    s.db.pager.checkpoint_frames = 3;
    let mut acked = 0;
    for i in 0..5 {
        // Writes to the main file fail, as on a full disk.
        s.dplan.borrow_mut().fail_write = true;
        if s.db.execute(&format!("INSERT INTO t VALUES ({i}, 'z')")).is_ok() {
            acked += 1;
        }
    }
    assert!(acked >= 1);
    let mut db = reopen(s);
    assert_eq!(count(&mut db), acked, "exactly the acknowledged commits must survive");
}

#[test]
fn a_commit_that_failed_never_comes_back() {
    let mut s = setup();
    s.db.execute("INSERT INTO t VALUES (1, 'kept')").unwrap();
    s.wplan.borrow_mut().fail_sync = true;
    assert!(s.db.execute("INSERT INTO t VALUES (2, 'reported as failed')").is_err());
    // The log was cut back, so the handle is still usable.
    assert_eq!(count(&mut s.db), 1);
    let mut db = reopen(s);
    let ids: Vec<Value> = db
        .query("SELECT k FROM t ORDER BY k")
        .unwrap()
        .rows
        .into_iter()
        .map(|r| r[0].clone())
        .collect();
    assert_eq!(ids, vec![Value::Int(1)]);
    db.execute("INSERT INTO t VALUES (3, 'kept')").unwrap();
}

#[test]
fn a_failed_log_write_never_comes_back() {
    let mut s = setup();
    s.wplan.borrow_mut().fail_write = true;
    assert!(s.db.execute("INSERT INTO t VALUES (1, 'x')").is_err());
    let mut db = reopen(s);
    assert_eq!(count(&mut db), 0);
}
