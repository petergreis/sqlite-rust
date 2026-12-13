//! The MD5 checksums of testfixture (`src/test_md5.c`), the twin of
//! `tools/tcltest/md5.c`: the `md5` and `md5file` requests (the TCL
//! commands `md5`, `md5-10x8`, `md5file`, `md5file-10x8`) and the
//! `md5sum()` aggregate.  As in C, the state is used as it is: an
//! `md5sum()` of no rows digests from an all-zero state.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `MD5Context`
#[derive(Debug, Clone)]
struct Md5 {
    is_init: bool,
    buf: [u32; 4],
    bits: [u32; 2],
    input: [u8; 64],
}

impl Default for Md5 {
    fn default() -> Md5 {
        Md5 {
            is_init: false,
            buf: [0; 4],
            bits: [0; 2],
            input: [0; 64],
        }
    }
}

fn words(b: &[u8; 64]) -> [u32; 16] {
    let mut w = [0u32; 16];
    for (i, x) in w.iter_mut().enumerate() {
        *x = u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    }
    w
}

/// `MD5Transform`
fn transform(buf: &mut [u32; 4], x: &[u32; 16]) {
    const S: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];
    let [mut a, mut b, mut c, mut d] = *buf;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => (d ^ (b & (c ^ d)), i),
            1 => (c ^ (d & (b ^ c)), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let s = S[i / 16][i % 4];
        let t = a.wrapping_add(f).wrapping_add(x[g].wrapping_add(K[i]));
        let n = b.wrapping_add(t.rotate_left(s));
        a = d;
        d = c;
        c = b;
        b = n;
    }
    buf[0] = buf[0].wrapping_add(a);
    buf[1] = buf[1].wrapping_add(b);
    buf[2] = buf[2].wrapping_add(c);
    buf[3] = buf[3].wrapping_add(d);
}

impl Md5 {
    /// `MD5Init`
    fn init(&mut self) {
        self.is_init = true;
        self.buf = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        self.bits = [0, 0];
    }

    /// `MD5Update`
    fn update(&mut self, mut data: &[u8]) {
        let len = data.len() as u32;
        let t = self.bits[0];
        self.bits[0] = t.wrapping_add(len << 3);
        if self.bits[0] < t {
            self.bits[1] = self.bits[1].wrapping_add(1);
        }
        self.bits[1] = self.bits[1].wrapping_add(len >> 29);
        let t = ((t >> 3) & 0x3f) as usize;
        if t != 0 {
            let room = 64 - t;
            if data.len() < room {
                self.input[t..t + data.len()].copy_from_slice(data);
                return;
            }
            self.input[t..].copy_from_slice(&data[..room]);
            transform(&mut self.buf, &words(&self.input));
            data = &data[room..];
        }
        while data.len() >= 64 {
            self.input.copy_from_slice(&data[..64]);
            transform(&mut self.buf, &words(&self.input));
            data = &data[64..];
        }
        self.input[..data.len()].copy_from_slice(data);
    }

    /// `MD5Final`
    fn finish(&mut self) -> [u8; 16] {
        let count = ((self.bits[0] >> 3) & 0x3f) as usize;
        self.input[count] = 0x80;
        let pad = 64 - 1 - count;
        if pad < 8 {
            self.input[count + 1..].fill(0);
            transform(&mut self.buf, &words(&self.input));
            self.input[..56].fill(0);
        } else {
            self.input[count + 1..count + 1 + pad - 8].fill(0);
        }
        self.input[56..60].copy_from_slice(&self.bits[0].to_le_bytes());
        self.input[60..64].copy_from_slice(&self.bits[1].to_le_bytes());
        transform(&mut self.buf, &words(&self.input));
        let mut d = [0u8; 16];
        for (i, w) in self.buf.iter().enumerate() {
            d[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        d
    }
}

/// `MD5DigestToBase16` (`ten_by_eight` false) or `MD5DigestToBase10x8`.
fn digest_text(d: &[u8; 16], ten_by_eight: bool) -> String {
    if ten_by_eight {
        d.chunks(2)
            .map(|p| format!("{:05}", u32::from(p[0]) * 256 + u32::from(p[1])))
            .collect::<Vec<_>>()
            .join("-")
    } else {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The digest of `data`, as the `md5` command gives it.
pub(crate) fn md5(data: &[u8], ten_by_eight: bool) -> String {
    let mut c = Md5::default();
    c.init();
    c.update(data);
    digest_text(&c.finish(), ten_by_eight)
}

/// The digest of `amt` bytes of file `name` from `ofst`, as `md5file`
/// gives it, or `None` if the file cannot be opened.
pub(crate) fn md5file(name: &str, ofst: i64, amt: i64, ten_by_eight: bool) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(name).ok()?;
    let _ = f.seek(SeekFrom::Start(u64::try_from(ofst).unwrap_or(0)));
    let mut c = Md5::default();
    c.init();
    let mut amt = amt;
    let mut buf = vec![0u8; 10240];
    while amt > 0 {
        let want = (amt as usize).min(buf.len());
        let n = f.read(&mut buf[..want]).unwrap_or(0);
        if n == 0 {
            break;
        }
        c.update(&buf[..n]);
        amt -= n as i64;
    }
    Some(digest_text(&c.finish(), ten_by_eight))
}

/// `md5sum()`
struct Md5Sum;

impl AggregateFunction for Md5Sum {
    /// `md5step`
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        if args.is_empty() {
            return;
        }
        let texts: Vec<Option<Vec<u8>>> = args
            .iter_mut()
            .map(|a| {
                a.value_text(Encoding::Utf8).map(|z| {
                    // (strlen: up to the first NUL.)
                    let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
                    z[..n].to_vec()
                })
            })
            .collect();
        let p = ctx.aggregate_context::<Md5>();
        if !p.is_init {
            p.init();
        }
        for t in texts.iter().flatten() {
            p.update(t);
        }
    }

    /// `md5finalize`
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let d = ctx.aggregate_context::<Md5>().finish();
        ctx.result_text(digest_text(&d, false).as_bytes());
    }
}

/// `Md5_Register`
pub(crate) fn register(db: &mut Connection) {
    let _ = db.create_function(
        "md5sum",
        -1,
        1,
        FuncImpl::Aggregate(Arc::new(Md5Sum)),
        false,
    );
    sqlite3::sql::func::overload_function(db, "md5sum", -1);
}
