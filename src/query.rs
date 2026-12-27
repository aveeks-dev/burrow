//! Planning and running SELECT (and the scan half of UPDATE / DELETE).
//!
//! A query runs as a left-deep chain of nested loops, one level per table in
//! FROM. For every level the planner picks an access path:
//!
//! * `SEARCH t USING ROWID (id = ?)`   one B+tree lookup
//! * `SEARCH t USING INDEX ix (c = ?)` seek in a secondary index
//! * `SCAN t USING ROWID RANGE`        part of the table, in key order
//! * `SCAN t USING INDEX ix RANGE`     part of an index
//! * `SCAN t`                          every row
//!
//! The key for a search may come from an outer table, which turns a join
//! into an index nested-loop join. Every WHERE term is also checked as a
//! filter at the first level where all its columns are known, so access paths
//! only need to return a superset of the matching rows.

use std::collections::HashMap;

use crate::btree::{self, Cursor};
use crate::catalog::{Index, Table};
use crate::eval::{apply_affinity, eval, truth, AggState, BExpr, Func};
use crate::pager::{DbError, Pager, Result};
use crate::sql::ast::{show, AggFunc, BinOp, Expr, Select, SelectItem, Type};
use crate::value::{decode_key, decode_row, encode_key, Value};

fn sql_err<T>(m: impl Into<String>) -> Result<T> {
    Err(DbError::Sql(m.into()))
}

// ---------------------------------------------------------------------------
// Scope and binding
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ScopeCol {
    pub table: String,
    pub name: String,
    pub ty: Type,
}

pub struct Scope {
    pub cols: Vec<ScopeCol>,
}

impl Scope {
    pub fn for_tables(tables: &[(String, &Table)]) -> Scope {
        let mut cols = Vec::new();
        for (alias, t) in tables {
            for c in &t.columns {
                cols.push(ScopeCol {
                    table: alias.clone(),
                    name: c.name.clone(),
                    ty: c.ty,
                });
            }
        }
        Scope { cols }
    }

    fn resolve(&self, table: Option<&str>, name: &str) -> Result<usize> {
        let mut hits = self.cols.iter().enumerate().filter(|(_, c)| {
            c.name.eq_ignore_ascii_case(name) && table.is_none_or(|t| c.table.eq_ignore_ascii_case(t))
        });
        let full = match table {
            Some(t) => format!("{t}.{name}"),
            None => name.to_string(),
        };
        match (hits.next(), hits.next()) {
            (Some((i, _)), None) => Ok(i),
            (Some(_), Some(_)) => sql_err(format!("ambiguous column name: {full}")),
            _ => sql_err(format!("no such column: {full}")),
        }
    }
}

fn affinity_of(e: &Expr, scope: &Scope) -> Option<Type> {
    match e {
        Expr::Column { table, name } => scope.resolve(table.as_deref(), name).ok().map(|i| scope.cols[i].ty),
        _ => None,
    }
}

/// Apply the left side's affinity to every item of an IN list. Unlike `=`,
/// SQLite uses only the left side here: `'1' IN (int_col)` is false.
fn in_items(
    expr: &Expr,
    list: &[Expr],
    scope: &Scope,
    mut bind_item: impl FnMut(&Expr) -> Result<BExpr>,
) -> Result<Vec<BExpr>> {
    let aff = affinity_of(expr, scope);
    list.iter()
        .map(|x| {
            let bx = bind_item(x)?;
            Ok(match aff {
                Some(t) => BExpr::Affinity(Box::new(bx), t),
                None => bx,
            })
        })
        .collect()
}

/// Wrap the operands of a comparison in the affinity SQLite would apply.
fn compare_affinity(l: &Expr, r: &Expr, scope: &Scope, lb: BExpr, rb: BExpr) -> (BExpr, BExpr) {
    let (la, ra) = (affinity_of(l, scope), affinity_of(r, scope));
    let wrap = |b: BExpr, t: Type| BExpr::Affinity(Box::new(b), t);
    match (la, ra) {
        (Some(Type::Integer), Some(Type::Text) | None) => (lb, wrap(rb, Type::Integer)),
        (Some(Type::Text) | None, Some(Type::Integer)) => (wrap(lb, Type::Integer), rb),
        (Some(Type::Text), None) => (lb, wrap(rb, Type::Text)),
        (None, Some(Type::Text)) => (wrap(lb, Type::Text), rb),
        _ => (lb, rb),
    }
}

/// Turn an AST expression into a bound one. `agg` handles aggregate calls; it
/// is `None` where aggregates are not allowed.
/// Callback that binds an aggregate call; `None` where aggregates are not allowed.
pub type AggBinder<'a> = Option<&'a mut dyn FnMut(&Expr) -> Result<BExpr>>;

