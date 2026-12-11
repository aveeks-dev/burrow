//! Bound expressions and their evaluation, following SQLite's rules for the
//! types Burrow supports (NULL, INTEGER, TEXT): three-valued logic, integer
//! division that truncates, NULL on division by zero, and column affinity in
//! comparisons.

use std::cmp::Ordering;

use crate::pager::{DbError, Result};
use crate::sql::ast::{AggFunc, BinOp, Type};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum BExpr {
    Lit(Value),
    /// Index into the current row.
    Col(usize),
    /// Apply a column type's affinity to a value before comparing it.
    Affinity(Box<BExpr>, Type),
    Neg(Box<BExpr>),
    Not(Box<BExpr>),
    Bin(BinOp, Box<BExpr>, Box<BExpr>),
    IsNull(Box<BExpr>, bool),
    InList(Box<BExpr>, Vec<BExpr>, bool),
    Like(Box<BExpr>, Box<BExpr>, bool),
    Func(Func, Vec<BExpr>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Func {
    Length,
    Upper,
    Lower,
    Abs,
    Typeof,
    Coalesce,
    NullIf,
    Min,
    Max,
}

impl BExpr {
    /// Every row column this expression reads.
    pub fn columns(&self, out: &mut Vec<usize>) {
        match self {
            BExpr::Lit(_) => {}
            BExpr::Col(i) => out.push(*i),
            BExpr::Affinity(e, _) | BExpr::Neg(e) | BExpr::Not(e) | BExpr::IsNull(e, _) => e.columns(out),
            BExpr::Bin(_, l, r) | BExpr::Like(l, r, _) => {
                l.columns(out);
                r.columns(out);
            }
            BExpr::InList(e, list, _) => {
                e.columns(out);
                list.iter().for_each(|x| x.columns(out));
            }
            BExpr::Func(_, args) => args.iter().for_each(|x| x.columns(out)),
        }
    }

    pub fn max_column(&self) -> Option<usize> {
        let mut cols = Vec::new();
        self.columns(&mut cols);
        cols.into_iter().max()
    }
}

fn sql_err(m: impl Into<String>) -> DbError {
    DbError::Sql(m.into())
}

/// Parse a text value the way SQLite's numeric affinity does: the whole
/// string (ignoring surrounding spaces) must be an integer.
pub fn text_as_int(s: &str) -> Option<i64> {
    let t = s.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\n' || c == '\r');
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.strip_prefix('+').unwrap_or(t).parse().ok()
}

/// Convert to an integer for arithmetic, like SQLite: the longest numeric
/// prefix of a string, or 0.
fn arith_int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        Value::Text(s) => {
            let t = s.trim_start_matches([' ', '\t', '\n', '\r']);
            let (neg, rest) = match t.as_bytes().first() {
                Some(b'-') => (true, &t[1..]),
                Some(b'+') => (false, &t[1..]),
                _ => (false, t),
            };
            let end = rest.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(rest.len());
            let mut n: i64 = 0;
            for b in rest[..end].bytes() {
                n = n.saturating_mul(10).saturating_add((b - b'0') as i64);
            }
            if neg {
                -n
            } else {
                n
            }
        }
        Value::Null => 0,
    }
}

pub fn apply_affinity(v: Value, ty: Type) -> Value {
    match (ty, v) {
        (Type::Integer, Value::Text(s)) => match text_as_int(&s) {
            Some(i) => Value::Int(i),
            None => Value::Text(s),
        },
        (Type::Text, Value::Int(i)) => Value::Text(i.to_string()),
        (_, v) => v,
    }
}

/// SQL truth value: None for NULL.
pub fn truth(v: &Value) -> Option<bool> {
    match v {
        Value::Null => None,
        v => Some(arith_int(v) != 0),
    }
}

fn bool_val(b: Option<bool>) -> Value {
    match b {
        None => Value::Null,
        Some(b) => Value::Int(b as i64),
    }
}

