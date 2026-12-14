//! The SQL compiler: parse trees, the parse context, the grammar's actions
//! and the tree builders behind them.  (The tokenizer, keyword table and
//! parser engine are in [`crate::parse`].)
//!
//! So far (Phase 6 step 2) the compiler builds parse trees: the actions
//! that would generate code (`sqlite3Select`, `sqlite3Insert`, the DDL
//! functions of `build.c`, ...) receive the trees through
//! [`parse::Parse::tree_trace`] and drop them.

pub mod agg;
pub mod alter;
pub mod analyze;
pub mod analyze_code;
pub mod ast;
pub mod attach;
pub mod auth;
pub mod build;
pub mod builtins;
pub mod bytecode_vtab;
pub mod callback;
pub mod carray;
pub mod codegen;
pub mod date;
pub mod dbpage;
pub mod dbstat;
pub mod delete;
pub mod expr;
pub mod exprcode;
pub mod exprinfo;
pub mod fkey;
pub mod func;
pub mod grammar;
pub mod insert;
pub mod json;
pub mod parse;
pub mod pragma;
pub mod pragma_tab;
pub mod pragma_vtab;
pub mod prepare;
pub mod rename;
pub mod resolve;
pub mod schema;
pub mod schema_dump;
pub mod select;
pub mod select_prep;
pub mod selectcode;
pub mod tk;
pub mod trans;
pub mod treeview;
pub mod trigger;
pub mod trigger_code;
pub mod update;
pub mod upsert;
pub mod vacuum;
pub mod vtab;
pub mod walker;
pub mod where_;
pub mod where_vtab;
pub mod wherecode;
pub mod whereexpr;
pub mod whereint;
pub mod window;
pub mod window_code;

pub use grammar::run_parser;
pub use parse::Parse;
