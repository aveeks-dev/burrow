//! The schema, stored in its own B+tree (root page 1) so it is covered by
//! the same log and recovery as everything else.

use crate::btree;
use crate::pager::{DbError, Pager, Result};
use crate::sql::ast::Type;
use crate::value::{decode_row, encode_key, encode_row, Value};

pub const CATALOG_ROOT: u32 = 1;

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub ty: Type,
    pub not_null: bool,
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub column: usize,
    pub root: u32,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    /// Column that is the row id (INTEGER PRIMARY KEY), if any.
    pub pk: Option<usize>,
    pub root: u32,
    pub indexes: Vec<Index>,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn encode(&self) -> Vec<u8> {
        let mut v = vec![
            Value::Int(self.root as i64),
            Value::Int(self.pk.map_or(-1, |p| p as i64)),
        ];
        v.push(Value::Int(self.columns.len() as i64));
        for c in &self.columns {
            v.push(Value::Text(c.name.clone()));
            v.push(Value::Int(matches!(c.ty, Type::Integer) as i64));
            v.push(Value::Int(c.not_null as i64));
        }
        v.push(Value::Int(self.indexes.len() as i64));
        for ix in &self.indexes {
            v.push(Value::Text(ix.name.clone()));
            v.push(Value::Int(ix.column as i64));
            v.push(Value::Int(ix.root as i64));
        }
        encode_row(&v)
    }

    fn decode(name: String, bytes: &[u8]) -> Result<Table> {
        let bad = || DbError::Corrupt(format!("bad catalog entry for {name}"));
        let vals = decode_row(bytes).map_err(DbError::Corrupt)?;
        let mut it = vals.into_iter();
        let int = |it: &mut std::vec::IntoIter<Value>| match it.next() {
            Some(Value::Int(i)) => Ok(i),
            _ => Err(bad()),
        };
        let text = |it: &mut std::vec::IntoIter<Value>| match it.next() {
            Some(Value::Text(s)) => Ok(s),
            _ => Err(DbError::Corrupt("bad catalog entry".into())),
        };
        let root = int(&mut it)? as u32;
        let pk = int(&mut it)?;
        let ncols = int(&mut it)?;
        let mut columns = Vec::new();
        for _ in 0..ncols {
            let name = text(&mut it)?;
            let ty = if int(&mut it)? == 1 { Type::Integer } else { Type::Text };
            let not_null = int(&mut it)? == 1;
            columns.push(Column { name, ty, not_null });
        }
        let nidx = int(&mut it)?;
        let mut indexes = Vec::new();
        for _ in 0..nidx {
            let name = text(&mut it)?;
            let column = int(&mut it)? as usize;
            let root = int(&mut it)? as u32;
            indexes.push(Index { name, column, root });
        }
        Ok(Table {
            name,
            columns,
            pk: (pk >= 0).then_some(pk as usize),
            root,
            indexes,
        })
    }
}

fn key(name: &str) -> Vec<u8> {
    let mut k = Vec::new();
    encode_key(&Value::Text(name.to_string()), &mut k);
    k
}

pub fn save(pager: &mut Pager, t: &Table) -> Result<()> {
    btree::put(pager, CATALOG_ROOT, &key(&t.name), &t.encode())?;
    Ok(())
}

pub fn load(pager: &mut Pager) -> Result<Vec<Table>> {
    let mut out = Vec::new();
    let mut c = btree::Cursor::seek(pager, CATALOG_ROOT, None, None, false)?;
    while let Some((k, v)) = c.next(pager)? {
        let name = match crate::value::decode_key(&k).map_err(DbError::Corrupt)?.pop() {
            Some(Value::Text(s)) => s,
            _ => return Err(DbError::Corrupt("bad catalog key".into())),
        };
        out.push(Table::decode(name, &v)?);
    }
    Ok(out)
}