pub fn bind(e: &Expr, scope: &Scope, agg: &mut AggBinder) -> Result<BExpr> {
    let mut b = |x: &Expr| bind(x, scope, agg);
    Ok(match e {
        Expr::Lit(v) => BExpr::Lit(v.clone()),
        Expr::Column { table, name } => BExpr::Col(scope.resolve(table.as_deref(), name)?),
        Expr::Neg(x) => BExpr::Neg(Box::new(b(x)?)),
        Expr::Not(x) => BExpr::Not(Box::new(b(x)?)),
        Expr::Binary(op, l, r) => {
            let (lb, rb) = (b(l)?, b(r)?);
            if matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            ) {
                let (lb, rb) = compare_affinity(l, r, scope, lb, rb);
                BExpr::Bin(*op, Box::new(lb), Box::new(rb))
            } else {
                BExpr::Bin(*op, Box::new(lb), Box::new(rb))
            }
        }
        Expr::IsNull { expr, negated } => BExpr::IsNull(Box::new(b(expr)?), *negated),
        Expr::InList { expr, list, negated } => {
            let target = b(expr)?;
            let items = in_items(expr, list, scope, &mut b)?;
            BExpr::InList(Box::new(target), items, *negated)
        }
        Expr::Between { expr, lo, hi, negated } => {
            let ge = Expr::bin(BinOp::Ge, (**expr).clone(), (**lo).clone());
            let le = Expr::bin(BinOp::Le, (**expr).clone(), (**hi).clone());
            let both = Expr::bin(BinOp::And, ge, le);
            let inner = bind(&both, scope, agg)?;
            if *negated {
                BExpr::Not(Box::new(inner))
            } else {
                inner
            }
        }
        Expr::Like { expr, pattern, negated } => BExpr::Like(Box::new(b(expr)?), Box::new(b(pattern)?), *negated),
        Expr::Func { name, args } => {
            let f = match name.as_str() {
                "length" => Func::Length,
                "upper" => Func::Upper,
                "lower" => Func::Lower,
                "abs" => Func::Abs,
                "typeof" => Func::Typeof,
                "coalesce" | "ifnull" => Func::Coalesce,
                "nullif" => Func::NullIf,
                "min" => Func::Min,
                "max" => Func::Max,
                _ => return sql_err(format!("no such function: {name}")),
            };
            let mut bargs = Vec::new();
            for a in args {
                bargs.push(b(a)?);
            }
            BExpr::Func(f, bargs)
        }
        Expr::Agg { .. } => match agg {
            Some(f) => f(e)?,
            None => return sql_err(format!("misuse of aggregate: {}", show(e))),
        },
    })
}

pub fn bind_plain(e: &Expr, scope: &Scope) -> Result<BExpr> {
    bind(e, scope, &mut None)
}

fn conjuncts(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Binary(BinOp::And, l, r) => {
            conjuncts(l, out);
            conjuncts(r, out);
        }
        e => out.push(e.clone()),
    }
}

// ---------------------------------------------------------------------------
// Access paths
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Bound {
    pub expr: BExpr,
    pub inclusive: bool,
}

#[derive(Clone, Debug)]
pub enum Access {
    Full,
    RowidEq(BExpr),
    RowidRange {
        lo: Option<Bound>,
        hi: Option<Bound>,
    },
    IndexEq {
        index: Index,
        key: BExpr,
    },
    IndexRange {
        index: Index,
        lo: Option<Bound>,
        hi: Option<Bound>,
    },
}

#[derive(Clone, Debug)]
pub struct Level {
    pub table: Table,
    pub alias: String,
    /// Position of this table's first column in the joined row.
    pub offset: usize,
    pub access: Access,
    /// Human-readable access condition for EXPLAIN.
    pub access_text: String,
    pub filters: Vec<BExpr>,
    pub filter_text: Vec<String>,
}

/// One usable term of the form `column op value`.
struct Term {
    col: usize, // index in the joined row
    op: BinOp,
    value: BExpr,
    source: usize, // position in the original list of conjuncts
}

fn flip(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        o => o,
    }
}

/// Find `col op expr` terms where `expr` only uses columns before `limit`.
fn usable_terms(exprs: &[Expr], scope: &Scope, limit: usize) -> Vec<Term> {
    let mut out = Vec::new();
    for (source, e) in exprs.iter().enumerate() {
        let mut push = |col_e: &Expr, op: BinOp, val_e: &Expr| {
            let Expr::Column { table, name } = col_e else { return };
            let Ok(col) = scope.resolve(table.as_deref(), name) else {
                return;
            };
            let Ok(value) = bind_plain(val_e, scope) else { return };
            if value.max_column().is_some_and(|m| m >= limit) {
                return;
            }
            // Comparison affinity: the column's type applies to the value.
            let value = match affinity_of(val_e, scope) {
                Some(t) if t == scope.cols[col].ty => value,
                Some(_) if scope.cols[col].ty == Type::Text => return, // numeric affinity wins on the other side
                _ => BExpr::Affinity(Box::new(value), scope.cols[col].ty),
            };
            out.push(Term { col, op, value, source });
        };
        match e {
            Expr::Binary(op @ (BinOp::Eq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), l, r) => {
                push(l, *op, r);
                push(r, flip(*op), l);
            }
            Expr::Between {
                expr,
                lo,
                hi,
                negated: false,
            } => {
                push(expr, BinOp::Ge, lo);
                push(expr, BinOp::Le, hi);
            }
            _ => {}
        }
    }
    out
}

