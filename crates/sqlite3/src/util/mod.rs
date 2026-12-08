//! Low-level utilities shared by every layer: ports of `util.c` and the
//! character tables in `global.c`.

pub mod bstr;
pub mod ctype;
pub mod logest;
pub mod num;
pub mod strings;
pub mod varint;
pub mod vlist;

pub use logest::LogEst;
