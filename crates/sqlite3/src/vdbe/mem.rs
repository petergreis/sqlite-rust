//! `Mem` (C's `sqlite3_value`): a register of the virtual machine, and
//! the value conversions of `vdbemem.c` plus affinity from `vdbe.c`.
//!
//! The type of a value is a set of `MEM_*` flag bits, exactly as in C,
//! because conversions depend on their combinations: a number turned into
//! text keeps its number bits (`MEM_Str|MEM_Int`), `MEM_IntReal` marks an
//! integer stored for a REAL column, and `MEM_Zero` a blob whose tail of
//! zeros is not materialised.  Memory ownership is Rust's: the bytes are
//! an owned buffer, so the `MEM_Dyn`, `MEM_Static` and `MEM_Ephem` bits
//! are kept only for code that tests them.

use crate::printf::{Arg, StrAccum};
use crate::utf::{self, Encoding};
use crate::util::num::{atof, atoi64, AtoiStatus};

/// `MEM_*` flag bits.
pub mod flags {
    /// `MEM_Undefined`
    pub const UNDEFINED: u16 = 0x0000;
    /// `MEM_Null`
    pub const NULL: u16 = 0x0001;
    /// `MEM_Str`
    pub const STR: u16 = 0x0002;
    /// `MEM_Int`
    pub const INT: u16 = 0x0004;
    /// `MEM_Real`
    pub const REAL: u16 = 0x0008;
    /// `MEM_Blob`
    pub const BLOB: u16 = 0x0010;
    /// `MEM_IntReal`: an integer that stands for a REAL value.
    pub const INT_REAL: u16 = 0x0020;
    /// `MEM_AffMask`
    pub const AFF_MASK: u16 = 0x003f;
    /// `MEM_FromBind`
    pub const FROM_BIND: u16 = 0x0040;
    /// `MEM_Cleared`
    pub const CLEARED: u16 = 0x0100;
    /// `MEM_Term`
    pub const TERM: u16 = 0x0200;
    /// `MEM_Zero`: `n_zero` zero bytes follow the blob.
    pub const ZERO: u16 = 0x0400;
    /// `MEM_Subtype`
    pub const SUBTYPE: u16 = 0x0800;
    /// `MEM_TypeMask`
    pub const TYPE_MASK: u16 = 0x0dbf;
    /// `MEM_Dyn`
    pub const DYN: u16 = 0x1000;
    /// `MEM_Static`
    pub const STATIC: u16 = 0x2000;
    /// `MEM_Ephem`
    pub const EPHEM: u16 = 0x4000;
    /// `MEM_Agg`
    pub const AGG: u16 = 0x8000;
}
use flags as mf;

/// Column affinities (`SQLITE_AFF_*`).
pub mod aff {
    /// `SQLITE_AFF_NONE`
    pub const NONE: u8 = 0x40;
    /// `SQLITE_AFF_BLOB`
    pub const BLOB: u8 = 0x41;
    /// `SQLITE_AFF_TEXT`
    pub const TEXT: u8 = 0x42;
    /// `SQLITE_AFF_NUMERIC`
    pub const NUMERIC: u8 = 0x43;
    /// `SQLITE_AFF_INTEGER`
    pub const INTEGER: u8 = 0x44;
    /// `SQLITE_AFF_REAL`
    pub const REAL: u8 = 0x45;
    /// `SQLITE_AFF_FLEXNUM`
    pub const FLEXNUM: u8 = 0x46;
}

/// Fundamental datatypes (`SQLITE_INTEGER` ...), as `sqlite3_value_type`
/// reports them.
pub mod datatype {
    /// `SQLITE_INTEGER`
    pub const INTEGER: i32 = 1;
    /// `SQLITE_FLOAT`
    pub const FLOAT: i32 = 2;
    /// `SQLITE_TEXT`
    pub const TEXT: i32 = 3;
    /// `SQLITE_BLOB`
    pub const BLOB: i32 = 4;
    /// `SQLITE_NULL`
    pub const NULL: i32 = 5;
}

/// `SQLITE_MAX_LENGTH`: the default limit on a string or blob.
pub const MAX_LENGTH: i64 = 1_000_000_000;

