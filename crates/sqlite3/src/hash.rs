//! The case-insensitive symbol table.
//!
//! Port of `hash.c`.  SQLite keeps tables, indexes, triggers, functions,
//! collations and modules in these tables, keyed by name, ignoring ASCII
//! case.  The iteration order is observable (for example, `PRAGMA
//! integrity_check` and schema reloads walk tables in hash order), so this
//! keeps C's exact layout rather than using `std::collections::HashMap`:
//! one doubly linked list of all elements, with each bucket pointing at a
//! contiguous run of that list.
//!
//! The bucket count after a resize is what SQLite's default allocator
//! gives on non-Apple platforms.  On macOS, C asks `malloc_size()` for the
//! real allocation size, which can add buckets and so change the order.
//! Matching that would tie the port to one allocator, so it is not done.

/// `SQLITE_MALLOC_SOFT_LIMIT`: the bucket array is kept under this many
/// bytes.
const MALLOC_SOFT_LIMIT: usize = 1024;
/// `sizeof(struct _ht)` on 64-bit platforms.
const HT_ENTRY_SIZE: usize = 16;

/// `strHash`: Knuth multiplicative hash over the bytes with bit 0x20
/// cleared, so ASCII case does not matter.
pub fn str_hash(key: &[u8]) -> u32 {
    key.iter().take_while(|&&c| c != 0).fold(0u32, |h, &c| {
        h.wrapping_add(u32::from(c & 0xdf))
            .wrapping_mul(0x9e37_79b1)
    })
}

#[derive(Debug, Clone)]
struct Elem<T> {
    next: Option<usize>,
    prev: Option<usize>,
    key: Vec<u8>,
    h: u32,
    data: T,
}

#[derive(Debug, Clone, Copy, Default)]
struct Bucket {
    count: u32,
    chain: Option<usize>,
}

/// A case-insensitive map from names to values (`Hash`).
#[derive(Debug, Clone)]
pub struct Hash<T> {
    slots: Vec<Option<Elem<T>>>,
    free: Vec<usize>,
    first: Option<usize>,
    count: u32,
    ht: Vec<Bucket>,
}

impl<T> Default for Hash<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Hash<T> {
    /// `sqlite3HashInit`
    pub fn new() -> Self {
        Hash {
            slots: Vec::new(),
            free: Vec::new(),
            first: None,
            count: 0,
            ht: Vec::new(),
        }
    }

    /// `sqliteHashCount`
    pub fn len(&self) -> usize {
        self.count as usize
    }

    /// True if the table is empty.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// `sqlite3HashClear`
    pub fn clear(&mut self) {
        self.slots.clear();
        self.free.clear();
        self.first = None;
        self.count = 0;
        self.ht.clear();
    }

    fn el(&self, i: usize) -> &Elem<T> {
        self.slots[i].as_ref().expect("live element")
    }

    fn el_mut(&mut self, i: usize) -> &mut Elem<T> {
        self.slots[i].as_mut().expect("live element")
    }

    /// `insertElement`: link element `new` into the list, at the head of
    /// bucket `bucket` if given.
    fn insert_element(&mut self, bucket: Option<usize>, new: usize) {
        let head = match bucket {
            Some(b) => {
                let e = &mut self.ht[b];
                let head = if e.count > 0 { e.chain } else { None };
                e.count += 1;
                e.chain = Some(new);
                head
            }
            None => None,
        };
        if let Some(head) = head {
            let head_prev = self.el(head).prev;
            {
                let n = self.el_mut(new);
                n.next = Some(head);
                n.prev = head_prev;
            }
            match head_prev {
                Some(p) => self.el_mut(p).next = Some(new),
                None => self.first = Some(new),
            }
            self.el_mut(head).prev = Some(new);
        } else {
            let first = self.first;
            {
                let n = self.el_mut(new);
                n.next = first;
                n.prev = None;
            }
            if let Some(f) = first {
                self.el_mut(f).prev = Some(new);
            }
            self.first = Some(new);
        }
    }

    /// `rehash`: resize to `new_size` buckets (capped by the soft limit).
    fn rehash(&mut self, new_size: usize) -> bool {
        let mut new_size = new_size;
        if new_size * HT_ENTRY_SIZE > MALLOC_SOFT_LIMIT {
            new_size = MALLOC_SOFT_LIMIT / HT_ENTRY_SIZE;
        }
        if new_size == self.ht.len() {
            return false;
        }
        self.ht = vec![Bucket::default(); new_size];
        let mut elem = self.first.take();
        while let Some(e) = elem {
            let next = self.el(e).next;
            let b = self.el(e).h as usize % new_size;
            self.insert_element(Some(b), e);
            elem = next;
        }
        true
    }

