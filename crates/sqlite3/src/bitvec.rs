//! A fixed-size set of page numbers.
//!
//! Port of `bitvec.c`.  The pager uses a `Bitvec` to record which pages of
//! the database have been written to the journal in the current transaction.
//! Bits are numbered from 1.  The set is usually small and sparse, but can
//! hold every page of a very large file, so it switches between three
//! layouts, as in C:
//!
//! * a plain bitmap, when the size is at most [`BITVEC_NBIT`];
//! * an open-addressed hash table of up to [`BITVEC_MXHASH`] values;
//! * a tree of sub-bitvecs, each covering `divisor` consecutive values.
//!
//! The constants keep the values C has on 64-bit platforms (a 512-byte
//! node), so the layout changes at the same points.  Allocation failure
//! aborts in Rust, so there is no `SQLITE_NOMEM` path.

/// Size of one node in bytes (`BITVEC_SZ`).
pub const BITVEC_SZ: usize = 512;
/// Bytes available for the node's payload (`BITVEC_USIZE`, 64-bit value).
pub const BITVEC_USIZE: usize = ((BITVEC_SZ - 3 * 4) / 8) * 8;
/// Bytes in the bitmap layout (`BITVEC_NELEM`).
pub const BITVEC_NELEM: usize = BITVEC_USIZE;
/// Bits in the bitmap layout (`BITVEC_NBIT`).
pub const BITVEC_NBIT: u32 = (BITVEC_NELEM * 8) as u32;
/// Slots in the hash layout (`BITVEC_NINT`).
pub const BITVEC_NINT: u32 = (BITVEC_USIZE / 4) as u32;
/// Most values held in the hash layout before it is split (`BITVEC_MXHASH`).
pub const BITVEC_MXHASH: u32 = BITVEC_NINT / 2;
/// Children of a tree node (`BITVEC_NPTR`).
pub const BITVEC_NPTR: u32 = (BITVEC_USIZE / 8) as u32;

#[inline]
fn bitvec_hash(x: u32) -> u32 {
    x % BITVEC_NINT
}

#[derive(Debug, Clone)]
enum Repr {
    Bitmap(Box<[u8; BITVEC_NELEM]>),
    Hash {
        n_set: u32,
        table: Box<[u32; BITVEC_NINT as usize]>,
    },
    Tree {
        divisor: u32,
        subs: Vec<Option<Box<Bitvec>>>,
    },
}

/// A set of integers in `1..=size` (`Bitvec`).
#[derive(Debug, Clone)]
pub struct Bitvec {
    size: u32,
    repr: Repr,
}

impl Bitvec {
    /// `sqlite3BitvecCreate`: an empty set for values `1..=size`.
    pub fn new(size: u32) -> Self {
        let repr = if size <= BITVEC_NBIT {
            Repr::Bitmap(Box::new([0; BITVEC_NELEM]))
        } else {
            Repr::Hash {
                n_set: 0,
                table: Box::new([0; BITVEC_NINT as usize]),
            }
        };
        Bitvec { size, repr }
    }

    /// `sqlite3BitvecSize`
    pub fn size(&self) -> u32 {
        self.size
    }

    /// `sqlite3BitvecTest`: is `i` in the set?  Out-of-range values (including
    /// 0) are never in the set.
    pub fn test(&self, i: u32) -> bool {
        let Some(mut i) = i.checked_sub(1) else {
            return false;
        };
        if i >= self.size {
            return false;
        }
        let mut p = self;
        loop {
            match &p.repr {
                Repr::Tree { divisor, subs } => {
                    let bin = (i / divisor) as usize;
                    i %= divisor;
                    match &subs[bin] {
                        Some(sub) => p = sub,
                        None => return false,
                    }
                }
                Repr::Bitmap(bits) => {
                    return bits[(i / 8) as usize] & (1 << (i & 7)) != 0;
                }
                Repr::Hash { table, .. } => {
                    let mut h = bitvec_hash(i);
                    let target = i + 1;
                    while table[h as usize] != 0 {
                        if table[h as usize] == target {
                            return true;
                        }
                        h = (h + 1) % BITVEC_NINT;
                    }
                    return false;
                }
            }
        }
    }

    /// `sqlite3BitvecSet`: add `i` to the set.
    ///
    /// # Panics
    /// In debug builds, if `i` is 0 or greater than [`Bitvec::size`].
    pub fn set(&mut self, i: u32) {
        debug_assert!(
            i > 0 && i <= self.size,
            "bit {i} out of range 1..={}",
            self.size
        );
        self.set0(i - 1);
    }