fn choose_access(table: &Table, offset: usize, terms: &[Term]) -> (Access, Vec<(usize, BinOp)>) {
    let mine = |c: usize| terms.iter().filter(move |t| t.col == offset + c);
    let ranges = |c: usize| {
        let (mut lo, mut hi, mut used) = (None, None, Vec::new());
        for t in mine(c) {
            let b = Some(Bound {
                expr: t.value.clone(),
                inclusive: matches!(t.op, BinOp::Ge | BinOp::Le),
            });
            match t.op {
                BinOp::Gt | BinOp::Ge if lo.is_none() => lo = b,
                BinOp::Lt | BinOp::Le if hi.is_none() => hi = b,
                _ => continue,
            }
            used.push((t.source, t.op));
        }
        (lo, hi, used)
    };
    if let Some(pk) = table.pk {
        if let Some(t) = mine(pk).find(|t| t.op == BinOp::Eq) {
            return (Access::RowidEq(t.value.clone()), vec![(t.source, t.op)]);
        }
    }
    for ix in &table.indexes {
        if let Some(t) = mine(ix.column).find(|t| t.op == BinOp::Eq) {
            return (
                Access::IndexEq {
                    index: ix.clone(),
                    key: t.value.clone(),
                },
                vec![(t.source, t.op)],
            );
        }
    }
    if let Some(pk) = table.pk {
        let (lo, hi, used) = ranges(pk);
        if lo.is_some() || hi.is_some() {
            return (Access::RowidRange { lo, hi }, used);
        }
    }
    for ix in &table.indexes {
        let (lo, hi, used) = ranges(ix.column);
        if lo.is_some() || hi.is_some() {
            return (
                Access::IndexRange {
                    index: ix.clone(),
                    lo,
                    hi,
                },
                used,
            );
        }
    }
    (Access::Full, Vec::new())
}

/// Move labels from FILTER to the access path by predicate identity. SQL
/// text cannot be split on AND (consider BETWEEN or a quoted string).
fn describe_access(exprs: &[Expr], used: &[(usize, BinOp)], labels: &mut [Option<String>]) -> String {
    // The same BETWEEN supplied both bounds. Keep the original SQL once.
    if let [(a, _), (b, _)] = used {
        if a == b {
            return labels[*a].take().unwrap();
        }
    }
    let mut parts = Vec::new();
    for &(i, op) in used {
        if let Expr::Between { expr, lo, hi, .. } = &exprs[i] {
            // Only one bound was usable. The other may run at a later join level.
            let lower = show(&Expr::bin(BinOp::Ge, (**expr).clone(), (**lo).clone()));
            let upper = show(&Expr::bin(BinOp::Le, (**expr).clone(), (**hi).clone()));
            let (key, rest) = if op == BinOp::Ge {
                (lower, upper)
            } else {
                (upper, lower)
            };
            parts.push(key);
            labels[i] = Some(rest);
        } else {
            parts.push(labels[i].take().unwrap());
        }
    }
    parts.join(" AND ")
}

/// Build the nested-loop levels for FROM + WHERE.
pub fn plan_levels(
    tables: &[(String, &Table)],
    scope: &Scope,
    filter: Option<&Expr>,
) -> Result<(Vec<Level>, Vec<BExpr>)> {
    let mut exprs = Vec::new();
    if let Some(f) = filter {
        if f.contains_agg() {
            return sql_err("misuse of aggregate function in WHERE");
        }
        conjuncts(f, &mut exprs);
    }
    let bound: Vec<BExpr> = exprs.iter().map(|e| bind_plain(e, scope)).collect::<Result<_>>()?;
    let mut placed = vec![false; exprs.len()];
    let mut labels: Vec<_> = exprs.iter().map(|e| Some(show(e))).collect();
    let mut levels = Vec::new();
    let mut offset = 0;
    for (alias, table) in tables {
        let end = offset + table.columns.len();
        let terms = usable_terms(&exprs, scope, offset);
        // Terms on this table whose value is known before this level runs.
        let terms: Vec<Term> = terms.into_iter().filter(|t| t.col >= offset && t.col < end).collect();
        let (access, used) = choose_access(table, offset, &terms);
        let access_text = describe_access(&exprs, &used, &mut labels);
        let mut filters = Vec::new();
        let mut filter_text = Vec::new();
        for (i, b) in bound.iter().enumerate() {
            if !placed[i] && b.max_column().is_none_or(|m| m < end) {
                placed[i] = true;
                // Always evaluate the original predicate, even if its label moved.
                filters.push(b.clone());
                if let Some(text) = labels[i].take() {
                    filter_text.push(text);
                }
            }
        }
        levels.push(Level {
            table: (*table).clone(),
            alias: alias.clone(),
            offset,
            access,
            access_text,
            filters,
            filter_text,
        });
        offset = end;
    }
    // Only possible with no tables at all (SELECT 1 WHERE ...).
    let residual = bound
        .into_iter()
        .zip(placed)
        .filter(|(_, p)| !p)
        .map(|(b, _)| b)
        .collect();
    Ok((levels, residual))
}

// ---------------------------------------------------------------------------
// Running the nested loops
// ---------------------------------------------------------------------------

enum LevelCursor {
    Table(Cursor),
    Index(Cursor),
    One(Option<Vec<u8>>),
    Empty,
}