/// The number of significant digits when a real becomes text
/// (`db->nFpDigit`, 17 unless changed).
pub const DEFAULT_FP_DIGITS: i32 = 17;

thread_local! {
    /// `p->db->nFpDigit` for the values being converted: a Rust value has
    /// no connection, so the connection's setting is in force while one of
    /// its statements runs or its columns are read ([`with_fp_digits`]).
    static FP_DIGITS: std::cell::Cell<i32> = const { std::cell::Cell::new(DEFAULT_FP_DIGITS) };
}

/// Run `f` with values converting their REALs to text with `n` digits
/// (`SQLITE_DBCONFIG_FP_DIGITS`).
pub fn with_fp_digits<R>(n: i32, f: impl FnOnce() -> R) -> R {
    let old = FP_DIGITS.with(|c| c.replace(n));
    let r = f();
    FP_DIGITS.with(|c| c.set(old));
    r
}

/// `Mem`
#[derive(Debug, PartialEq)]
pub struct Mem {
    /// `flags`: the `MEM_*` bits.
    pub flags: u16,
    /// `u.i`
    pub i: i64,
    /// `u.r`
    pub r: f64,
    /// `u.nZero`
    pub n_zero: i32,
    /// `z` and `n`: text or blob bytes.
    pub z: Vec<u8>,
    /// `enc`: the encoding of text.
    pub enc: Encoding,
    /// `eSubtype`
    pub e_subtype: u8,
    /// An object a register holds (C: a blob or `MEM_Agg`/`MEM_Frame`
    /// value pointing at it, with a destructor).
    pub obj: Option<Box<MemObject>>,
}

/// An object held by a register.
#[derive(Debug, Clone)]
pub enum MemObject {
    /// `sqlite3VdbeMemSetRowSet`: the register is a `RowSet`.
    RowSet(crate::rowset::RowSet),
    /// `sqlite3VdbeFrameMemDel`'s blob: the registers of a trigger
    /// sub-program between its runs (see `vdbe::frame`).
    Frame(Vec<Mem>),
    /// `MEM_Agg`: an aggregate's state (`sqlite3_aggregate_context`).
    Agg(super::func::AggHolder),
    /// `sqlite3VdbeMemSetPointer`: a pointer value (`sqlite3_bind_pointer`,
    /// `sqlite3_result_pointer`).
    Pointer(PointerValue),
}

/// A pointer passed through SQL: a value of any type, tagged with a type
/// name that the reader must give to get it back
/// (`sqlite3_value_pointer`).
#[derive(Clone)]
pub struct PointerValue {
    /// `u.zPType`
    pub ptype: String,
    /// The object (`z`, released by `xDel` in C).
    pub value: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

impl std::fmt::Debug for PointerValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PointerValue({:?})", self.ptype)
    }
}

impl PartialEq for MemObject {
    /// Aggregate states are never equal (their types are opaque).
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (MemObject::RowSet(a), MemObject::RowSet(b)) => a == b,
            (MemObject::Frame(a), MemObject::Frame(b)) => a == b,
            (MemObject::Pointer(a), MemObject::Pointer(b)) => {
                a.ptype == b.ptype
                    && std::ptr::eq(
                        std::sync::Arc::as_ptr(&a.value) as *const u8,
                        std::sync::Arc::as_ptr(&b.value) as *const u8,
                    )
            }
            _ => false,
        }
    }
}

impl Default for Mem {
    fn default() -> Self {
        Mem::null()
    }
}

impl Clone for Mem {
    fn clone(&self) -> Self {
        Mem {
            flags: self.flags,
            i: self.i,
            r: self.r,
            n_zero: self.n_zero,
            z: self.z.clone(),
            enc: self.enc,
            e_subtype: self.e_subtype,
            obj: self.obj.clone(),
        }
    }

    /// A copy into `self`, reusing its buffer (C's registers keep their
    /// `zMalloc` across values).
    fn clone_from(&mut self, src: &Self) {
        self.flags = src.flags;
        self.i = src.i;
        self.r = src.r;
        self.n_zero = src.n_zero;
        self.z.clear();
        self.z.extend_from_slice(&src.z);
        self.enc = src.enc;
        self.e_subtype = src.e_subtype;
        self.obj.clone_from(&src.obj);
    }
}

