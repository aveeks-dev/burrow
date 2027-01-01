//! WebAssembly interface for the browser demo and the SQLite comparison
//! tests. Strings go in and out through linear memory; results are JSON.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;

use crate::btree;
use crate::rng::Rng;
use crate::value::{decode_key, Value};
use crate::vfs::{SimFile, SimState};
use crate::{Database, Output};

struct Demo {
    db: Database,
    dbf: SimFile,
    walf: SimFile,
    power: Rc<RefCell<SimState>>,
}

thread_local! {
    static DEMO: RefCell<Option<Demo>> = const { RefCell::new(None) };
    static LIMITS: Cell<Limits> = const {
        Cell::new(Limits {
            row_budget: Some(300_000),
            max_rows_sent: 500,
        })
    };
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Guards for the browser page. A query that examines more than `row_budget`
/// rows stops with an error, so a join missing its ON condition can't freeze
/// the tab, and only `max_rows_sent` result rows are sent back (`total` has the
/// real count). The SQLite comparison turns both off with `set_limits(0, 0)`.
#[derive(Clone, Copy)]
struct Limits {
    row_budget: Option<u64>,
    max_rows_sent: usize,
}

/// Change the page guards; 0 means no limit.
#[no_mangle]
pub extern "C" fn set_limits(row_budget: u32, max_rows_sent: u32) {
    LIMITS.set(Limits {
        row_budget: (row_budget > 0).then_some(row_budget as u64),
        max_rows_sent: if max_rows_sent == 0 {
            usize::MAX
        } else {
            max_rows_sent as usize
        },
    });
}

fn fresh() -> Demo {
    let power = Rc::new(RefCell::new(SimState::default()));
    let dbf = SimFile::new(power.clone());
    let walf = SimFile::new(power.clone());
    let db = Database::open_with(Box::new(dbf.clone()), Box::new(walf.clone())).expect("open");
    Demo { db, dbf, walf, power }
}

fn with_demo<R>(f: impl FnOnce(&mut Demo) -> R) -> R {
    DEMO.with(|d| {
        let mut d = d.borrow_mut();
        f(d.get_or_insert_with(fresh))
    })
}

fn set_out(s: String) -> *const u8 {
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        *o = s.into_bytes();
        o.as_ptr()
    })
}

fn input(ptr: *mut u8, len: usize) -> String {
    // SAFETY: the caller allocated `len` bytes at `ptr` with `alloc` and wrote UTF-8.
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len.max(1)) };
    String::from_utf8_lossy(&bytes).into_owned()
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

#[no_mangle]
pub extern "C" fn out_len() -> usize {
    OUT.with(|o| o.borrow().len())
}

#[no_mangle]
pub extern "C" fn reset() {
    DEMO.with(|d| *d.borrow_mut() = Some(fresh()));
}

pub fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_value(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        // Integers beyond 2^53 would lose precision as JSON numbers.
        Value::Int(i) if i.unsigned_abs() <= (1u64 << 53) => {
            let _ = write!(out, "{i}");
        }
        Value::Int(i) => {
            let _ = write!(out, "{{\"int\":\"{i}\"}}");
        }
        Value::Text(s) => json_str(out, s),
    }
}

fn json_list<T>(out: &mut String, items: &[T], mut f: impl FnMut(&mut String, &T)) {
    out.push('[');
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        f(out, x);
    }
    out.push(']');
}

fn json_output(out: &mut String, o: &Output) {
    out.push_str("{\"columns\":");
    json_list(out, &o.columns, |out, c| json_str(out, c));
    out.push_str(",\"rows\":");
    json_list(
        out,
        &o.rows[..o.rows.len().min(LIMITS.get().max_rows_sent)],
        |out, r| json_list(out, r, json_value),
    );
    let _ = write!(
        out,
        ",\"total\":{},\"affected\":{},\"examined\":{},\"message\":",
        o.rows.len(),
        o.affected,
        o.rows_examined
    );
    json_str(out, &o.message);
    out.push_str(",\"plan\":");
    json_list(out, &o.plan, |out, l| json_str(out, l));
    out.push('}');
}