    /// Set zero-based value `i`, descending through tree nodes and creating
    /// children as needed.
    fn set0(&mut self, i: u32) {
        if let Repr::Tree { divisor, subs } = &mut self.repr {
            let d = *divisor;
            let bin = (i / d) as usize;
            subs[bin]
                .get_or_insert_with(|| Box::new(Bitvec::new(d)))
                .set0(i % d);
        } else {
            self.set_leaf(i);
        }
    }

    /// Set zero-based value `i` in a bitmap or hash node.
    fn set_leaf(&mut self, i: u32) {
        let size = self.size;
        match &mut self.repr {
            Repr::Bitmap(bits) => {
                bits[(i / 8) as usize] |= 1 << (i & 7);
            }
            Repr::Hash { n_set, table } => {
                let mut h = bitvec_hash(i);
                let v = i + 1;
                let need_rehash;
                if table[h as usize] == 0 {
                    // No collision: add it unless that would fill the table.
                    need_rehash = *n_set >= BITVEC_NINT - 1;
                } else {
                    // Collision: is it already present?  Find a free slot.
                    loop {
                        if table[h as usize] == v {
                            return;
                        }
                        h += 1;
                        if h >= BITVEC_NINT {
                            h = 0;
                        }
                        if table[h as usize] == 0 {
                            break;
                        }
                    }
                    need_rehash = true;
                }
                if need_rehash && *n_set >= BITVEC_MXHASH {
                    // Too full: turn this node into a tree and re-insert.
                    let old: Vec<u32> = table.iter().copied().filter(|&x| x != 0).collect();
                    let mut divisor = size / BITVEC_NPTR;
                    if size % BITVEC_NPTR != 0 {
                        divisor += 1;
                    }
                    if divisor < BITVEC_NBIT {
                        divisor = BITVEC_NBIT;
                    }
                    self.repr = Repr::Tree {
                        divisor,
                        subs: vec![None; BITVEC_NPTR as usize],
                    };
                    self.set(v);
                    for x in old {
                        self.set(x);
                    }
                    return;
                }
                *n_set += 1;
                table[h as usize] = v;
            }
            Repr::Tree { .. } => unreachable!("set_leaf on a tree node"),
        }
    }

    /// `sqlite3BitvecClear`: remove `i` from the set.  Values that are out of
    /// range or not present are ignored.
    pub fn clear(&mut self, i: u32) {
        if let Some(i) = i.checked_sub(1) {
            self.clear0(i);
        }
    }

    fn clear0(&mut self, i: u32) {
        match &mut self.repr {
            Repr::Tree { divisor, subs } => {
                let d = *divisor;
                if let Some(Some(sub)) = subs.get_mut((i / d) as usize) {
                    sub.clear0(i % d);
                }
            }
            Repr::Bitmap(bits) => {
                if let Some(b) = bits.get_mut((i / 8) as usize) {
                    *b &= !(1u8 << (i & 7));
                }
            }
            Repr::Hash { n_set, table } => {
                // Rebuild the hash table without the value.
                let old = std::mem::replace(table, Box::new([0; BITVEC_NINT as usize]));
                *n_set = 0;
                for &x in old.iter() {
                    if x != 0 && x != i + 1 {
                        let mut h = bitvec_hash(x - 1);
                        *n_set += 1;
                        while table[h as usize] != 0 {
                            h += 1;
                            if h >= BITVEC_NINT {
                                h = 0;
                            }
                        }
                        table[h as usize] = x;
                    }
                }
            }
        }
    }

    /// `sqlite3ShowBitvec` (debug output): a description of the layout.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        self.describe_into(&mut out, 0, 0);
        out
    }

    fn describe_into(&self, out: &mut String, indent: usize, base: u32) {
        use std::fmt::Write;
        let pad = " ".repeat(indent);
        match &self.repr {
            Repr::Bitmap(_) => {
                let _ = writeln!(out, "Bitvec iSize={} bitmap", self.size);
                let _ = write!(out, "{pad}   bits:");
                for i in 1..=BITVEC_NBIT {
                    if self.test(i) {
                        let _ = write!(out, " {}", base + i);
                    }
                }
                out.push('\n');
            }
            Repr::Hash { n_set, table } => {
                let _ = writeln!(
                    out,
                    "Bitvec iSize={} hash with {} entries",
                    self.size, n_set
                );
                let _ = write!(out, "{pad}   bits:");
                for &x in table.iter().filter(|&&x| x != 0) {
                    let _ = write!(out, " {}", base + x);
                }
                out.push('\n');
            }
            Repr::Tree { divisor, subs } => {
                let _ = writeln!(
                    out,
                    "Bitvec iSize={} sub-bitvec with iDivisor={}",
                    self.size, divisor
                );
                for (k, sub) in subs.iter().enumerate() {
                    if let Some(sub) = sub {
                        let _ = write!(out, "{pad}   apSub[{k}]=");
                        sub.describe_into(out, indent + 4, base + k as u32 * divisor);
                    }
                }
            }
        }
    }
}