/// `sqlite3RealToI64`: a double converted to an integer, saturating.
pub fn real_to_i64(r: f64) -> i64 {
    if r < -9_223_372_036_854_774_784.0 {
        return i64::MIN;
    }
    if r > 9_223_372_036_854_774_784.0 {
        return i64::MAX;
    }
    r as i64
}

/// `sqlite3RealSameAsInt`: `r1` is exactly the integer `i`, and small
/// enough that the integer is the better representation.
pub fn real_same_as_int(r1: f64, i: i64) -> bool {
    let r2 = i as f64;
    r1 == 0.0
        || (r1.to_bits() == r2.to_bits()
            && (-2_251_799_813_685_248..2_251_799_813_685_248).contains(&i))
}

/// `sqlite3IntFloatCompare`
pub fn int_float_compare(i: i64, r: f64) -> i32 {
    if r.is_nan() {
        return 1;
    }
    if r < -9_223_372_036_854_775_808.0 {
        return 1;
    }
    if r >= 9_223_372_036_854_775_808.0 {
        return -1;
    }
    let y = r as i64;
    if i < y {
        return -1;
    }
    if i > y {
        return 1;
    }
    let x = i as f64;
    if x < r {
        -1
    } else {
        i32::from(x > r)
    }
}

/// `memcmp`'s sign on the common prefix, then the length difference.
fn bytes_cmp(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    match a[..n].cmp(&b[..n]) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Equal => (a.len() as i64 - b.len() as i64).clamp(-1, 1) as i32,
    }
}

impl Mem {
    /// A NULL.
    pub fn null() -> Mem {
        Mem {
            flags: mf::NULL,
            i: 0,
            r: 0.0,
            n_zero: 0,
            z: Vec::new(),
            enc: Encoding::Utf8,
            e_subtype: 0,
            obj: None,
        }
    }

    /// Make `self` a NULL as [`Mem::null`] is, keeping its buffer for the
    /// next value.
    #[inline]
    pub fn reset(&mut self) {
        self.flags = mf::NULL;
        self.i = 0;
        self.r = 0.0;
        self.n_zero = 0;
        self.z.clear();
        self.enc = Encoding::Utf8;
        self.e_subtype = 0;
        if self.obj.is_some() {
            self.obj = None;
        }
    }

    /// A register as `sqlite3VdbeMakeReady` leaves it (`MEM_Undefined`).
    pub fn undefined() -> Mem {
        let mut m = Mem::null();
        m.flags = mf::UNDEFINED;
        m
    }

    /// `sqlite3VdbeMemSetInt64`
    pub fn from_int(v: i64) -> Mem {
        let mut m = Mem::null();
        m.set_int(v);
        m
    }

    /// `sqlite3VdbeMemSetDouble`: a NaN becomes NULL.
    pub fn from_real(v: f64) -> Mem {
        let mut m = Mem::null();
        m.set_double(v);
        m
    }

    /// Text in encoding `enc` (`sqlite3VdbeMemSetStr` with a length).  A
    /// byte-order mark at the start of UTF-16 text is honoured and
    /// removed.
    pub fn from_text(z: &[u8], enc: Encoding) -> Mem {
        let mut m = Mem::null();
        m.set_str(z, Some(enc));
        m
    }

    /// A blob (`sqlite3VdbeMemSetStr` with encoding 0).
    pub fn from_blob(z: &[u8]) -> Mem {
        let mut m = Mem::null();
        m.set_str(z, None);
        m
    }

    /// `sqlite3VdbeMemSetZeroBlob`
    pub fn zeroblob(n: i32) -> Mem {
        let mut m = Mem::null();
        m.set_zero_blob(n);
        m
    }

    /// `n`: the number of bytes of text or blob held.
    pub fn n(&self) -> usize {
        self.z.len()
    }

    /// `sqlite3VdbeMemSetNull`
    pub fn set_null(&mut self) {
        self.flags = mf::NULL;
        self.obj = None;
    }

    /// `sqlite3VdbeMemSetInt64`
    pub fn set_int(&mut self, v: i64) {
        self.i = v;
        self.flags = mf::INT;
    }

