//! A set of rowids (`RowSet`).
//!
//! Port of `rowset.c`.  The VDBE uses a `RowSet` in two ways, never both
//! on the same object:
//!
//! * Collect rowids with [`RowSet::insert`], then read them back in
//!   increasing order without duplicates with [`RowSet::next_rowid`]
//!   (`OP_RowSetAdd` / `OP_RowSetRead`, used by `DELETE` and `UPDATE` with
//!   `OR` terms).
//! * Insert in batches and ask whether a rowid was inserted in an *earlier*
//!   batch with [`RowSet::test`] (`OP_RowSetTest`, used for recursive
//!   triggers and `IN` with multiple OR terms).
//!
//! C builds chunked linked lists, merge-sorts them and balances them into a
//! forest of binary trees to keep memory small.  Only the behaviour above
//! is observable, so this port uses a vector of pending values and a
//! `BTreeSet` for the values of earlier batches.

use std::collections::BTreeSet;

/// A set of rowids (`RowSet`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowSet {
    /// Values inserted since the last batch change (`pEntry`).
    pending: Vec<i64>,
    /// True while `pending` is in increasing order (`ROWSET_SORTED`).
    sorted: bool,
    /// Values from earlier batches (`pForest`).
    forest: BTreeSet<i64>,
    /// `iBatch`
    batch: i32,
    /// `ROWSET_NEXT`: reading has started.
    reading: bool,
    /// Read position into `pending` once reading has started.
    read_pos: usize,
}

impl RowSet {
    /// `sqlite3RowSetInit`
    pub fn new() -> Self {
        RowSet {
            sorted: true,
            ..Default::default()
        }
    }

    /// `sqlite3RowSetClear`: empty the set.  The batch number is kept, as
    /// in C.
    pub fn clear(&mut self) {
        let batch = self.batch;
        *self = RowSet::new();
        self.batch = batch;
    }

    /// `sqlite3RowSetInsert`
    ///
    /// # Panics
    /// In debug builds, if reading with [`RowSet::next_rowid`] has started.
    pub fn insert(&mut self, rowid: i64) {
        debug_assert!(!self.reading, "RowSet::insert after RowSet::next_rowid");
        if let Some(&last) = self.pending.last() {
            if rowid <= last {
                self.sorted = false;
            }
        }
        self.pending.push(rowid);
    }

    /// `sqlite3RowSetNext`: the smallest remaining rowid, or `None` when the
    /// set is exhausted.  Duplicates are returned once.
    pub fn next_rowid(&mut self) -> Option<i64> {
        debug_assert!(
            self.forest.is_empty(),
            "RowSet::next_rowid after RowSet::test"
        );
        if !self.reading {
            if !self.sorted {
                self.pending.sort_unstable();
            }
            self.pending.dedup();
            self.sorted = true;
            self.reading = true;
            self.read_pos = 0;
        }
        let v = self.pending.get(self.read_pos).copied();
        if v.is_some() {
            self.read_pos += 1;
            if self.read_pos == self.pending.len() {
                // C clears the set as soon as the last value is read, which
                // also allows inserting again.
                self.clear();
            }
        }
        v
    }

    /// `sqlite3RowSetTest`: was `rowid` inserted before the current batch?
    /// The first call with a new `batch` number moves everything inserted so
    /// far into the searchable set.
    pub fn test(&mut self, batch: i32, rowid: i64) -> bool {
        debug_assert!(!self.reading, "RowSet::test after RowSet::next_rowid");
        if batch != self.batch {
            self.forest.extend(self.pending.drain(..));
            self.sorted = true;
            self.batch = batch;
        }
        self.forest.contains(&rowid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_returns_sorted_distinct() {
        let mut r = RowSet::new();
        for v in [5, 3, 9, 3, -1, 9, 0] {
            r.insert(v);
        }
        let got: Vec<i64> = std::iter::from_fn(|| r.next_rowid()).collect();
        assert_eq!(got, vec![-1, 0, 3, 5, 9]);
        assert_eq!(r.next_rowid(), None);
    }

    #[test]
    fn test_sees_only_earlier_batches() {
        let mut r = RowSet::new();
        r.insert(10);
        r.insert(20);
        // Batch 0 is current: nothing from an earlier batch yet.
        assert!(!r.test(0, 10));
        // A new batch: values inserted before it become visible.
        assert!(r.test(1, 10));
        r.insert(30);
        assert!(!r.test(1, 30));
        assert!(r.test(2, 30));
        assert!(r.test(2, 20));
        assert!(!r.test(2, 25));
    }
}