    /// `findElementWithHash`: the element for `key`, and the key's hash.
    fn find_element(&self, key: &[u8]) -> (Option<usize>, u32) {
        let h = str_hash(key);
        let (mut elem, mut count) = if self.ht.is_empty() {
            (self.first, self.count)
        } else {
            let b = &self.ht[h as usize % self.ht.len()];
            (b.chain, b.count)
        };
        while count > 0 {
            let Some(e) = elem else { break };
            let el = self.el(e);
            if el.h == h && crate::util::strings::str_icmp(&el.key, key) == 0 {
                return (Some(e), h);
            }
            elem = el.next;
            count -= 1;
        }
        (None, h)
    }

    /// `removeElement`
    fn remove_element(&mut self, e: usize) -> T {
        let (prev, next, h) = {
            let el = self.el(e);
            (el.prev, el.next, el.h)
        };
        match prev {
            Some(p) => self.el_mut(p).next = next,
            None => self.first = next,
        }
        if let Some(n) = next {
            self.el_mut(n).prev = prev;
        }
        if !self.ht.is_empty() {
            let b = h as usize % self.ht.len();
            let bucket = &mut self.ht[b];
            if bucket.chain == Some(e) {
                bucket.chain = next;
            }
            bucket.count -= 1;
        }
        let el = self.slots[e].take().expect("live element");
        self.free.push(e);
        self.count -= 1;
        if self.count == 0 {
            self.clear();
        }
        el.data
    }

    /// `sqlite3HashFind`
    pub fn find(&self, key: &[u8]) -> Option<&T> {
        self.find_element(key).0.map(|e| &self.el(e).data)
    }

    /// Like [`Hash::find`], for changing the value in place.
    pub fn find_mut(&mut self, key: &[u8]) -> Option<&mut T> {
        let e = self.find_element(key).0?;
        Some(&mut self.el_mut(e).data)
    }

    /// `sqlite3HashInsert` with non-NULL data: set the value for `key` and
    /// return the old value, if any.  When replacing, the stored key is
    /// replaced too, so its case follows the latest insert, as in C.
    pub fn insert(&mut self, key: &[u8], data: T) -> Option<T> {
        let (found, h) = self.find_element(key);
        if let Some(e) = found {
            let el = self.el_mut(e);
            el.key = key.to_vec();
            return Some(std::mem::replace(&mut el.data, data));
        }
        let new = Elem {
            next: None,
            prev: None,
            key: key.to_vec(),
            h,
            data,
        };
        let idx = match self.free.pop() {
            Some(i) => {
                self.slots[i] = Some(new);
                i
            }
            None => {
                self.slots.push(Some(new));
                self.slots.len() - 1
            }
        };
        self.count += 1;
        if self.count >= 5 && self.count as usize > 2 * self.ht.len() {
            self.rehash(self.count as usize * 3);
        }
        let bucket = (!self.ht.is_empty()).then(|| h as usize % self.ht.len());
        self.insert_element(bucket, idx);
        None
    }

    /// `sqlite3HashInsert` with NULL data: remove `key`, returning its value.
    pub fn remove(&mut self, key: &[u8]) -> Option<T> {
        let e = self.find_element(key).0?;
        Some(self.remove_element(e))
    }

    /// Iterate in C's order (`sqliteHashFirst`/`sqliteHashNext`), giving
    /// each key as last inserted and its value.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &T)> {
        let mut cur = self.first;
        std::iter::from_fn(move || {
            let e = cur?;
            let el = self.el(e);
            cur = el.next;
            Some((el.key.as_slice(), &el.data))
        })
    }

    /// The keys in iteration order.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.iter().map(|(k, _)| k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive() {
        let mut h = Hash::new();
        assert_eq!(h.insert(b"Main", 1), None);
        assert_eq!(h.find(b"MAIN"), Some(&1));
        assert_eq!(h.insert(b"main", 2), Some(1));
        assert_eq!(h.keys().collect::<Vec<_>>(), vec![&b"main"[..]]);
        assert_eq!(h.remove(b"MaIn"), Some(2));
        assert!(h.is_empty());
        assert_eq!(h.find(b"main"), None);
    }

    #[test]
    fn many_entries_survive_rehash_and_removal() {
        let mut h = Hash::new();
        for i in 0..500 {
            h.insert(format!("name{i}").as_bytes(), i);
        }
        assert_eq!(h.len(), 500);
        for i in (0..500).step_by(3) {
            assert_eq!(h.remove(format!("NAME{i}").as_bytes()), Some(i));
        }
        for i in 0..500 {
            assert_eq!(
                h.find(format!("Name{i}").as_bytes()).copied(),
                (i % 3 != 0).then_some(i)
            );
        }
        assert_eq!(h.iter().count(), h.len());
    }
}