    /// `sqlite3VdbeMemSetDouble`
    pub fn set_double(&mut self, v: f64) {
        self.set_null();
        if !v.is_nan() {
            self.r = v;
            self.flags = mf::REAL;
        }
    }

    /// `sqlite3VdbeMemSetZeroBlob`
    pub fn set_zero_blob(&mut self, n: i32) {
        self.flags = mf::BLOB | mf::ZERO;
        self.z.clear();
        self.n_zero = n.max(0);
        self.enc = Encoding::Utf8;
    }

    /// `sqlite3VdbeMemSetStr`: text in `enc`, or a blob if `enc` is
    /// `None`.  (Lengths over the limit are the caller's to check, with
    /// [`too_big`](Self::too_big).)
    pub fn set_str(&mut self, z: &[u8], enc: Option<Encoding>) {
        self.z.clear();
        self.z.extend_from_slice(z);
        match enc {
            None => {
                self.flags = mf::BLOB;
                self.enc = Encoding::Utf8;
            }
            Some(e) => {
                self.flags = mf::STR;
                self.enc = e;
                if e != Encoding::Utf8 {
                    self.handle_bom();
                }
            }
        }
    }

    /// `sqlite3VdbeMemHandleBom`: drop a byte-order mark and take the byte
    /// order it gives.
    pub fn handle_bom(&mut self) {
        if self.z.len() > 1 {
            let b = (self.z[0], self.z[1]);
            let bom = match b {
                (0xfe, 0xff) => Some(Encoding::Utf16be),
                (0xff, 0xfe) => Some(Encoding::Utf16le),
                _ => None,
            };
            if let Some(e) = bom {
                self.z.drain(..2);
                self.flags &= !mf::TERM;
                self.enc = e;
            }
        }
    }

    /// `sqlite3VdbeMemTooBig`
    pub fn too_big(&self, limit: i64) -> bool {
        if self.flags & (mf::STR | mf::BLOB) != 0 {
            let mut n = self.z.len() as i64;
            if self.flags & mf::ZERO != 0 {
                n += i64::from(self.n_zero);
            }
            return n > limit;
        }
        false
    }

    /// `sqlite3_value_nochange`: an argument of a virtual table's
    /// `xUpdate` for a column the UPDATE does not change.
    pub fn nochange(&self) -> bool {
        self.flags & (flags::NULL | flags::ZERO) == (flags::NULL | flags::ZERO)
    }

    /// `sqlite3_value_type`
    pub fn value_type(&self) -> i32 {
        // aType[] in vdbeapi.c, indexed by flags & MEM_AffMask.
        const A: [u8; 64] = [
            4, 5, 3, 5, 1, 5, 1, 5, 2, 5, 2, 5, 1, 5, 1, 5, 4, 5, 3, 5, 1, 5, 1, 5, 2, 5, 2, 5, 1,
            5, 1, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 4, 5, 3, 5, 2, 5, 2, 5, 2, 5,
            2, 5, 2, 5, 2, 5,
        ];
        i32::from(A[(self.flags & mf::AFF_MASK) as usize])
    }

    /// `sqlite3VdbeMemExpandBlob`: write out the zeros of a `MEM_Zero`
    /// blob.
    pub fn expand_blob(&mut self) {
        if self.flags & mf::ZERO != 0 {
            let n = self.z.len() + self.n_zero.max(0) as usize;
            self.z.resize(n, 0);
            self.flags &= !(mf::ZERO | mf::TERM);
        }
    }

    /// `sqlite3VdbeChangeEncoding`
    pub fn change_encoding(&mut self, desired: Encoding) {
        if self.flags & mf::STR == 0 {
            self.enc = desired;
            return;
        }
        if self.enc == desired {
            return;
        }
        self.translate(desired);
    }

    /// `sqlite3VdbeMemTranslate`
    pub fn translate(&mut self, desired: Encoding) {
        self.z = utf::translate(&self.z, self.enc, desired);
        self.enc = desired;
        self.flags |= mf::TERM;
    }