/// Run SQL. Returns a pointer to JSON; read `out_len()` bytes.
#[no_mangle]
pub extern "C" fn exec(ptr: *mut u8, len: usize) -> *const u8 {
    let sql = input(ptr, len);
    let s = with_demo(|d| {
        let before = d.db.stats();
        d.db.pager.row_budget = LIMITS.get().row_budget;
        d.db.pager.trace = Some(Vec::new());
        let r = d.db.execute_batch(&sql);
        // The page only needs the set of pages touched.
        let mut pages = d.db.pager.trace.take().unwrap_or_default();
        pages.sort_unstable();
        pages.dedup();
        let after = d.db.stats();
        let mut out = String::new();
        match &r {
            Ok(outs) => {
                out.push_str("{\"ok\":true,\"results\":");
                json_list(&mut out, outs, json_output);
            }
            Err(e) => {
                out.push_str("{\"ok\":false,\"error\":");
                json_str(&mut out, &e.error.to_string());
                if let Some(total) = e.statement_count {
                    let _ = write!(out, ",\"statementCount\":{total}");
                }
                out.push_str(",\"results\":");
                json_list(&mut out, &e.completed, json_output);
            }
        }
        out.push_str(",\"pages\":");
        json_list(&mut out, &pages, |out, p| {
            let _ = write!(out, "{p}");
        });
        let _ = write!(
            out,
            ",\"io\":{{\"frames\":{},\"syncs\":{},\"checkpoints\":{}}},\"inTxn\":{}}}",
            after.frames_written - before.frames_written,
            after.syncs - before.syncs,
            after.checkpoints - before.checkpoints,
            d.db.in_transaction()
        );
        out
    });
    set_out(s)
}

