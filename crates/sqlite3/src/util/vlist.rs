//! Name/number pairs for SQL parameters.
//!
//! Port of `VList` (`sqlite3VListAdd`, `sqlite3VListNumToName`,
//! `sqlite3VListNameToNum` in `util.c`).  The parser records each named
//! parameter (`:name`, `@name`, `$name`) and its number here.
//!
//! In C a `VList` is a hand-packed `int` array with the names stored inline,
//! so it can be freed with a single call.  Here it is a plain vector of
//! pairs.  Lookups keep C's order: the first match wins.

/// A list of (parameter number, parameter name) pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VList {
    entries: Vec<(i32, Vec<u8>)>,
}

impl VList {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// `sqlite3VListAdd`: record that `name` is parameter number `value`.
    pub fn add(&mut self, name: &[u8], value: i32) {
        self.entries.push((value, name.to_vec()));
    }

    /// `sqlite3VListNumToName`: the name of parameter `value`, if any.
    pub fn num_to_name(&self, value: i32) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(v, _)| *v == value)
            .map(|(_, n)| n.as_slice())
    }

    /// `sqlite3VListNameToNum`: the number of the parameter called `name`,
    /// or 0 if there is none.
    pub fn name_to_num(&self, name: &[u8]) -> i32 {
        self.entries
            .iter()
            .find(|(_, n)| n.as_slice() == name)
            .map_or(0, |(v, _)| *v)
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate over (number, name) pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (i32, &[u8])> {
        self.entries.iter().map(|(v, n)| (*v, n.as_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups() {
        let mut v = VList::new();
        assert_eq!(v.name_to_num(b":a"), 0);
        v.add(b":a", 1);
        v.add(b"$bb", 2);
        v.add(b":a", 3);
        assert_eq!(v.name_to_num(b":a"), 1);
        assert_eq!(v.name_to_num(b"$bb"), 2);
        assert_eq!(v.name_to_num(b"$b"), 0);
        assert_eq!(v.num_to_name(3), Some(&b":a"[..]));
        assert_eq!(v.num_to_name(9), None);
    }
}