    /// `vdbeMemRenderNum`: the text of a number (`MEM_Int`, `MEM_IntReal`
    /// with ".0", or a real with `%!.*g`).
    pub fn render_num(&self, fp_digits: i32) -> Vec<u8> {
        if self.flags & (mf::INT | mf::INT_REAL) != 0 {
            let mut s = self.i.to_string().into_bytes();
            if self.flags & mf::INT_REAL != 0 {
                s.extend_from_slice(b".0");
            }
            s
        } else {
            let mut acc = StrAccum::fixed(32);
            acc.appendf(
                b"%!.*g",
                &[Arg::Int(i64::from(fp_digits)), Arg::Double(self.r)],
            );
            acc.as_bytes().to_vec()
        }
    }

    /// `sqlite3VdbeMemStringify`: give a number its text form in `enc`.
    /// With `force` the number bits are dropped.
    pub fn stringify(&mut self, enc: Encoding, force: bool) {
        self.stringify_digits(enc, force, FP_DIGITS.with(std::cell::Cell::get));
    }

    /// [`stringify`](Self::stringify) with `db->nFpDigit` digits.
    pub fn stringify_digits(&mut self, enc: Encoding, force: bool, fp_digits: i32) {
        self.z = self.render_num(fp_digits);
        self.flags &= mf::NULL | mf::INT | mf::REAL | mf::INT_REAL;
        self.enc = Encoding::Utf8;
        self.flags |= mf::STR | mf::TERM;
        if force {
            self.flags &= !(mf::INT | mf::REAL | mf::INT_REAL);
        }
        self.change_encoding(enc);
    }

    /// `sqlite3VdbeIntValue`
    pub fn int_value(&self) -> i64 {
        let f = self.flags;
        if f & (mf::INT | mf::INT_REAL) != 0 {
            self.i
        } else if f & mf::REAL != 0 {
            real_to_i64(self.r)
        } else if f & (mf::STR | mf::BLOB) != 0 {
            atoi64(&self.z, self.enc).0
        } else {
            0
        }
    }

    /// `sqlite3MemRealValueRC`: the text or blob read as a number, with
    /// `sqlite3AtoF`'s result code.
    pub fn real_value_rc(&self) -> (f64, i32) {
        if self.z.is_empty() {
            return (0.0, 0);
        }
        if self.enc == Encoding::Utf8 {
            let a = atof(&self.z);
            return (a.value, a.rc);
        }
        // UTF-16: keep the low bytes up to the first character that is
        // not ASCII-range.
        let n = self.z.len() & !1;
        let mut copy = Vec::with_capacity(n / 2);
        let mut i = 0;
        let le = self.enc == Encoding::Utf16le;
        while i + 1 < n {
            let (lo, hi) = if le {
                (self.z[i], self.z[i + 1])
            } else {
                (self.z[i + 1], self.z[i])
            };
            if hi != 0 {
                // C copies the low byte and then overwrites it with the
                // terminator: the character is not part of the number.
                break;
            }
            copy.push(lo);
            i += 2;
        }
        let a = atof(&copy);
        let rc = if i < n { -100 } else { a.rc };
        (a.value, rc)
    }

    /// `sqlite3VdbeRealValue`
    pub fn real_value(&self) -> f64 {
        if self.flags & mf::REAL != 0 {
            self.r
        } else if self.flags & (mf::INT | mf::INT_REAL) != 0 {
            self.i as f64
        } else if self.flags & (mf::STR | mf::BLOB) != 0 {
            self.real_value_rc().0
        } else {
            0.0
        }
    }

    /// `sqlite3VdbeBooleanValue`
    pub fn boolean_value(&self, if_null: bool) -> bool {
        if self.flags & (mf::INT | mf::INT_REAL) != 0 {
            return self.i != 0;
        }
        if self.flags & mf::NULL != 0 {
            return if_null;
        }
        self.real_value() != 0.0
    }

    /// `sqlite3VdbeBooleanValue` with C's integer `ifNull`: 1 or 0 for a
    /// value, `if_null` for NULL (`OP_And` and `OP_Or` pass 2).
    pub fn boolean_value_or(&self, if_null: i32) -> i32 {
        if self.flags & mf::NULL != 0 && self.flags & (mf::INT | mf::INT_REAL) == 0 {
            return if_null;
        }
        i32::from(self.boolean_value(false))
    }