fn as_text(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Case-insensitive (ASCII) LIKE with % and _, as in SQLite.
pub fn like(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let eq = |a: char, b: char| a.eq_ignore_ascii_case(&b);
    // Iterative matcher with backtracking to the last %.
    let (mut ti, mut pi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '%' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '_' || eq(p[pi], t[ti])) {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '%')
}

pub fn compare(op: BinOp, a: &Value, b: &Value) -> Value {
    if a.is_null() || b.is_null() {
        return Value::Null;
    }
    let o = a.total_cmp(b);
    let r = match op {
        BinOp::Eq => o == Ordering::Equal,
        BinOp::Ne => o != Ordering::Equal,
        BinOp::Lt => o == Ordering::Less,
        BinOp::Le => o != Ordering::Greater,
        BinOp::Gt => o == Ordering::Greater,
        BinOp::Ge => o != Ordering::Less,
        _ => unreachable!(),
    };
    Value::Int(r as i64)
}

pub fn eval(e: &BExpr, row: &[Value]) -> Result<Value> {
    Ok(match e {
        BExpr::Lit(v) => v.clone(),
        BExpr::Col(i) => row[*i].clone(),
        BExpr::Affinity(e, ty) => apply_affinity(eval(e, row)?, *ty),
        BExpr::Neg(e) => match eval(e, row)? {
            Value::Null => Value::Null,
            v => Value::Int(arith_int(&v).checked_neg().ok_or_else(|| sql_err("integer overflow"))?),
        },
        BExpr::Not(e) => bool_val(truth(&eval(e, row)?).map(|b| !b)),
        BExpr::Bin(BinOp::And, l, r) => {
            let a = truth(&eval(l, row)?);
            if a == Some(false) {
                return Ok(Value::Int(0));
            }
            let b = truth(&eval(r, row)?);
            bool_val(match (a, b) {
                (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            })
        }
        BExpr::Bin(BinOp::Or, l, r) => {
            let a = truth(&eval(l, row)?);
            if a == Some(true) {
                return Ok(Value::Int(1));
            }
            let b = truth(&eval(r, row)?);
            bool_val(match (a, b) {
                (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            })
        }
        BExpr::Bin(op, l, r) => {
            let a = eval(l, row)?;
            let b = eval(r, row)?;
            binary(*op, &a, &b)?
        }
        BExpr::IsNull(e, negated) => Value::Int((eval(e, row)?.is_null() != *negated) as i64),
        BExpr::InList(e, list, negated) => {
            let v = eval(e, row)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            let mut saw_null = false;
            let mut found = false;
            for x in list {
                let x = eval(x, row)?;
                match compare(BinOp::Eq, &v, &x) {
                    Value::Null => saw_null = true,
                    Value::Int(1) => {
                        found = true;
                        break;
                    }
                    _ => {}
                }
            }
            if found {
                Value::Int(!*negated as i64)
            } else if saw_null {
                Value::Null
            } else {
                Value::Int(*negated as i64)
            }
        }
        BExpr::Like(e, p, negated) => {
            let v = eval(e, row)?;
            let p = eval(p, row)?;
            if v.is_null() || p.is_null() {
                Value::Null
            } else {
                Value::Int((like(&as_text(&v), &as_text(&p)) != *negated) as i64)
            }
        }
        BExpr::Func(f, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, row)?);
            }
            call(*f, vals)?
        }
    })
}

pub fn binary(op: BinOp, a: &Value, b: &Value) -> Result<Value> {
    use BinOp::*;
    Ok(match op {
        Eq | Ne | Lt | Le | Gt | Ge => compare(op, a, b),
        Concat => {
            if a.is_null() || b.is_null() {
                Value::Null
            } else {
                Value::Text(as_text(a) + &as_text(b))
            }
        }
        Add | Sub | Mul | Div | Rem => {
            if a.is_null() || b.is_null() {
                return Ok(Value::Null);
            }
            let (x, y) = (arith_int(a), arith_int(b));
            let r = match op {
                Add => x.checked_add(y),
                Sub => x.checked_sub(y),
                Mul => x.checked_mul(y),
                Div | Rem if y == 0 => return Ok(Value::Null),
                Div => x.checked_div(y),
                Rem => Some(x.wrapping_rem(y)),
                _ => unreachable!(),
            };
            Value::Int(r.ok_or_else(|| sql_err("integer overflow"))?)
        }
        And | Or => unreachable!("handled with short-circuiting"),
    })
}