pub struct Pipeline {
    pub levels: Vec<Level>,
    residual: Vec<BExpr>,
    /// Row id of the current row at each level.
    pub rowids: Vec<i64>,
    cursors: Vec<Option<LevelCursor>>,
    row: Vec<Value>,
    started: bool,
    pub rows_examined: u64,
}

pub fn rowid_key(id: i64) -> Vec<u8> {
    let mut k = Vec::with_capacity(9);
    encode_key(&Value::Int(id), &mut k);
    k
}

pub fn row_key_to_id(k: &[u8]) -> Result<i64> {
    match decode_key(k).map_err(DbError::Corrupt)?.as_slice() {
        [Value::Int(i)] => Ok(*i),
        _ => Err(DbError::Corrupt("bad row key".into())),
    }
}

/// Decode a stored row, filling in the rowid for an INTEGER PRIMARY KEY.
pub fn decode_table_row(t: &Table, key: &[u8], val: &[u8]) -> Result<Vec<Value>> {
    let mut row = decode_row(val).map_err(DbError::Corrupt)?;
    row.resize(t.columns.len(), Value::Null);
    if let Some(pk) = t.pk {
        row[pk] = Value::Int(row_key_to_id(key)?);
    }
    Ok(row)
}

fn bound_key(b: &Option<Bound>, row: &[Value], ty: Type) -> Result<Option<Option<(Value, bool)>>> {
    // Outer None: no bound. Inner None: bound is NULL, so nothing can match.
    match b {
        None => Ok(None),
        Some(b) => {
            let v = apply_affinity(eval(&b.expr, row)?, ty);
            Ok(Some((!v.is_null()).then_some((v, b.inclusive))))
        }
    }
}

impl Pipeline {
    pub fn new(levels: Vec<Level>, residual: Vec<BExpr>) -> Pipeline {
        let width = levels.iter().map(|l| l.table.columns.len()).sum();
        let n = levels.len();
        Pipeline {
            levels,
            residual,
            rowids: vec![0; n],
            cursors: (0..n).map(|_| None).collect(),
            row: vec![Value::Null; width],
            started: false,
            rows_examined: 0,
        }
    }

    fn open(&mut self, pager: &mut Pager, i: usize) -> Result<LevelCursor> {
        let lv = &self.levels[i];
        let root = lv.table.root;
        Ok(match &lv.access {
            Access::Full => LevelCursor::Table(Cursor::seek(pager, root, None, None, false)?),
            Access::RowidEq(e) => match apply_affinity(eval(e, &self.row)?, Type::Integer) {
                Value::Int(id) => LevelCursor::One(Some(rowid_key(id))),
                _ => LevelCursor::Empty,
            },
            Access::RowidRange { lo, hi } => {
                let lo = bound_key(lo, &self.row, Type::Integer)?;
                let hi = bound_key(hi, &self.row, Type::Integer)?;
                if matches!(lo, Some(None)) || matches!(hi, Some(None)) {
                    return Ok(LevelCursor::Empty);
                }
                // Non-integer bounds can't narrow an integer key; drop them.
                let start = match lo.flatten() {
                    Some((Value::Int(v), true)) => Some(rowid_key(v)),
                    Some((Value::Int(v), false)) if v == i64::MAX => return Ok(LevelCursor::Empty),
                    Some((Value::Int(v), false)) => Some(rowid_key(v + 1)),
                    Some((Value::Text(_), _)) => return Ok(LevelCursor::Empty), // id > 'text' never holds
                    _ => None,
                };
                let (end, incl) = match hi.flatten() {
                    Some((Value::Int(v), inclusive)) => (Some(rowid_key(v)), inclusive),
                    _ => (None, false),
                };
                LevelCursor::Table(Cursor::seek(pager, root, start.as_deref(), end, incl)?)
            }
            Access::IndexEq { index, key } => {
                let ty = lv.table.columns[index.column].ty;
                let v = apply_affinity(eval(key, &self.row)?, ty);
                if v.is_null() {
                    LevelCursor::Empty
                } else {
                    let mut start = Vec::new();
                    encode_key(&v, &mut start);
                    let mut end = start.clone();
                    end.push(0xFF);
                    LevelCursor::Index(Cursor::seek(pager, index.root, Some(&start), Some(end), false)?)
                }
            }
            Access::IndexRange { index, lo, hi } => {
                let ty = lv.table.columns[index.column].ty;
                let lo = bound_key(lo, &self.row, ty)?;
                let hi = bound_key(hi, &self.row, ty)?;
                if matches!(lo, Some(None)) || matches!(hi, Some(None)) {
                    return Ok(LevelCursor::Empty);
                }
                // Skip NULL entries: they never satisfy a comparison.
                let mut start = vec![0x02];
                if let Some((v, incl)) = lo.flatten() {
                    start.clear();
                    encode_key(&v, &mut start);
                    if !incl {
                        start.push(0xFF);
                    }
                }
                let (end, incl) = match hi.flatten() {
                    Some((v, incl)) => {
                        let mut e = Vec::new();
                        encode_key(&v, &mut e);
                        if incl {
                            e.push(0xFF);
                        }
                        (Some(e), false)
                    }
                    None => (None, false),
                };
                LevelCursor::Index(Cursor::seek(pager, index.root, Some(&start), end, incl)?)
            }
        })
    }