    /// `MemSetTypeFlag`: replace the type bits (and `MEM_Zero`) with `f`,
    /// keeping the others.
    pub fn set_type_flag(&mut self, f: u16) {
        self.flags = (self.flags & !(mf::TYPE_MASK | mf::ZERO)) | f;
    }

    /// `sqlite3VdbeIntegerAffinity`: a real that is exactly an integer
    /// becomes that integer.
    pub fn integer_affinity(&mut self) {
        if self.flags & mf::INT_REAL != 0 {
            self.set_type_flag(mf::INT);
        } else {
            let ix = real_to_i64(self.r);
            if self.r == ix as f64 && ix > i64::MIN && ix < i64::MAX {
                self.i = ix;
                self.set_type_flag(mf::INT);
            }
        }
    }

    /// `sqlite3VdbeMemIntegerify`
    pub fn integerify(&mut self) {
        self.i = self.int_value();
        self.set_type_flag(mf::INT);
    }

    /// `sqlite3VdbeMemRealify`
    pub fn realify(&mut self) {
        self.r = self.real_value();
        self.set_type_flag(mf::REAL);
    }

    /// `sqlite3VdbeMemNumerify`: text or blob becomes an integer if it is
    /// one, else a real.
    pub fn numerify(&mut self) {
        if self.flags & (mf::INT | mf::REAL | mf::INT_REAL | mf::NULL) == 0 {
            let (r, rc) = self.real_value_rc();
            self.r = r;
            let mut ix = 0;
            let as_int = rc & 2 == 0 && {
                let (v, st) = atoi64(&self.z, self.enc);
                ix = v;
                st.code() < 2
            };
            if as_int || {
                ix = real_to_i64(self.r);
                real_same_as_int(self.r, ix)
            } {
                self.i = ix;
                self.set_type_flag(mf::INT);
            } else {
                self.set_type_flag(mf::REAL);
            }
        }
        self.flags &= !(mf::STR | mf::BLOB | mf::ZERO);
    }

    /// `sqlite3VdbeMemCast`: `CAST(x AS type)`.
    pub fn cast(&mut self, affinity: u8, enc: Encoding) {
        if self.flags & mf::NULL != 0 {
            return;
        }
        match affinity {
            aff::BLOB => {
                if self.flags & mf::BLOB == 0 {
                    self.apply_affinity(aff::TEXT, enc);
                    if self.flags & mf::STR != 0 {
                        self.set_type_flag(mf::BLOB);
                    }
                } else {
                    self.flags &= !(mf::TYPE_MASK & !mf::BLOB);
                }
            }
            aff::NUMERIC => self.numerify(),
            aff::INTEGER => self.integerify(),
            aff::REAL => self.realify(),
            _ => {
                self.flags |= (self.flags & mf::BLOB) >> 3;
                self.apply_affinity(aff::TEXT, enc);
                self.flags &= !(mf::INT | mf::REAL | mf::INT_REAL | mf::BLOB | mf::ZERO);
                if enc != Encoding::Utf8 {
                    let n = self.z.len() & !1;
                    self.z.truncate(n);
                }
                self.change_encoding(enc);
            }
        }
    }

    /// `alsoAnInt`
    fn also_an_int(&self, r: f64) -> Option<i64> {
        let iv = real_to_i64(r);
        if real_same_as_int(r, iv) {
            return Some(iv);
        }
        let (v, st) = atoi64(&self.z, self.enc);
        (st == AtoiStatus::Ok).then_some(v)
    }

    /// `applyNumericAffinity`: text that looks like a number becomes one.
    pub fn apply_numeric_affinity(&mut self, try_for_int: bool) {
        let (r, rc) = self.real_value_rc();
        if rc <= 0 {
            return;
        }
        if rc & 2 == 0 {
            if let Some(i) = self.also_an_int(r) {
                self.i = i;
                self.flags |= mf::INT;
                self.flags &= !mf::STR;
                return;
            }
        }
        self.r = r;
        self.flags |= mf::REAL;
        if try_for_int {
            self.integer_affinity();
        }
        self.flags &= !mf::STR;
    }

