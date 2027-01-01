//! The public database handle: runs statements, owns transactions.

use std::collections::{HashMap, HashSet};

use crate::btree;
use crate::catalog::{self, Column, Index, Table, CATALOG_ROOT};
use crate::eval::{apply_affinity, eval};
use crate::pager::{DbError, Pager, Result, Stats};
use crate::query::{self, bind_plain, plan_levels, rowid_key, Pipeline, Scope};
use crate::sql::ast::{ColumnDef, Expr, Stmt, Type};
use crate::sql::parser::parse;
use crate::value::{encode_key, encode_row, Value};
use crate::vfs::{File, MemFile};

#[derive(Debug, Default, Clone)]
pub struct Output {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// Rows inserted, updated or deleted.
    pub affected: u64,
    /// Filled for EXPLAIN, and for SELECT so tools can show the plan.
    pub plan: Vec<String>,
    pub rows_examined: u64,
    pub message: String,
}

/// A failed SQL batch. A parse failure runs nothing. On an execution
/// failure, the one-based failing position is completed.len() + 1.
/// Completed statements may still be inside a transaction or rolled back.
#[derive(Debug)]
pub struct BatchError {
    pub error: DbError,
    pub completed: Vec<Output>,
    pub statement_count: Option<usize>,
}

/// A row and its row id.
type RowWithId = (i64, Vec<Value>);

pub struct Database {
    pub pager: Pager,
    tables: HashMap<String, Table>,
    explicit_txn: bool,
}

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(DbError::Sql(m.into()))
}

impl Database {
    pub fn open_memory() -> Result<Database> {
        Self::open_with(Box::new(MemFile::new()), Box::new(MemFile::new()))
    }