/// Test helper `sqlite3BitvecBuiltinTest`: run a small program against a
/// `Bitvec` and a plain bit array and check that they agree.
///
/// The program is a list of integers.  Each instruction is an opcode
/// followed by its operands:
///
/// * `0` — halt.
/// * `1 N X Y` — N times: set bit X, then X += Y.
/// * `2 N X Y` — N times: clear bit X, then X += Y.
/// * `3 N` — N times: set a random bit.
/// * `4 N` — N times: clear a random bit.
/// * `5 N X Y` — like 1 but only on the reference array, to force a
///   mismatch and check that the test notices.
/// * `6`, `7` and higher — ignored (debug output in C).
///
/// Bits are taken modulo `sz`.  The program is modified in place, as in C.
/// If `sz <= 0` the set has size `2*(-sz)` and nothing is compared.
///
/// Returns 0 if both agree, otherwise the first bit that differs (or a
/// non-zero sum if the out-of-range checks fail).  `random` supplies the
/// random values for opcodes 3 and 4.
pub fn builtin_test(sz: i32, ops: &mut [i32], mut random: impl FnMut() -> u32) -> i32 {
    let (mut bitvec, mut reference) = if sz <= 0 {
        (Bitvec::new(2 * sz.unsigned_abs()), None)
    } else {
        let n = (sz as usize).div_ceil(8) + 1;
        (Bitvec::new(sz as u32), Some(vec![0u8; n]))
    };
    // C computes (i & 0x7fffffff) % sz; for negative sz that is % |sz|.
    let modulus = sz.unsigned_abs().max(1);
    let mut pc = 0usize;
    loop {
        let op = ops[pc];
        if op == 0 {
            break;
        }
        if op >= 6 {
            pc += 1;
            continue;
        }
        let (mut nx, mut i) = match op {
            1 | 2 | 5 => {
                let i = (ops[pc + 2] - 1) as u32;
                ops[pc + 2] += ops[pc + 3];
                (4, i)
            }
            _ => (2, random()),
        };
        ops[pc + 1] -= 1;
        if ops[pc + 1] > 0 {
            nx = 0;
        }
        pc += nx;
        i = (i & 0x7fff_ffff) % modulus;
        let bit = i + 1;
        if op & 1 != 0 {
            if let Some(v) = reference.as_mut() {
                v[(bit >> 3) as usize] |= 1 << (bit & 7);
            }
            if op != 5 {
                bitvec.set(bit);
            }
        } else {
            if let Some(v) = reference.as_mut() {
                v[(bit >> 3) as usize] &= !(1u8 << (bit & 7));
            }
            bitvec.clear(bit);
        }
    }
    let Some(v) = reference else { return 0 };
    let sz_u = sz as u32;
    let mut rc =
        i32::from(bitvec.test(sz_u + 1)) + i32::from(bitvec.test(0)) + (bitvec.size() as i32 - sz);
    for k in 1..=sz_u {
        let in_ref = v[(k >> 3) as usize] & (1 << (k & 7)) != 0;
        if in_ref != bitvec.test(k) {
            rc = k as i32;
            break;
        }
    }
    rc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_64bit_c() {
        assert_eq!(BITVEC_USIZE, 496);
        assert_eq!(BITVEC_NBIT, 3968);
        assert_eq!(BITVEC_NINT, 124);
        assert_eq!(BITVEC_MXHASH, 62);
        assert_eq!(BITVEC_NPTR, 62);
    }

    #[test]
    fn set_test_clear_each_layout() {
        for &size in &[100u32, 5000, 1_000_000] {
            let mut b = Bitvec::new(size);
            let vals: Vec<u32> = (1..=size).step_by((size / 300).max(1) as usize).collect();
            for &v in &vals {
                b.set(v);
            }
            for &v in &vals {
                assert!(b.test(v), "size {size} bit {v}");
            }
            assert!(!b.test(0));
            assert!(!b.test(size + 1));
            for &v in vals.iter().step_by(2) {
                b.clear(v);
            }
            for (k, &v) in vals.iter().enumerate() {
                assert_eq!(b.test(v), k % 2 == 1, "size {size} bit {v}");
            }
        }
    }
}