fn key_text(k: &[u8]) -> String {
    match decode_key(k) {
        Ok(vals) => vals
            .iter()
            .map(|v| match v {
                Value::Text(s) if s.chars().count() > 14 => format!("'{}…'", s.chars().take(13).collect::<String>()),
                Value::Text(s) => format!("'{s}'"),
                v => v.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Err(_) => "?".into(),
    }
}

/// Describe the tables, their indexes and the shape of each B+tree.
#[no_mangle]
pub extern "C" fn schema() -> *const u8 {
    let s = with_demo(|d| {
        let tables: Vec<_> = d.db.tables().into_iter().cloned().collect();
        let mut out = String::from("{\"pageCount\":");
        let _ = write!(
            out,
            "{},\"walFrames\":{},\"tables\":",
            d.db.pager.page_count(),
            d.db.pager.wal_frames()
        );
        let mut trees: Vec<(String, String, u32)> = Vec::new();
        json_list(&mut out, &tables, |out, t| {
            out.push_str("{\"name\":");
            json_str(out, &t.name);
            let _ = write!(out, ",\"root\":{},\"columns\":", t.root);
            json_list(out, &t.columns, |out, c| {
                out.push_str("{\"name\":");
                json_str(out, &c.name);
                let ty = if matches!(c.ty, crate::sql::ast::Type::Integer) {
                    "INTEGER"
                } else {
                    "TEXT"
                };
                let _ = write!(
                    out,
                    ",\"type\":\"{ty}\",\"pk\":{},\"notNull\":{}}}",
                    t.pk.is_some_and(|p| t.columns[p].name == c.name),
                    c.not_null
                );
            });
            out.push_str(",\"indexes\":");
            json_list(out, &t.indexes, |out, ix| {
                out.push_str("{\"name\":");
                json_str(out, &ix.name);
                out.push_str(",\"column\":");
                json_str(out, &t.columns[ix.column].name);
                let _ = write!(out, ",\"root\":{}}}", ix.root);
            });
            out.push('}');
            trees.push((t.name.clone(), "table".into(), t.root));
            for ix in &t.indexes {
                trees.push((ix.name.clone(), "index".into(), ix.root));
            }
        });
        out.push_str(",\"trees\":[");
        for (i, (name, kind, root)) in trees.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            json_str(&mut out, name);
            let _ = write!(out, ",\"kind\":\"{kind}\",\"root\":{root},\"pages\":");
            let pages = btree::describe(&mut d.db.pager, *root).unwrap_or_default();
            json_list(&mut out, &pages, |out, p| {
                let _ = write!(
                    out,
                    "{{\"pgno\":{},\"depth\":{},\"leaf\":{},\"cells\":{},\"used\":{},\"first\":",
                    p.pgno, p.depth, p.leaf, p.cells, p.bytes_used
                );
                json_str(out, &p.first_key.as_deref().map(key_text).unwrap_or_default());
                out.push_str(",\"last\":");
                json_str(out, &p.last_key.as_deref().map(key_text).unwrap_or_default());
                out.push_str(",\"children\":");
                json_list(out, &p.children, |out, c| {
                    let _ = write!(out, "{c}");
                });
                out.push('}');
            });
            out.push('}');
        }
        out.push_str("]}");
        out
    });
    set_out(s)
}

/// Pull the plug. `phase` 0: power dies while COMMIT is waiting for fsync,
/// so the log write may be lost or torn. `phase` 1: power dies right after
/// COMMIT returns. `sql` is run inside the transaction first.
#[no_mangle]
pub extern "C" fn plug(ptr: *mut u8, len: usize, phase: u32, seed: u32) -> *const u8 {
    let sql = input(ptr, len);
    let s = with_demo(|d| {
        let mut out = String::from("{");
        if d.db.in_transaction() {
            out.push_str("\"ok\":false,\"error\":\"A transaction is still open in the console. Run COMMIT or ROLLBACK there first.\"}");
            return out;
        }
        let r = d.db.execute("BEGIN").and_then(|_| d.db.execute(&sql));
        if let Err(e) = r {
            let _ = d.db.execute("ROLLBACK");
            out.push_str("\"ok\":false,\"error\":");
            json_str(&mut out, &e.to_string());
            out.push('}');
            return out;
        }
        // Never checkpoint during the demo commit, so the log is what matters.
        let saved = d.db.pager.checkpoint_frames;
        d.db.pager.checkpoint_frames = u64::MAX;
        if phase == 0 {
            // One more I/O (the log write) succeeds, then the fsync fails.
            d.power.borrow_mut().ops_left = Some(1);
        }
        let commit_frames = d.db.pager.dirty_count();
        let commit = d.db.execute("COMMIT");
        let acked = commit.is_ok();
        let frames_written = d.walf.disk.borrow().unsynced();
        let mut rng = Rng::new(seed as u64);
        d.walf.disk.borrow_mut().crash(&mut rng);
        d.dbf.disk.borrow_mut().crash(&mut rng);
        *d.power.borrow_mut() = SimState::default();
        // Reopen from whatever survived on "disk".
        match Database::open_with(Box::new(d.dbf.clone()), Box::new(d.walf.clone())) {
            Ok(mut db) => {
                db.pager.checkpoint_frames = saved;
                let rep = db.pager.recovery.clone();
                let check = db.integrity_check();
                let _ = write!(
                    out,
                    "\"ok\":true,\"acked\":{acked},\"unsyncedWrites\":{frames_written},\"commitFrames\":{},\
                     \"recovered\":{{\"commits\":{},\"frames\":{},\"discarded\":{},\"tornBytes\":{}}},\"intact\":{}",
                    commit_frames,
                    rep.commits_replayed,
                    rep.frames_replayed,
                    rep.frames_discarded,
                    rep.torn_bytes,
                    check.is_ok()
                );
                d.db = db;
            }
            Err(e) => {
                out.push_str("\"ok\":false,\"error\":");
                json_str(&mut out, &e.to_string());
                // Keep the demo usable.
                *d = fresh();
            }
        }
        out.push('}');
        out
    });
    set_out(s)
}