fn call(f: Func, mut v: Vec<Value>) -> Result<Value> {
    Ok(match f {
        Func::Length => match &v[0] {
            Value::Null => Value::Null,
            x => Value::Int(as_text(x).chars().count() as i64),
        },
        Func::Upper => match &v[0] {
            Value::Null => Value::Null,
            x => Value::Text(as_text(x).to_ascii_uppercase()),
        },
        Func::Lower => match &v[0] {
            Value::Null => Value::Null,
            x => Value::Text(as_text(x).to_ascii_lowercase()),
        },
        Func::Abs => match &v[0] {
            Value::Null => Value::Null,
            x => Value::Int(arith_int(x).checked_abs().ok_or_else(|| sql_err("integer overflow"))?),
        },
        Func::Typeof => Value::Text(
            match v[0] {
                Value::Null => "null",
                Value::Int(_) => "integer",
                Value::Text(_) => "text",
            }
            .into(),
        ),
        Func::Coalesce => v.into_iter().find(|x| !x.is_null()).unwrap_or(Value::Null),
        Func::NullIf => {
            if compare(BinOp::Eq, &v[0], &v[1]) == Value::Int(1) {
                Value::Null
            } else {
                v.swap_remove(0)
            }
        }
        Func::Min | Func::Max => {
            if v.iter().any(|x| x.is_null()) {
                return Ok(Value::Null);
            }
            let want = if f == Func::Min {
                Ordering::Less
            } else {
                Ordering::Greater
            };
            v.into_iter()
                .reduce(|a, b| if b.total_cmp(&a) == want { b } else { a })
                .unwrap()
        }
    })
}

/// Running state of one aggregate.
#[derive(Clone, Debug)]
pub struct AggState {
    pub func: AggFunc,
    pub distinct: bool,
    pub count: i64,
    pub sum: Option<i64>,
    pub best: Option<Value>,
    pub seen: Option<std::collections::HashSet<Value>>,
}

impl AggState {
    pub fn new(func: AggFunc, distinct: bool) -> Self {
        AggState {
            func,
            distinct,
            count: 0,
            sum: None,
            best: None,
            seen: distinct.then(Default::default),
        }
    }

    /// Feed one input. `None` means COUNT(*), which counts every row.
    pub fn step(&mut self, v: Option<Value>) -> Result<()> {
        let Some(v) = v else {
            self.count += 1;
            return Ok(());
        };
        if v.is_null() {
            return Ok(());
        }
        if let Some(seen) = self.seen.as_mut() {
            if !seen.insert(v.clone()) {
                return Ok(());
            }
        }
        self.count += 1;
        match self.func {
            AggFunc::Count => {}
            AggFunc::Sum => {
                let x = arith_int(&v);
                self.sum = Some(
                    self.sum
                        .unwrap_or(0)
                        .checked_add(x)
                        .ok_or_else(|| sql_err("integer overflow"))?,
                );
            }
            AggFunc::Min | AggFunc::Max => {
                let want = if self.func == AggFunc::Min {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
                if self.best.as_ref().is_none_or(|b| v.total_cmp(b) == want) {
                    self.best = Some(v);
                }
            }
        }
        Ok(())
    }

    pub fn finish(&self) -> Value {
        match self.func {
            AggFunc::Count => Value::Int(self.count),
            AggFunc::Sum => self.sum.map_or(Value::Null, Value::Int),
            AggFunc::Min | AggFunc::Max => self.best.clone().unwrap_or(Value::Null),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_matches_sqlite() {
        assert!(like("Hello", "h%"));
        assert!(like("Hello", "%LL%"));
        assert!(like("Hello", "H_llo"));
        assert!(!like("Hello", "H_lo"));
        assert!(like("", "%"));
        assert!(like("abcabc", "%bc"));
        assert!(!like("abc", "abcd"));
    }

    #[test]
    fn affinity() {
        assert_eq!(text_as_int(" 42 "), Some(42));
        assert_eq!(text_as_int("-7"), Some(-7));
        assert_eq!(text_as_int("4 2"), None);
        assert_eq!(text_as_int("+"), None);
        assert_eq!(arith_int(&Value::Text("12abc".into())), 12);
    }
}
