//! The SQL compiler: parse trees, the parse context, the grammar's actions
//! and the tree builders behind them.  (The tokenizer, keyword table and
//! parser engine are in [`crate::parse`].)
//!
//! So far (Phase 6 step 2) the compiler builds parse trees: the actions
//! that would generate code (`sqlite3Select`, `sqlite3Insert`, the DDL
//! functions of `build.c`, ...) receive the trees through
//! [`parse::Parse::tree_trace`] and drop them.

pub mod ast;
pub mod builtins;
pub mod expr;
pub mod grammar;
pub mod parse;
pub mod select;
pub mod tk;
pub mod treeview;
pub mod window;

pub use grammar::run_parser;
pub use parse::Parse;
