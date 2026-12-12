//! The virtual machine that runs SQL statements (`vdbe*.c`).
//!
//! So far (Phase 5, steps 1 and 2): values ([`Mem`]) with their
//! conversions, affinity and comparison; the record format; the opcode
//! table; and programs ([`Vdbe`]): building, patching and `EXPLAIN`
//! listings.

pub mod api;
pub mod blob;
pub mod cursor;
pub mod exec;
pub mod frame;
pub mod func;
pub mod halt;
pub mod mem;
pub mod opcodes;
pub mod program;
pub mod record;
pub mod sort;
pub mod trace;
pub mod vtab;

pub use api::Statement;
pub use blob::{Blob, BlobTable};
pub use exec::{ReadyParams, Step};
pub use mem::{mem_compare, CollSeq, Mem};
pub use program::{display_comment, display_p4, ListRow, Lister, Op, Vdbe, P4};
pub use record::{make_record, KeyInfo, SharedKeyInfo, UnpackedRecord};