    /// `applyAffinity` / `sqlite3ValueApplyAffinity`
    pub fn apply_affinity(&mut self, affinity: u8, enc: Encoding) {
        if affinity >= aff::NUMERIC {
            if self.flags & mf::INT == 0 {
                if self.flags & (mf::REAL | mf::INT_REAL) == 0 {
                    if self.flags & mf::STR != 0 {
                        self.apply_numeric_affinity(true);
                    }
                } else if affinity <= aff::REAL {
                    self.integer_affinity();
                }
            }
        } else if affinity == aff::TEXT {
            if self.flags & mf::STR == 0 && self.flags & (mf::REAL | mf::INT | mf::INT_REAL) != 0 {
                self.stringify(enc, true);
            }
            self.flags &= !(mf::REAL | mf::INT | mf::INT_REAL);
        }
    }

    /// `numericType` / `computeNumericType`: the numeric type the value
    /// would have (`MEM_Int` or `MEM_Real`), caching the number.
    pub fn numeric_type(&mut self) -> u16 {
        if self.flags & (mf::INT | mf::REAL | mf::INT_REAL | mf::NULL) != 0 {
            return self.flags & (mf::INT | mf::REAL | mf::INT_REAL | mf::NULL);
        }
        self.expand_blob();
        let (r, rc) = self.real_value_rc();
        self.r = r;
        let (ix, st) = atoi64(&self.z, self.enc);
        if rc <= 0 {
            if rc & 2 == 0 && st.code() <= 1 {
                self.i = ix;
                return mf::INT;
            }
            return mf::REAL;
        } else if rc & 2 == 0 && st == AtoiStatus::Ok {
            self.i = ix;
            return mf::INT;
        }
        mf::REAL
    }

    /// `sqlite3_value_numeric_type`
    pub fn value_numeric_type(&mut self) -> i32 {
        if self.value_type() == datatype::TEXT {
            self.apply_numeric_affinity(false);
        }
        self.value_type()
    }

    /// `sqlite3ValueText`: the value as text in `enc` (converting it in
    /// place), or `None` for NULL.
    pub fn value_text(&mut self, enc: Encoding) -> Option<&[u8]> {
        if self.flags & mf::NULL != 0 {
            return None;
        }
        if self.flags & (mf::STR | mf::TERM) == (mf::STR | mf::TERM) && self.enc == enc {
            return Some(&self.z);
        }
        if self.flags & (mf::BLOB | mf::STR) != 0 {
            self.expand_blob();
            self.flags |= mf::STR;
            if self.enc != enc {
                self.change_encoding(enc);
            }
            self.flags |= mf::TERM;
        } else {
            self.stringify(enc, false);
        }
        // C returns NULL here only when the conversion ran out of memory.
        Some(&self.z)
    }
}

/// `sqlite3BlobCompare`
pub fn blob_compare(b1: &Mem, b2: &Mem) -> i32 {
    let n1 = b1.z.len() as i64;
    let n2 = b2.z.len() as i64;
    if (b1.flags | b2.flags) & mf::ZERO != 0 {
        let all_zero = |z: &[u8]| z.iter().all(|&c| c == 0);
        let sgn = |x: i64| x.clamp(-1, 1) as i32;
        if b1.flags & b2.flags & mf::ZERO != 0 {
            return sgn(i64::from(b1.n_zero) - i64::from(b2.n_zero));
        } else if b1.flags & mf::ZERO != 0 {
            if !all_zero(&b2.z) {
                return -1;
            }
            return sgn(i64::from(b1.n_zero) - n2);
        } else {
            if !all_zero(&b1.z) {
                return 1;
            }
            return sgn(n1 - i64::from(b2.n_zero));
        }
    }
    bytes_cmp(&b1.z, &b2.z)
}

/// A collation function: the order of two strings in the collation's
/// encoding, as a negative, zero or positive number.
pub type CollFn = Box<dyn Fn(&[u8], &[u8]) -> i32 + Send + Sync>;

/// A collating sequence (C's `CollSeq`).
pub struct CollSeq {
    /// `zName`
    pub name: String,
    /// `enc`: the encoding the function expects.
    pub enc: Encoding,
    /// `xCmp`
    pub cmp: CollFn,
    /// This is the built-in BINARY (`sqlite3IsBinary`).
    pub is_binary: bool,
}

impl std::fmt::Debug for CollSeq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollSeq")
            .field("name", &self.name)
            .field("enc", &self.enc)
            .finish_non_exhaustive()
    }
}

