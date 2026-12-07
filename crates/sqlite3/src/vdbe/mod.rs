//! The virtual machine that runs SQL statements (`vdbe*.c`).
//!
//! Step 1 of Phase 5: values (`Mem`) with their conversions, affinity and
//! comparison, and the record format.

pub mod mem;
pub mod record;

pub use mem::{mem_compare, CollSeq, Mem};
pub use record::{make_record, KeyInfo, SharedKeyInfo, UnpackedRecord};
