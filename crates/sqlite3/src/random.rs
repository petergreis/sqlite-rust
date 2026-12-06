//! Pseudo-random number generator.
//!
//! Port of `random.c`: a ChaCha20 (RFC 7539) block function run in counter
//! mode.  `sqlite3_randomness()` draws from one shared generator, seeded on
//! first use with 44 bytes from the VFS's `xRandomness` method.
//!
//! Until the OS/VFS layer is ported, the shared generator is seeded from
//! `/dev/urandom` (on Unix), falling back to the clock and the standard
//! library's per-process hash keys.  [`Prng::from_seed`] gives a
//! deterministic generator for tests.

use std::sync::Mutex;

const CHACHA20_INIT: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

#[inline]
fn qr(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    x[a] = x[a].wrapping_add(x[b]);
    x[d] ^= x[a];
    x[d] = x[d].rotate_left(16);
    x[c] = x[c].wrapping_add(x[d]);
    x[b] ^= x[c];
    x[b] = x[b].rotate_left(12);
    x[a] = x[a].wrapping_add(x[b]);
    x[d] ^= x[a];
    x[d] = x[d].rotate_left(8);
    x[c] = x[c].wrapping_add(x[d]);
    x[b] ^= x[c];
    x[b] = x[b].rotate_left(7);
}

/// `chacha_block`: the RFC 7539 ChaCha20 block function.
pub fn chacha_block(input: &[u32; 16]) -> [u32; 16] {
    let mut x = *input;
    for _ in 0..10 {
        qr(&mut x, 0, 4, 8, 12);
        qr(&mut x, 1, 5, 9, 13);
        qr(&mut x, 2, 6, 10, 14);
        qr(&mut x, 3, 7, 11, 15);
        qr(&mut x, 0, 5, 10, 15);
        qr(&mut x, 1, 6, 11, 12);
        qr(&mut x, 2, 7, 8, 13);
        qr(&mut x, 3, 4, 9, 14);
    }
    let mut out = [0u32; 16];
    for i in 0..16 {
        out[i] = x[i].wrapping_add(input[i]);
    }
    out
}

/// The generator state (`struct sqlite3PrngType`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prng {
    s: [u32; 16],
    out: [u8; 64],
    n: usize,
}

impl Prng {
    /// A generator seeded from 44 bytes, as `sqlite3_randomness()` seeds
    /// itself from `xRandomness`.
    pub fn from_seed(seed: &[u8; 44]) -> Self {
        let mut s = [0u32; 16];
        s[..4].copy_from_slice(&CHACHA20_INIT);
        for (k, chunk) in seed.chunks_exact(4).enumerate() {
            s[4 + k] = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        s[15] = s[12];
        s[12] = 0;
        Prng {
            s,
            out: [0; 64],
            n: 0,
        }
    }

    /// Fill `buf` with random bytes.  Bytes are taken from the end of each
    /// 64-byte block, as in C, so output matches the C library for the
    /// same seed.
    pub fn fill(&mut self, buf: &mut [u8]) {
        let mut buf = buf;
        loop {
            let n_req = buf.len();
            if n_req <= self.n {
                buf.copy_from_slice(&self.out[self.n - n_req..self.n]);
                self.n -= n_req;
                return;
            }
            if self.n > 0 {
                let (head, tail) = buf.split_at_mut(self.n);
                head.copy_from_slice(&self.out[..self.n]);
                buf = tail;
            }
            self.s[12] = self.s[12].wrapping_add(1);
            let block = chacha_block(&self.s);
            for (k, w) in block.iter().enumerate() {
                self.out[4 * k..4 * k + 4].copy_from_slice(&w.to_ne_bytes());
            }
            self.n = 64;
        }
    }

    /// A random `u32`.
    pub fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill(&mut b);
        u32::from_ne_bytes(b)
    }

    /// A random `i64`.
    pub fn next_i64(&mut self) -> i64 {
        let mut b = [0u8; 8];
        self.fill(&mut b);
        i64::from_ne_bytes(b)
    }
}

/// Shared state: the live generator and the copy kept by
/// `sqlite3PrngSaveState`.
struct Global {
    live: Option<Prng>,
    saved: Option<Prng>,
}

static GLOBAL: Mutex<Global> = Mutex::new(Global {
    live: None,
    saved: None,
});

fn os_seed() -> [u8; 44] {
    let mut seed = [0u8; 44];
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut seed).is_ok() {
                return seed;
            }
        }
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for (k, chunk) in seed.chunks_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(now);
        h.write_usize(k);
        let v = h.finish().to_ne_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    seed
}

/// `sqlite3_randomness`: fill `buf` from the shared generator.  An empty
/// `buf` resets the generator so it is seeded again on next use.
pub fn randomness(buf: &mut [u8]) {
    let mut g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if buf.is_empty() {
        g.live = None;
        return;
    }
    g.live
        .get_or_insert_with(|| Prng::from_seed(&os_seed()))
        .fill(buf);
}

/// `sqlite3PrngSaveState`
pub fn save_state() {
    let mut g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.saved = g.live.clone();
}

/// `sqlite3PrngRestoreState`
pub fn restore_state() {
    let mut g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.live = g.saved.clone();
}

/// Seed the shared generator with known bytes (for tests).
pub fn seed_global(seed: &[u8; 44]) {
    let mut g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.live = Some(Prng::from_seed(seed));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7539 section 2.3.2 test vector.
    #[test]
    fn rfc7539_block() {
        let input: [u32; 16] = [
            0x61707865, 0x3320646e, 0x79622d32, 0x6b206574, 0x03020100, 0x07060504, 0x0b0a0908,
            0x0f0e0d0c, 0x13121110, 0x17161514, 0x1b1a1918, 0x1f1e1d1c, 0x00000001, 0x09000000,
            0x4a000000, 0x00000000,
        ];
        let expect: [u32; 16] = [
            0xe4e7f110, 0x15593bd1, 0x1fdd0f50, 0xc47120a3, 0xc7f4d1c7, 0x0368c033, 0x9aaa2204,
            0x4e6cd4c3, 0x466482d2, 0x09aa9f07, 0x05d7c214, 0xa2028bd9, 0xd19c12b5, 0xb94e16de,
            0xe883d0cb, 0x4e3c50a2,
        ];
        assert_eq!(chacha_block(&input), expect);
    }

    #[test]
    fn split_reads_equal_one_read() {
        let seed = [7u8; 44];
        let mut a = Prng::from_seed(&seed);
        let mut b = Prng::from_seed(&seed);
        let mut big = [0u8; 100];
        a.fill(&mut big);
        let mut parts = Vec::new();
        for n in [1usize, 10, 53, 36] {
            let mut x = vec![0u8; n];
            b.fill(&mut x);
            parts.push(x);
        }
        // Not byte-identical (C hands out each block from its end), but both
        // consume the same blocks.
        assert_eq!(a.s, b.s);
        assert_eq!(a.n, b.n);
        assert_ne!(big, [0u8; 100]);
    }

    #[test]
    fn global_save_restore() {
        seed_global(&[1u8; 44]);
        save_state();
        let mut x = [0u8; 16];
        randomness(&mut x);
        restore_state();
        let mut y = [0u8; 16];
        randomness(&mut y);
        assert_eq!(x, y);
    }
}