impl CollSeq {
    /// `BINARY` in `enc` (`sqlite3BinaryCompare`).
    pub fn binary(enc: Encoding) -> CollSeq {
        CollSeq {
            name: "BINARY".into(),
            enc,
            cmp: Box::new(bytes_cmp),
            is_binary: true,
        }
    }

    /// `NOCASE` (`nocaseCollatingFunc`, UTF-8).
    pub fn nocase() -> CollSeq {
        CollSeq {
            name: "NOCASE".into(),
            enc: Encoding::Utf8,
            cmp: Box::new(|a, b| {
                let n = a.len().min(b.len());
                let r = crate::util::strings::strnicmp(Some(a), Some(b), n as i32);
                if r == 0 {
                    (a.len() as i64 - b.len() as i64).clamp(-1, 1) as i32
                } else {
                    r.clamp(-1, 1)
                }
            }),
            is_binary: false,
        }
    }

    /// `RTRIM` (`rtrimCollFunc`, UTF-8): trailing spaces do not count.
    pub fn rtrim() -> CollSeq {
        CollSeq {
            name: "RTRIM".into(),
            enc: Encoding::Utf8,
            cmp: Box::new(|a, b| {
                let ta = a.len() - a.iter().rev().take_while(|&&c| c == b' ').count();
                let tb = b.len() - b.iter().rev().take_while(|&&c| c == b' ').count();
                bytes_cmp(&a[..ta], &b[..tb])
            }),
            is_binary: false,
        }
    }
}

/// `vdbeCompareMemString`: compare two strings with a collation,
/// converting them to its encoding first if needed.
pub fn compare_mem_string(m1: &Mem, m2: &Mem, coll: &CollSeq) -> i32 {
    if m1.enc == coll.enc {
        (coll.cmp)(&m1.z, &m2.z)
    } else {
        let mut c1 = m1.clone();
        let mut c2 = m2.clone();
        let v1 = c1.value_text(coll.enc).map(<[u8]>::to_vec);
        let v2 = c2.value_text(coll.enc).map(<[u8]>::to_vec);
        match (v1, v2) {
            (Some(a), Some(b)) => (coll.cmp)(&a, &b),
            _ => 0,
        }
    }
}

/// `sqlite3MemCompare`: the order of two values.  NULL < numbers < text <
/// blobs; numbers compare numerically, text with `coll` (or as bytes).
pub fn mem_compare(m1: &Mem, m2: &Mem, coll: Option<&CollSeq>) -> i32 {
    let f1 = m1.flags;
    let f2 = m2.flags;
    let combined = f1 | f2;
    if combined & mf::NULL != 0 {
        return i32::from(f2 & mf::NULL) - i32::from(f1 & mf::NULL);
    }
    if combined & (mf::INT | mf::REAL | mf::INT_REAL) != 0 {
        let cmp_i = |a: i64, b: i64| (a > b) as i32 - (a < b) as i32;
        if f1 & f2 & (mf::INT | mf::INT_REAL) != 0 {
            return cmp_i(m1.i, m2.i);
        }
        if f1 & f2 & mf::REAL != 0 {
            if m1.r < m2.r {
                return -1;
            }
            if m1.r > m2.r {
                return 1;
            }
            return 0;
        }
        if f1 & (mf::INT | mf::INT_REAL) != 0 {
            if f2 & mf::REAL != 0 {
                return int_float_compare(m1.i, m2.r);
            } else if f2 & (mf::INT | mf::INT_REAL) != 0 {
                return cmp_i(m1.i, m2.i);
            } else {
                return -1;
            }
        }
        if f1 & mf::REAL != 0 {
            if f2 & (mf::INT | mf::INT_REAL) != 0 {
                return -int_float_compare(m2.i, m1.r);
            } else {
                return -1;
            }
        }
        return 1;
    }
    if combined & mf::STR != 0 {
        if f1 & mf::STR == 0 {
            return 1;
        }
        if f2 & mf::STR == 0 {
            return -1;
        }
        if let Some(c) = coll {
            return compare_mem_string(m1, m2, c);
        }
    }
    blob_compare(m1, m2)
}