    /// Fetch the next row of level `i` into `self.row`. False when exhausted.
    fn advance(&mut self, pager: &mut Pager, i: usize) -> Result<bool> {
        loop {
            let lv = &self.levels[i];
            let table = &lv.table;
            let cur = self.cursors[i].as_mut().unwrap();
            let mut id = 0;
            let row = match cur {
                LevelCursor::Empty => None,
                LevelCursor::Table(c) => match c.next(pager)? {
                    Some((k, v)) => {
                        id = row_key_to_id(&k)?;
                        Some(decode_table_row(table, &k, &v)?)
                    }
                    None => None,
                },
                LevelCursor::One(key) => match key.take() {
                    Some(k) => {
                        id = row_key_to_id(&k)?;
                        btree::get(pager, table.root, &k)?
                            .map(|v| decode_table_row(table, &k, &v))
                            .transpose()?
                    }
                    None => None,
                },
                LevelCursor::Index(c) => match c.next(pager)? {
                    Some((k, _)) => {
                        let vals = decode_key(&k).map_err(DbError::Corrupt)?;
                        let Some(&Value::Int(rid)) = vals.last() else {
                            return Err(DbError::Corrupt("bad index entry".into()));
                        };
                        let rk = rowid_key(rid);
                        id = rid;
                        match btree::get(pager, table.root, &rk)? {
                            Some(v) => Some(decode_table_row(table, &rk, &v)?),
                            None => return Err(DbError::Corrupt(format!("index points at missing row {rid}"))),
                        }
                    }
                    None => None,
                },
            };
            let Some(row) = row else { return Ok(false) };
            self.rows_examined += 1;
            if pager.row_budget.is_some_and(|b| self.rows_examined > b) {
                return Err(DbError::Sql(format!(
                    "query stopped after examining {} rows (did a join lose its ON condition?)",
                    pager.row_budget.unwrap()
                )));
            }
            self.rowids[i] = id;
            let off = lv.offset;
            self.row[off..off + row.len()].clone_from_slice(&row);
            let mut ok = true;
            for f in &self.levels[i].filters {
                if truth(&eval(f, &self.row)?) != Some(true) {
                    ok = false;
                    break;
                }
            }
            if ok {
                return Ok(true);
            }
        }
    }