    /// Open (or create) `path` and its log, `path-wal`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(path: &std::path::Path) -> Result<Database> {
        use crate::vfs::DiskFile;
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let wal = std::path::PathBuf::from(wal);
        let created = !path.exists() || !wal.exists();
        let db = Self::open_with(Box::new(DiskFile::open(path)?), Box::new(DiskFile::open(&wal)?))?;
        if created {
            // A new file's directory entry is only durable once the directory
            // itself is synced (Linux and macOS; Windows has no equivalent).
            #[cfg(unix)]
            {
                let dir = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                std::fs::File::open(dir)?.sync_all()?;
            }
        }
        Ok(db)
    }

    pub fn open_with(db: Box<dyn File>, wal: Box<dyn File>) -> Result<Database> {
        let mut pager = Pager::open(db, wal)?;
        if pager.page_count() == 0 {
            pager.begin();
            pager.allocate(); // header
            let cat = btree::create(&mut pager);
            debug_assert_eq!(cat, CATALOG_ROOT);
            pager.commit()?;
        }
        let mut d = Database {
            pager,
            tables: HashMap::new(),
            explicit_txn: false,
        };
        d.reload_catalog()?;
        Ok(d)
    }

    fn reload_catalog(&mut self) -> Result<()> {
        self.tables = catalog::load(&mut self.pager)?
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();
        Ok(())
    }

    pub fn tables(&self) -> Vec<&Table> {
        let mut v: Vec<&Table> = self.tables.values().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }

    pub fn in_transaction(&self) -> bool {
        self.explicit_txn
    }

    pub fn stats(&self) -> Stats {
        self.pager.stats
    }

    /// Run every statement in `sql`. Stops at the first error; statements
    /// before it keep their effects, as with sqlite3_exec.
    pub fn execute(&mut self, sql: &str) -> Result<Vec<Output>> {
        self.execute_batch(sql).map_err(|failure| failure.error)
    }

    /// Like execute, but retain earlier outputs when execution stops.
    pub fn execute_batch(&mut self, sql: &str) -> std::result::Result<Vec<Output>, BatchError> {
        let stmts = parse(sql).map_err(|message| BatchError {
            error: DbError::Sql(message),
            completed: Vec::new(),
            statement_count: None,
        })?;
        let statement_count = Some(stmts.len());
        let mut out = Vec::new();
        for s in stmts {
            match self.run(s) {
                Ok(output) => out.push(output),
                Err(error) => {
                    return Err(BatchError {
                        error,
                        completed: out,
                        statement_count,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Run a single statement and return its output.
    pub fn query(&mut self, sql: &str) -> Result<Output> {
        let mut outs = self.execute(sql)?;
        outs.pop().ok_or_else(|| DbError::Sql("empty statement".into()))
    }

    fn run(&mut self, s: Stmt) -> Result<Output> {
        match s {
            Stmt::Begin => {
                if self.explicit_txn {
                    return err("cannot start a transaction within a transaction");
                }
                self.pager.begin();
                self.explicit_txn = true;
                Ok(Output {
                    message: "BEGIN".into(),
                    ..Default::default()
                })
            }
            Stmt::Commit => {
                if !self.explicit_txn {
                    return err("cannot commit - no transaction is active");
                }
                self.explicit_txn = false;
                if let Err(e) = self.pager.commit() {
                    self.reload_catalog()?;
                    return Err(e);
                }
                Ok(Output {
                    message: "COMMIT".into(),
                    ..Default::default()
                })
            }
            Stmt::Rollback => {
                if !self.explicit_txn {
                    return err("cannot rollback - no transaction is active");
                }
                self.explicit_txn = false;
                self.pager.rollback();
                self.reload_catalog()?;
                Ok(Output {
                    message: "ROLLBACK".into(),
                    ..Default::default()
                })
            }
            Stmt::Select(sel) if !self.explicit_txn => {
                // Reads need no transaction.
                let q = query::select(&mut self.pager, &self.tables, &sel, false)?;
                Ok(Output {
                    columns: q.columns,
                    rows: q.rows,
                    plan: q.plan,
                    rows_examined: q.rows_examined,
                    ..Default::default()
                })
            }
            s => {
                if self.explicit_txn {
                    self.pager.savepoint();
                    let r = self.run_in_txn(s);
                    if r.is_err() {
                        self.pager.restore();
                        self.reload_catalog()?;
                    } else {
                        self.pager.release();
                    }
                    r
                } else {
                    self.pager.begin();
                    match self.run_in_txn(s) {
                        Ok(o) => match self.pager.commit() {
                            Ok(()) => Ok(o),
                            Err(e) => {
                                self.reload_catalog()?;
                                Err(e)
                            }
                        },
                        Err(e) => {
                            self.pager.rollback();
                            self.reload_catalog()?;
                            Err(e)
                        }
                    }
                }
            }
        }
    }

    fn run_in_txn(&mut self, s: Stmt) -> Result<Output> {
        match s {
            Stmt::CreateTable {
                name,
                columns,
                if_not_exists,
            } => self.create_table(name, columns, if_not_exists),
            Stmt::CreateIndex {
                name,
                table,
                column,
                if_not_exists,
            } => self.create_index(name, table, column, if_not_exists),
            Stmt::Insert { table, columns, rows } => self.insert(&table, columns, rows),
            Stmt::Update { table, sets, filter } => self.update(&table, sets, filter, false),
            Stmt::Delete { table, filter } => self.delete(&table, filter, false),
            Stmt::Select(sel) => {
                let q = query::select(&mut self.pager, &self.tables, &sel, false)?;
                Ok(Output {
                    columns: q.columns,
                    rows: q.rows,
                    plan: q.plan,
                    rows_examined: q.rows_examined,
                    ..Default::default()
                })
            }
            Stmt::Explain(inner) => {
                let plan = match *inner {
                    Stmt::Select(sel) => query::select(&mut self.pager, &self.tables, &sel, true)?.plan,
                    Stmt::Update { table, sets, filter } => self.update(&table, sets, filter, true)?.plan,
                    Stmt::Delete { table, filter } => self.delete(&table, filter, true)?.plan,
                    _ => unreachable!("rejected by the parser"),
                };
                Ok(Output {
                    columns: vec!["plan".into()],
                    rows: plan.iter().map(|l| vec![Value::Text(l.clone())]).collect(),
                    plan,
                    ..Default::default()
                })
            }
            Stmt::Begin | Stmt::Commit | Stmt::Rollback => unreachable!(),
        }
    }

    fn get_table(&self, name: &str) -> Result<Table> {
        self.tables
            .get(name)
            .cloned()
            .ok_or_else(|| DbError::Sql(format!("no such table: {name}")))
    }

    fn create_table(&mut self, name: String, cols: Vec<ColumnDef>, if_not_exists: bool) -> Result<Output> {
        if self.tables.contains_key(&name) {
            if if_not_exists {
                return Ok(Output::default());
            }
            return err(format!("table {name} already exists"));
        }
        let mut seen = HashSet::new();
        let mut pk = None;
        for (i, c) in cols.iter().enumerate() {
            if !seen.insert(c.name.to_ascii_lowercase()) {
                return err(format!("duplicate column name: {}", c.name));
            }
            if c.primary_key {
                if pk.is_some() {
                    return err(format!("table \"{name}\" has more than one primary key"));
                }
                if c.ty != Type::Integer {
                    return err("only INTEGER PRIMARY KEY is supported");
                }
                pk = Some(i);
            }
        }
        let root = btree::create(&mut self.pager);
        let t = Table {
            name: name.clone(),
            columns: cols
                .into_iter()
                .map(|c| Column {
                    name: c.name,
                    ty: c.ty,
                    not_null: c.not_null,
                })
                .collect(),
            pk,
            root,
            indexes: Vec::new(),
        };
        catalog::save(&mut self.pager, &t)?;
        self.tables.insert(name, t);
        Ok(Output {
            message: "CREATE TABLE".into(),
            ..Default::default()
        })
    }

    fn create_index(&mut self, name: String, table: String, column: String, if_not_exists: bool) -> Result<Output> {
        if self.tables.values().any(|t| t.indexes.iter().any(|i| i.name == name)) {
            if if_not_exists {
                return Ok(Output::default());
            }
            return err(format!("index {name} already exists"));
        }
        let mut t = self.get_table(&table)?;
        let col = t
            .column(&column)
            .ok_or_else(|| DbError::Sql(format!("no such column: {column}")))?;
        let root = btree::create(&mut self.pager);
        let ix = Index {
            name,
            column: col,
            root,
        };
        // Fill it from the existing rows.
        let mut c = btree::Cursor::seek(&mut self.pager, t.root, None, None, false)?;
        let mut entries = Vec::new();
        while let Some((k, v)) = c.next(&mut self.pager)? {
            let row = query::decode_table_row(&t, &k, &v)?;
            entries.push(index_key(&row[col], query::row_key_to_id(&k)?));
        }
        for e in entries {
            btree::put(&mut self.pager, root, &e, &[])?;
        }
        t.indexes.push(ix);
        catalog::save(&mut self.pager, &t)?;
        self.tables.insert(table, t);
        Ok(Output {
            message: "CREATE INDEX".into(),
            ..Default::default()
        })
    }

    /// Apply column affinity and NOT NULL. The row id column is handled by the caller.
    fn check_row(t: &Table, row: &mut [Value]) -> Result<()> {
        for (i, c) in t.columns.iter().enumerate() {
            let v = std::mem::replace(&mut row[i], Value::Null);
            row[i] = apply_affinity(v, c.ty);
            if c.not_null && row[i].is_null() && t.pk != Some(i) {
                return err(format!("NOT NULL constraint failed: {}.{}", t.name, c.name));
            }
        }
        Ok(())
    }

    fn store_row(&mut self, t: &Table, rowid: i64, row: &[Value]) -> Result<()> {
        let mut stored = row.to_vec();
        if let Some(pk) = t.pk {
            stored[pk] = Value::Null; // the key already holds it
        }
        btree::put(&mut self.pager, t.root, &rowid_key(rowid), &encode_row(&stored))?;
        Ok(())
    }

    fn next_rowid(&mut self, t: &Table) -> Result<i64> {
        match btree::last_key(&mut self.pager, t.root)? {
            None => Ok(1),
            Some(k) => {
                let max = query::row_key_to_id(&k)?;
                max.checked_add(1)
                    .ok_or_else(|| DbError::Sql("database or disk is full".into()))
            }
        }
    }

    fn insert(&mut self, table: &str, columns: Option<Vec<String>>, rows: Vec<Vec<Expr>>) -> Result<Output> {
        let t = self.get_table(table)?;
        let targets: Vec<usize> = match &columns {
            None => (0..t.columns.len()).collect(),
            Some(names) => {
                let mut v = Vec::new();
                for n in names {
                    let i = t
                        .column(n)
                        .ok_or_else(|| DbError::Sql(format!("table {table} has no column named {n}")))?;
                    v.push(i);
                }
                v
            }
        };
        let empty = Scope { cols: Vec::new() };
        let mut count = 0;
        for exprs in rows {
            if exprs.len() != targets.len() {
                return err(format!("{} values for {} columns", exprs.len(), targets.len()));
            }
            let mut row = vec![Value::Null; t.columns.len()];
            for (e, &i) in exprs.iter().zip(&targets) {
                row[i] = eval(&bind_plain(e, &empty)?, &[])?;
            }
            Self::check_row(&t, &mut row)?;
            let rowid = match t.pk.map(|p| &row[p]) {
                Some(Value::Int(i)) => *i,
                Some(Value::Text(_)) => return err("datatype mismatch"),
                Some(Value::Null) | None => self.next_rowid(&t)?,
            };
            if let Some(p) = t.pk {
                row[p] = Value::Int(rowid);
                if btree::get(&mut self.pager, t.root, &rowid_key(rowid))?.is_some() {
                    return err(format!("UNIQUE constraint failed: {}.{}", t.name, t.columns[p].name));
                }
            }
            self.store_row(&t, rowid, &row)?;
            for ix in &t.indexes {
                btree::put(&mut self.pager, ix.root, &index_key(&row[ix.column], rowid), &[])?;
            }
            count += 1;
        }
        Ok(Output {
            affected: count,
            message: format!("INSERT {count}"),
            ..Default::default()
        })
    }

    /// Find the rows a WHERE clause selects in one table.
    fn matching_rows(&mut self, t: &Table, filter: Option<&Expr>) -> Result<(Vec<RowWithId>, Vec<String>)> {
        let tables = [(t.name.clone(), t)];
        let scope = Scope::for_tables(&tables);
        let (levels, residual) = plan_levels(&tables, &scope, filter)?;
        let plan = query::explain_levels(&levels);
        let mut pipe = Pipeline::new(levels, residual);
        let mut rows = Vec::new();
        while let Some(row) = pipe.next(&mut self.pager)? {
            let row = row.to_vec();
            rows.push((pipe.rowids[0], row));
        }
        Ok((rows, plan))
    }

    fn update(
        &mut self,
        table: &str,
        sets: Vec<(String, Expr)>,
        filter: Option<Expr>,
        explain: bool,
    ) -> Result<Output> {
        let t = self.get_table(table)?;
        let tables = [(t.name.clone(), &t)];
        let scope = Scope::for_tables(&tables);
        let mut assigns = Vec::new();
        for (c, e) in &sets {
            let i = t
                .column(c)
                .ok_or_else(|| DbError::Sql(format!("no such column: {c}")))?;
            if e.contains_agg() {
                return err("misuse of aggregate function in UPDATE");
            }
            assigns.push((i, bind_plain(e, &scope)?));
        }
        if explain {
            let (levels, _) = plan_levels(&tables, &scope, filter.as_ref())?;
            let mut plan = vec![format!("UPDATE {}", t.name)];
            plan.extend(query::explain_levels(&levels).into_iter().map(|l| format!("  {l}")));
            return Ok(Output {
                plan,
                ..Default::default()
            });
        }
        let (rows, plan) = self.matching_rows(&t, filter.as_ref())?;
        let n = rows.len() as u64;
        for (rowid, old) in rows {
            let mut new = old.clone();
            for (i, e) in &assigns {
                new[*i] = eval(e, &old)?;
            }
            Self::check_row(&t, &mut new)?;
            let new_id = match t.pk.map(|p| &new[p]) {
                None => rowid,
                Some(Value::Int(i)) => *i,
                Some(_) => return err("datatype mismatch"),
            };
            if new_id != rowid {
                if btree::get(&mut self.pager, t.root, &rowid_key(new_id))?.is_some() {
                    let p = t.pk.unwrap();
                    return err(format!("UNIQUE constraint failed: {}.{}", t.name, t.columns[p].name));
                }
                btree::delete(&mut self.pager, t.root, &rowid_key(rowid))?;
            }
            self.store_row(&t, new_id, &new)?;
            for ix in &t.indexes {
                let c = ix.column;
                if old[c] != new[c] || new_id != rowid {
                    btree::delete(&mut self.pager, ix.root, &index_key(&old[c], rowid))?;
                    btree::put(&mut self.pager, ix.root, &index_key(&new[c], new_id), &[])?;
                }
            }
        }
        Ok(Output {
            affected: n,
            plan,
            message: format!("UPDATE {n}"),
            ..Default::default()
        })
    }

    fn delete(&mut self, table: &str, filter: Option<Expr>, explain: bool) -> Result<Output> {
        let t = self.get_table(table)?;
        if explain {
            let tables = [(t.name.clone(), &t)];
            let scope = Scope::for_tables(&tables);
            let (levels, _) = plan_levels(&tables, &scope, filter.as_ref())?;
            let mut plan = vec![format!("DELETE FROM {}", t.name)];
            plan.extend(query::explain_levels(&levels).into_iter().map(|l| format!("  {l}")));
            return Ok(Output {
                plan,
                ..Default::default()
            });
        }
        let (rows, plan) = self.matching_rows(&t, filter.as_ref())?;
        let n = rows.len() as u64;
        for (rowid, row) in rows {
            btree::delete(&mut self.pager, t.root, &rowid_key(rowid))?;
            for ix in &t.indexes {
                btree::delete(&mut self.pager, ix.root, &index_key(&row[ix.column], rowid))?;
            }
        }
        Ok(Output {
            affected: n,
            plan,
            message: format!("DELETE {n}"),
            ..Default::default()
        })
    }

    /// Check every tree and every index entry. Used by tests.
    pub fn integrity_check(&mut self) -> Result<()> {
        btree::check(&mut self.pager, CATALOG_ROOT)?;
        for t in self.tables.values().cloned().collect::<Vec<_>>() {
            let n = btree::check(&mut self.pager, t.root)?;
            for ix in &t.indexes {
                let m = btree::check(&mut self.pager, ix.root)?;
                if m != n {
                    return Err(DbError::Corrupt(format!(
                        "index {} has {m} entries, table has {n} rows",
                        ix.name
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Index entries are (value, rowid) so duplicates stay distinct and sorted.
pub fn index_key(v: &Value, rowid: i64) -> Vec<u8> {
    let mut k = Vec::new();
    encode_key(v, &mut k);
    encode_key(&Value::Int(rowid), &mut k);
    k
}
