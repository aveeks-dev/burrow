//! Burrow: a small relational database written from scratch.
//!
//! Layers, bottom to top: `vfs` (files), `pager` (page cache + write-ahead
//! log), `btree` (B+tree on pages), `catalog` (schema), `sql` (lexer and
//! parser), `query` (planner and executor), `db` (statements, transactions).

pub mod btree;
pub mod catalog;
pub mod checksum;
pub mod db;
pub mod eval;
pub mod pager;
pub mod query;
pub mod rng;
pub mod sql;
pub mod value;
pub mod vfs;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use db::{Database, Output};
pub use pager::DbError;
pub use value::Value;