    /// Next joined row, or None when done.
    pub fn next(&mut self, pager: &mut Pager) -> Result<Option<&[Value]>> {
        let n = self.levels.len();
        if n == 0 {
            if self.started {
                return Ok(None);
            }
            self.started = true;
            for f in &self.residual {
                if truth(&eval(f, &self.row)?) != Some(true) {
                    return Ok(None);
                }
            }
            return Ok(Some(&self.row));
        }
        // Depth-first: find the deepest level that can advance.
        let mut i = if self.started { n - 1 } else { 0 };
        if !self.started {
            self.started = true;
            self.cursors[0] = Some(self.open(pager, 0)?);
        }
        loop {
            if self.advance(pager, i)? {
                if i + 1 == n {
                    return Ok(Some(&self.row));
                }
                i += 1;
                self.cursors[i] = Some(self.open(pager, i)?);
            } else {
                self.cursors[i] = None;
                if i == 0 {
                    return Ok(None);
                }
                i -= 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SELECT
// ---------------------------------------------------------------------------

pub struct QueryOutput {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub plan: Vec<String>,
    pub rows_examined: u64,
}

pub fn select(
    pager: &mut Pager,
    catalog: &HashMap<String, Table>,
    s: &Select,
    explain_only: bool,
) -> Result<QueryOutput> {
    let mut tables: Vec<(String, &Table)> = Vec::new();
    for tr in &s.from {
        let t = catalog
            .get(&tr.name)
            .ok_or_else(|| DbError::Sql(format!("no such table: {}", tr.name)))?;
        if tables.iter().any(|(a, _)| a.eq_ignore_ascii_case(&tr.alias)) {
            return sql_err(format!("table name used twice in FROM: {}", tr.alias));
        }
        tables.push((tr.alias.clone(), t));
    }
    let scope = Scope::for_tables(&tables);
    let (levels, residual) = plan_levels(&tables, &scope, s.filter.as_ref())?;

    // Expand * and name the output columns.
    let mut items: Vec<(Expr, String)> = Vec::new();
    for item in &s.items {
        match item {
            SelectItem::Star | SelectItem::TableStar(_) => {
                let only = match item {
                    SelectItem::TableStar(t) => Some(t),
                    _ => None,
                };
                if tables.is_empty() {
                    return sql_err("no tables specified");
                }
                let mut any = false;
                for c in &scope.cols {
                    if only.is_none_or(|t| c.table.eq_ignore_ascii_case(t)) {
                        any = true;
                        items.push((
                            Expr::Column {
                                table: Some(c.table.clone()),
                                name: c.name.clone(),
                            },
                            c.name.clone(),
                        ));
                    }
                }
                if !any {
                    return sql_err(format!("no such table: {}", only.unwrap()));
                }
            }
            SelectItem::Expr { expr, alias } => {
                let name = alias.clone().unwrap_or_else(|| match expr {
                    Expr::Column { name, .. } => name.clone(),
                    e => show(e),
                });
                items.push((expr.clone(), name));
            }
        }
    }

    // ORDER BY: a number picks an output column; a bare name may be an alias.
    let mut order: Vec<(Expr, bool)> = Vec::new();
    for t in &s.order_by {
        let e = match &t.expr {
            Expr::Lit(Value::Int(k)) => {
                if *k < 1 || *k as usize > items.len() {
                    return sql_err(format!(
                        "ORDER BY term out of range - should be between 1 and {}",
                        items.len()
                    ));
                }
                items[*k as usize - 1].0.clone()
            }
            // Output aliases win over table columns, as in SQLite.
            Expr::Column { table: None, name } => {
                match s.items.iter().find_map(|it| match it {
                    SelectItem::Expr { expr, alias: Some(a) } if a.eq_ignore_ascii_case(name) => Some(expr.clone()),
                    _ => None,
                }) {
                    Some(e) => e,
                    None => t.expr.clone(),
                }
            }
            e => e.clone(),
        };
        order.push((e, t.desc));
    }

    // GROUP BY: a number picks an output column; a bare name that is not a
    // column may be an output alias.
    let mut group_by: Vec<Expr> = Vec::new();
    for e in &s.group_by {
        group_by.push(match e {
            Expr::Lit(Value::Int(k)) => {
                if *k < 1 || *k as usize > items.len() {
                    return sql_err(format!(
                        "GROUP BY term out of range - should be between 1 and {}",
                        items.len()
                    ));
                }
                items[*k as usize - 1].0.clone()
            }
            Expr::Column { table: None, name } if scope.resolve(None, name).is_err() => s
                .items
                .iter()
                .find_map(|it| match it {
                    SelectItem::Expr { expr, alias: Some(a) } if a.eq_ignore_ascii_case(name) => Some(expr.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| e.clone()),
            e => e.clone(),
        });
    }

    let aggregate = !group_by.is_empty()
        || items.iter().any(|(e, _)| e.contains_agg())
        || s.having.as_ref().is_some_and(|h| h.contains_agg());

    let mut plan = explain_levels(&levels);
    let limit = eval_count(s.limit.as_ref(), "LIMIT")?;
    let offset = eval_count(s.offset.as_ref(), "OFFSET")?.unwrap_or(0);

    // Output rows paired with their sort keys.
    let mut out: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
    let mut pipe = Pipeline::new(levels, residual);
    let names: Vec<String> = items.iter().map(|(_, n)| n.clone()).collect();

    if aggregate {
        // Group keys bound against the joined row.
        let groups: Vec<BExpr> = group_by.iter().map(|e| bind_plain(e, &scope)).collect::<Result<_>>()?;
        if group_by.iter().any(|e| e.contains_agg()) {
            return sql_err("aggregate functions are not allowed in GROUP BY");
        }
        // Aggregates found while binding the post-aggregation expressions.
        let mut aggs: Vec<(AggFunc, Option<BExpr>, bool, Expr)> = Vec::new();
        let ng = groups.len();
        let post = |e: &Expr, aggs: &mut Vec<(AggFunc, Option<BExpr>, bool, Expr)>| -> Result<BExpr> {
            bind_post(e, &scope, &groups, ng, aggs)
        };
        let proj: Vec<BExpr> = items.iter().map(|(e, _)| post(e, &mut aggs)).collect::<Result<_>>()?;
        let having = s.having.as_ref().map(|h| post(h, &mut aggs)).transpose()?;
        let order_b: Vec<BExpr> = order.iter().map(|(e, _)| post(e, &mut aggs)).collect::<Result<_>>()?;

        if !explain_only {
            let mut table: HashMap<Vec<Value>, Vec<AggState>> = HashMap::new();
            let mut first_seen: Vec<Vec<Value>> = Vec::new();
            while let Some(row) = pipe.next(pager)? {
                let key: Vec<Value> = groups.iter().map(|g| eval(g, row)).collect::<Result<_>>()?;
                let states = match table.get_mut(&key) {
                    Some(s) => s,
                    None => {
                        first_seen.push(key.clone());
                        table
                            .entry(key.clone())
                            .or_insert_with(|| aggs.iter().map(|(f, _, d, _)| AggState::new(*f, *d)).collect())
                    }
                };
                for (st, (_, arg, _, _)) in states.iter_mut().zip(&aggs) {
                    st.step(arg.as_ref().map(|a| eval(a, row)).transpose()?)?;
                }
            }
            if groups.is_empty() && first_seen.is_empty() {
                first_seen.push(Vec::new());
                table.insert(
                    Vec::new(),
                    aggs.iter().map(|(f, _, d, _)| AggState::new(*f, *d)).collect(),
                );
            }
            for key in first_seen {
                let states = &table[&key];
                let mut row = key.clone();
                row.extend(states.iter().map(|s| s.finish()));
                if let Some(h) = &having {
                    if truth(&eval(h, &row)?) != Some(true) {
                        continue;
                    }
                }
                let vals = proj.iter().map(|p| eval(p, &row)).collect::<Result<Vec<_>>>()?;
                let keys = order_b.iter().map(|p| eval(p, &row)).collect::<Result<Vec<_>>>()?;
                out.push((vals, keys));
            }
        }
        let agg_text: Vec<String> = aggs.iter().map(|a| show(&a.3)).collect();
        let mut head = if group_by.is_empty() {
            format!("AGGREGATE {}", agg_text.join(", "))
        } else {
            format!(
                "GROUP BY {} (hash){}",
                group_by.iter().map(show).collect::<Vec<_>>().join(", "),
                if agg_text.is_empty() {
                    String::new()
                } else {
                    format!(" computing {}", agg_text.join(", "))
                }
            )
        };
        if let Some(h) = &s.having {
            head.push_str(&format!(" HAVING {}", show(h)));
        }
        plan.insert(0, head);
    } else {
        if s.having.is_some() {
            return sql_err("a GROUP BY clause is required before HAVING");
        }
        let proj: Vec<BExpr> = items
            .iter()
            .map(|(e, _)| bind_plain(e, &scope))
            .collect::<Result<_>>()?;
        let order_b: Vec<BExpr> = order
            .iter()
            .map(|(e, _)| bind_plain(e, &scope))
            .collect::<Result<_>>()?;
        // Rows already come out in this order? Then no sort is needed and
        // LIMIT can stop the scan early.
        let presorted = !order.is_empty() && order_satisfied(&pipe.levels, &order_b, &order);
        let streaming = (order.is_empty() || presorted) && !s.distinct;
        if !order.is_empty() && presorted {
            plan.insert(
                0,
                format!("ORDER BY {} (already in order, no sort)", order_text(&order)),
            );
        }
        if !explain_only {
            let stop = limit.map(|l| l.saturating_add(offset));
            while let Some(row) = pipe.next(pager)? {
                let vals = proj.iter().map(|p| eval(p, row)).collect::<Result<Vec<_>>>()?;
                let keys = if streaming {
                    Vec::new()
                } else {
                    order_b.iter().map(|p| eval(p, row)).collect::<Result<_>>()?
                };
                out.push((vals, keys));
                if streaming && stop.is_some_and(|s| out.len() as u64 >= s) {
                    break;
                }
            }
        }
        if streaming {
            order.clear();
        }
    }

    if s.distinct {
        let mut seen = std::collections::HashSet::new();
        out.retain(|(vals, _)| seen.insert(vals.clone()));
        plan.insert(0, "DISTINCT (hash)".into());
    }
    if !order.is_empty() {
        let dirs: Vec<bool> = order.iter().map(|(_, d)| *d).collect();
        out.sort_by(|a, b| {
            for (i, desc) in dirs.iter().enumerate() {
                let o = a.1[i].total_cmp(&b.1[i]);
                if o.is_ne() {
                    return if *desc { o.reverse() } else { o };
                }
            }
            std::cmp::Ordering::Equal
        });
        plan.insert(0, format!("SORT BY {}", order_text(&order)));
    }
    if limit.is_some() || offset > 0 {
        let txt = match limit {
            Some(l) if offset > 0 => format!("LIMIT {l} OFFSET {offset}"),
            Some(l) => format!("LIMIT {l}"),
            None => format!("OFFSET {offset}"),
        };
        plan.insert(0, txt);
    }
    let rows: Vec<Vec<Value>> = out
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX)))
        .map(|(v, _)| v)
        .collect();
    Ok(QueryOutput {
        columns: names,
        rows,
        plan: indent(plan),
        rows_examined: pipe.rows_examined,
    })
}

fn order_text(order: &[(Expr, bool)]) -> String {
    order
        .iter()
        .map(|(e, d)| format!("{}{}", show(e), if *d { " DESC" } else { "" }))
        .collect::<Vec<_>>()
        .join(", ")
}

/// True if a single-table scan already yields rows in ORDER BY order.
fn order_satisfied(levels: &[Level], order_b: &[BExpr], order: &[(Expr, bool)]) -> bool {
    if levels.len() != 1 || order.len() != 1 || order[0].1 {
        return false;
    }
    let lv = &levels[0];
    let BExpr::Col(c) = order_b[0] else { return false };
    match &lv.access {
        Access::Full | Access::RowidRange { .. } | Access::RowidEq(_) => lv.table.pk.map(|p| lv.offset + p) == Some(c),
        // Index entries are (value, rowid), so they come out in value order.
        Access::IndexRange { index, .. } | Access::IndexEq { index, .. } => lv.offset + index.column == c,
    }
}

fn eval_count(e: Option<&Expr>, what: &str) -> Result<Option<u64>> {
    let Some(e) = e else { return Ok(None) };
    match eval(&bind_plain(e, &Scope { cols: Vec::new() })?, &[])? {
        // A negative LIMIT means no limit in SQLite.
        Value::Int(n) if n < 0 => Ok(if what == "LIMIT" { None } else { Some(0) }),
        Value::Int(n) => Ok(Some(n as u64)),
        _ => sql_err(format!("datatype mismatch in {what}")),
    }
}

/// Bind an expression evaluated after grouping: group-by expressions and
/// aggregates become columns of the grouped row.
fn bind_post(
    e: &Expr,
    scope: &Scope,
    groups: &[BExpr],
    ng: usize,
    aggs: &mut Vec<(AggFunc, Option<BExpr>, bool, Expr)>,
) -> Result<BExpr> {
    if !e.contains_agg() {
        if let Ok(b) = bind_plain(e, scope) {
            if let Some(i) = groups.iter().position(|g| *g == b) {
                return Ok(BExpr::Col(i));
            }
            if b.max_column().is_none() {
                return Ok(b);
            }
        }
    }
    match e {
        Expr::Agg { func, arg, distinct } => {
            let a = match arg {
                Some(a) => {
                    if a.contains_agg() {
                        return sql_err("aggregate functions cannot be nested");
                    }
                    Some(bind_plain(a, scope)?)
                }
                None => None,
            };
            let i = match aggs
                .iter()
                .position(|(f, x, d, _)| f == func && *x == a && d == distinct)
            {
                Some(i) => i,
                None => {
                    aggs.push((*func, a, *distinct, e.clone()));
                    aggs.len() - 1
                }
            };
            Ok(BExpr::Col(ng + i))
        }
        Expr::Column { table, name } => {
            scope.resolve(table.as_deref(), name)?;
            let full = match table {
                Some(t) => format!("{t}.{name}"),
                None => name.clone(),
            };
            sql_err(format!(
                "column {full} must appear in GROUP BY or be used in an aggregate"
            ))
        }
        // Rebuild the node with its children bound post-aggregation.
        _ => rebuild(e, scope, &mut |x: &Expr| bind_post(x, scope, groups, ng, aggs)),
    }
}

/// Bind one level of `e`, binding its direct children with `child`.
fn rebuild(e: &Expr, scope: &Scope, child: &mut dyn FnMut(&Expr) -> Result<BExpr>) -> Result<BExpr> {
    let mut c = |x: &Expr| child(x).map(Box::new);
    Ok(match e {
        Expr::Lit(v) => BExpr::Lit(v.clone()),
        Expr::Neg(x) => BExpr::Neg(c(x)?),
        Expr::Not(x) => BExpr::Not(c(x)?),
        Expr::Binary(op, l, r) => {
            let (lb, rb) = (*c(l)?, *c(r)?);
            if matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            ) {
                let (lb, rb) = compare_affinity(l, r, scope, lb, rb);
                BExpr::Bin(*op, Box::new(lb), Box::new(rb))
            } else {
                BExpr::Bin(*op, Box::new(lb), Box::new(rb))
            }
        }
        Expr::IsNull { expr, negated } => BExpr::IsNull(c(expr)?, *negated),
        Expr::InList { expr, list, negated } => {
            let t = c(expr)?;
            let items = in_items(expr, list, scope, |x| c(x).map(|b| *b))?;
            BExpr::InList(t, items, *negated)
        }
        Expr::Between { expr, lo, hi, negated } => {
            let ge = Expr::bin(BinOp::Ge, (**expr).clone(), (**lo).clone());
            let le = Expr::bin(BinOp::Le, (**expr).clone(), (**hi).clone());
            let inner = rebuild(&Expr::bin(BinOp::And, ge, le), scope, child)?;
            if *negated {
                BExpr::Not(Box::new(inner))
            } else {
                inner
            }
        }
        Expr::Like { expr, pattern, negated } => BExpr::Like(c(expr)?, c(pattern)?, *negated),
        Expr::Func { name, args } => {
            // Reuse the scalar binder for the function lookup.
            let probe = bind_plain(
                &Expr::Func {
                    name: name.clone(),
                    args: vec![],
                },
                scope,
            );
            let f = match probe {
                Ok(BExpr::Func(f, _)) => f,
                _ => return sql_err(format!("no such function: {name}")),
            };
            let mut bargs = Vec::new();
            for a in args {
                bargs.push(*c(a)?);
            }
            BExpr::Func(f, bargs)
        }
        Expr::Column { .. } | Expr::Agg { .. } => child(e)?,
    })
}

pub fn explain_levels(levels: &[Level]) -> Vec<String> {
    let mut lines = Vec::new();
    for (i, lv) in levels.iter().enumerate() {
        let name = if lv.alias == lv.table.name {
            lv.table.name.clone()
        } else {
            format!("{} AS {}", lv.table.name, lv.alias)
        };
        let mut line = match &lv.access {
            Access::Full => format!("SCAN {name}"),
            Access::RowidEq(_) => format!("SEARCH {name} USING ROWID ({})", lv.access_text),
            Access::RowidRange { .. } => format!("SCAN {name} USING ROWID RANGE ({})", lv.access_text),
            Access::IndexEq { index, .. } => format!("SEARCH {name} USING INDEX {} ({})", index.name, lv.access_text),
            Access::IndexRange { index, .. } => {
                format!("SCAN {name} USING INDEX {} RANGE ({})", index.name, lv.access_text)
            }
        };
        if !lv.filter_text.is_empty() {
            line.push_str(&format!(" FILTER {}", lv.filter_text.join(" AND ")));
        }
        if i > 0 {
            line = format!("FOR EACH ROW: {line}");
        }
        lines.push(line);
    }
    lines
}

/// Indent plan lines so each operator sits under the one that consumes it.
fn indent(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| format!("{}{}", "  ".repeat(i), l))
        .collect()
}
