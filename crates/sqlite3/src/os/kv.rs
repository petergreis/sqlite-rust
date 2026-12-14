//! `os_kv.c`: the key-value VFS, "kvvfs".  A database is kept as records
//! of a key-value store, one per page, plus its size ("sz") and its
//! rollback journal ("jrnl"), each text-encoded.  There are two databases,
//! "local" and "session" (the storage classes; the magic filenames
//! `:localStorage:` and `:sessionStorage:` open them), and no locking, no
//! WAL and no memory mapping.
//!
//! The store is pluggable ([`KvStore`]); [`FileStore`], the default, keeps
//! each record in a file "kvvfs-CLASS-KEY" of the current directory, as the
//! C code does where `SQLITE_OS_KV_OPTIONAL` builds it into the Unix
//! library.  With the `kvvfs` feature, `sqlite3_os_init` registers it
//! (not as the default) on Unix.

use std::sync::Arc;

use crate::error::{ErrorCode, Result};
use crate::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, SyncFlags, Vfs, VfsFile,
};

/// `KVRECORD_KEY_SZ`: room for a record's name, with its terminator.
pub const KEY_SIZE: usize = 32;

/// `SQLITE_KVOS_SZ`: the buffer that holds a page's encoding.
const KVOS_SZ: usize = 133_073;

/// `sqlite3_kvvfs_methods`' record functions: a key-value store, keyed by
/// a storage class ("local" or "session") and a key within it.
pub trait KvStore: Send + Sync {
    /// `xRcrdRead`: the value of `key` (`None` if there is none).  At
    /// most `max` bytes of it are wanted.
    fn read(&self, class: &str, key: &str, max: usize) -> Option<Vec<u8>>;
    /// `xRcrdRead` with no buffer: the size of the value of `key`.
    fn size(&self, class: &str, key: &str) -> Option<usize>;
    /// `xRcrdWrite`: false on failure.
    fn write(&self, class: &str, key: &str, data: &[u8]) -> bool;
    /// `xRcrdDelete`
    fn delete(&self, class: &str, key: &str);
}

/// `kvrecordMakeKey`: "kvvfs-CLASS-KEY", cut to fit [`KEY_SIZE`].
pub fn make_key(class: &str, key: &str) -> String {
    let mut s = format!("kvvfs-{class}-{key}");
    // (sqlite3_snprintf stops at the buffer's end, not at a character's.)
    if s.len() > KEY_SIZE - 1 {
        let mut n = KEY_SIZE - 1;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
    s
}

/// The record store of the C code's Unix build: a file per record, named
/// by [`make_key`], in the current directory.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileStore;

impl FileStore {
    fn meta(class: &str, key: &str) -> Option<std::fs::Metadata> {
        let m = std::fs::metadata(make_key(class, key)).ok()?;
        m.is_file().then_some(m)
    }
}

impl KvStore for FileStore {
    /// `kvrecordRead`
    fn read(&self, class: &str, key: &str, max: usize) -> Option<Vec<u8>> {
        Self::meta(class, key)?;
        let mut v = std::fs::read(make_key(class, key)).ok()?;
        v.truncate(max);
        Some(v)
    }

    fn size(&self, class: &str, key: &str) -> Option<usize> {
        Self::meta(class, key).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX))
    }

    /// `kvrecordWrite`
    fn write(&self, class: &str, key: &str, data: &[u8]) -> bool {
        std::fs::write(make_key(class, key), data).is_ok()
    }

    /// `kvrecordDelete`
    fn delete(&self, class: &str, key: &str) {
        let _ = std::fs::remove_file(make_key(class, key));
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// `kvvfsEncode`: each nonzero byte as two hex digits, and each run of
/// zeros as its length in base 26, least significant digit first, with
/// the digits 'a' to 'z'.
pub fn encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 2);
    let mut i = 0;
    while i < data.len() {
        let c = data[i];
        if c != 0 {
            out.push(HEX[usize::from(c >> 4)]);
            out.push(HEX[usize::from(c & 0xf)]);
            i += 1;
        } else {
            let mut k = 1;
            while i + k < data.len() && data[i + k] == 0 {
                k += 1;
            }
            i += k;
            while k > 0 {
                out.push(b'a' + (k % 26) as u8);
                k /= 26;
            }
        }
    }
    out
}

/// `kvvfsHexValue`
fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// `kvvfsDecode`: decode `a` (up to its end or a zero byte) into `out`;
/// the bytes decoded, or `None` if the text is malformed or too long.
pub fn decode(a: &[u8], out: &mut [u8]) -> Option<usize> {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let n_out = out.len();
    let mut i = 0usize;
    let mut j = 0usize;
    loop {
        let c = at(i);
        match hex_value(c) {
            None => {
                if c == 0 {
                    break;
                }
                let mut n: u64 = 0;
                let mut mult: u64 = 1;
                let mut c = c;
                while c.is_ascii_lowercase() {
                    n += u64::from(c - b'a') * mult;
                    if n > n_out as u64 {
                        return None;
                    }
                    mult *= 26;
                    i += 1;
                    c = at(i);
                }
                if j as u64 + n > n_out as u64 {
                    return None;
                }
                let n = n as usize;
                out[j..j + n].fill(0);
                j += n;
                // (Progress stalled if mult is still 1.)
                if c == 0 || mult == 1 {
                    break;
                }
            }
            Some(hi) if j < n_out => {
                i += 1;
                let lo = hex_value(at(i))?;
                out[j] = (hi << 4) + lo;
                j += 1;
                i += 1;
            }
            Some(_) => return None,
        }
    }
    Some(j)
}

/// `strtoll(z, 0, 0)`: leading space, a sign, and a decimal, octal ("0")
/// or hexadecimal ("0x") number, up to the first byte that is not a digit.
fn strtoll(z: &[u8]) -> i64 {
    let mut i = 0;
    while z.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    let neg = match z.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut base = 10u32;
    if z.get(i) == Some(&b'0') {
        if matches!(z.get(i + 1), Some(b'x' | b'X'))
            && z.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            base = 16;
            i += 2;
        } else {
            base = 8;
        }
    }
    let mut v: i64 = 0;
    while let Some(d) = z.get(i).and_then(|&c| char::from(c).to_digit(base)) {
        v = v
            .saturating_mul(i64::from(base))
            .saturating_add(i64::from(d));
        i += 1;
    }
    if neg {
        -v
    } else {
        v
    }
}

/// `KVVfsFile`: a database or its journal.
struct KvFile {
    store: Arc<dyn KvStore>,
    class: String,
    is_journal: bool,
    /// The journal's content, if loaded or written.
    jrnl: Option<Vec<u8>>,
    /// The last page size seen (-1: none).
    page_size: i64,
    /// The database's size (-1: unknown).
    db_size: i64,
}

impl KvFile {
    /// `kvvfsReadFileSize`
    fn read_file_size(&self) -> i64 {
        let z = self.store.read(&self.class, "sz", 48).unwrap_or_default();
        strtoll(&z)
    }

    /// `kvvfsWriteFileSize`: false on failure.
    fn write_file_size(&self, size: i64) -> bool {
        self.store
            .write(&self.class, "sz", size.to_string().as_bytes())
    }

    fn njrnl(&self) -> usize {
        self.jrnl.as_ref().map_or(0, Vec::len)
    }

    /// `kvvfsDecodeJournal`: the journal from its text encoding (none if
    /// the text is malformed).
    fn decode_journal(&mut self, txt: &[u8]) {
        self.jrnl = None;
        let mut n: u64 = 0;
        let mut mult: u64 = 1;
        let mut i = 0;
        while let Some(&c) = txt.get(i).filter(|c| c.is_ascii_lowercase()) {
            n += u64::from(c - b'a') * mult;
            mult = mult.saturating_mul(26);
            i += 1;
            if n > 0x1000_0000 {
                return;
            }
        }
        if txt.get(i) != Some(&b' ') {
            return;
        }
        let mut buf = vec![0u8; n as usize];
        // (Upstream keeps a buffer that failed to decode.)
        if decode(&txt[i + 1..], &mut buf).is_some_and(|got| got >= buf.len()) {
            self.jrnl = Some(buf);
        }
    }

    /// `kvvfsReadJrnl`
    fn read_jrnl(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        if self.jrnl.is_none() {
            let size = self.store.size(&self.class, "jrnl").unwrap_or(0);
            if size <= 4 {
                return Err(ErrorCode::IOERR);
            }
            if let Some(txt) = self.store.read(&self.class, "jrnl", size) {
                self.decode_journal(&txt);
            }
            if self.jrnl.is_none() {
                return Err(ErrorCode::IOERR);
            }
        }
        let j = self.jrnl.as_deref().unwrap_or_default();
        let end = offset as usize + buf.len();
        if end > j.len() {
            buf.fill(0);
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        buf.copy_from_slice(&j[offset as usize..end]);
        Ok(())
    }

    /// `kvvfsReadDb`
    fn read_db(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        let amt = buf.len() as i64;
        let pgno = if offset + amt >= 512 {
            if amt == 0 || offset % amt != 0 {
                return Err(ErrorCode::IOERR_READ);
            }
            if !(512..=65536).contains(&amt) || amt & (amt - 1) != 0 {
                return Err(ErrorCode::IOERR_READ);
            }
            self.page_size = amt;
            1 + offset / amt
        } else {
            1
        };
        let mut n = 0usize;
        if let Some(mut data) = self.store.read(&self.class, &pgno.to_string(), KVOS_SZ - 2) {
            if offset + amt < 512 {
                // Only the first bytes of page 1 (the header).
                data.truncate(((offset + amt) * 2) as usize);
                let mut tmp = vec![0u8; KVOS_SZ - 2000];
                let got = decode(&data, &mut tmp);
                if got.is_some_and(|g| g as i64 >= offset + amt) {
                    buf.copy_from_slice(&tmp[offset as usize..(offset + amt) as usize]);
                    n = buf.len();
                }
            } else {
                n = decode(&data, buf).unwrap_or(0);
            }
        }
        if n < buf.len() {
            buf[n..].fill(0);
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        Ok(())
    }

    /// `kvvfsWriteJrnl`
    fn write_jrnl(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let end = offset + buf.len() as i64;
        if end >= 0x1000_0000 {
            return Err(ErrorCode::FULL);
        }
        let j = self.jrnl.get_or_insert_with(Vec::new);
        if (j.len() as i64) < end {
            j.resize(end as usize, 0);
        }
        j[offset as usize..end as usize].copy_from_slice(buf);
        Ok(())
    }

    /// `kvvfsWriteDb`
    fn write_db(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let amt = buf.len() as i64;
        if amt == 0 {
            return Ok(());
        }
        self.page_size = amt;
        let pgno = 1 + offset / amt;
        if !self
            .store
            .write(&self.class, &pgno.to_string(), &encode(buf))
        {
            // (The record writer's 1.)
            return Err(ErrorCode::ERROR);
        }
        if offset + amt > self.db_size {
            self.db_size = offset + amt;
        }
        Ok(())
    }

    /// `kvvfsTruncateJrnl`
    fn truncate_jrnl(&mut self) {
        self.store.delete(&self.class, "jrnl");
        self.jrnl = None;
    }

    /// `kvvfsTruncateDb`: only to a whole number of pages.
    fn truncate_db(&mut self, size: i64) -> Result<()> {
        if self.db_size > size && self.page_size > 0 && size % self.page_size == 0 {
            let mut pgno = 1 + size / self.page_size;
            let max = 2 + self.db_size / self.page_size;
            while pgno <= max {
                self.store.delete(&self.class, &pgno.to_string());
                pgno += 1;
            }
            self.db_size = size;
            return if self.write_file_size(size) {
                Ok(())
            } else {
                Err(ErrorCode::IOERR)
            };
        }
        Err(ErrorCode::IOERR)
    }

    /// `kvvfsSyncJrnl`: the journal goes to its record as its length in
    /// base 26 ('a' to 'z', least significant first), a space, and its
    /// encoding.
    fn sync_jrnl(&mut self) -> Result<()> {
        let Some(j) = self.jrnl.as_deref().filter(|j| !j.is_empty()) else {
            self.truncate_jrnl();
            return Ok(());
        };
        let mut out = Vec::with_capacity(j.len() * 2 + 50);
        let mut n = j.len();
        loop {
            out.push(b'a' + (n % 26) as u8);
            n /= 26;
            if n == 0 {
                break;
            }
        }
        out.push(b' ');
        out.extend_from_slice(&encode(j));
        if self.store.write(&self.class, "jrnl", &out) {
            Ok(())
        } else {
            Err(ErrorCode::IOERR)
        }
    }
}

impl VfsFile for KvFile {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        if self.is_journal {
            self.read_jrnl(buf, offset)
        } else {
            self.read_db(buf, offset)
        }
    }

    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        if self.is_journal {
            self.write_jrnl(buf, offset)
        } else {
            self.write_db(buf, offset)
        }
    }

    fn truncate(&mut self, size: i64) -> Result<()> {
        if self.is_journal {
            self.truncate_jrnl();
            Ok(())
        } else {
            self.truncate_db(size)
        }
    }

    /// (`kvvfsSyncDb` does nothing: the size is written on
    /// `SQLITE_FCNTL_SYNC`.)
    fn sync(&mut self, _flags: SyncFlags) -> Result<()> {
        if self.is_journal {
            self.sync_jrnl()
        } else {
            Ok(())
        }
    }

    fn file_size(&mut self) -> Result<i64> {
        if self.is_journal {
            Ok(self.njrnl() as i64)
        } else if self.db_size >= 0 {
            Ok(self.db_size)
        } else {
            Ok(self.read_file_size())
        }
    }

    /// `kvvfsLock`: no locking, but the size is read afresh.
    fn lock(&mut self, level: LockLevel) -> Result<()> {
        if level != LockLevel::None {
            self.db_size = self.read_file_size();
        }
        Ok(())
    }

    /// `kvvfsUnlock`
    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        if level == LockLevel::None {
            self.db_size = -1;
        }
        Ok(())
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        Ok(false)
    }

    /// `kvvfsFileControlDb`: `SQLITE_FCNTL_SYNC` writes the size.
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        if !self.is_journal {
            if let FileControl::Other { op: 21, .. } = op {
                if self.db_size > 0 && !self.write_file_size(self.db_size) {
                    return Err(ErrorCode::IOERR);
                }
                return Ok(());
            }
        }
        Err(ErrorCode::NOTFOUND)
    }

    fn sector_size(&mut self) -> i32 {
        512
    }

    fn device_characteristics(&mut self) -> IoCap {
        IoCap(0)
    }

    /// (Version 1: no shared memory, no memory mapping.)
    fn io_version(&self) -> i32 {
        1
    }

    fn has_shm(&self) -> bool {
        false
    }
}

/// `sqlite3OsKvvfsObject`
pub struct KvVfs {
    store: Arc<dyn KvStore>,
}

impl std::fmt::Debug for KvVfs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KvVfs").finish_non_exhaustive()
    }
}

impl KvVfs {
    /// The VFS over `store`.
    pub fn new(store: Arc<dyn KvStore>) -> Self {
        KvVfs { store }
    }

    /// Does `key` of `class` hold more than nothing?
    fn has(&self, class: &str, key: &str) -> bool {
        self.store.size(class, key).is_some_and(|n| n > 0)
    }
}

impl Vfs for KvVfs {
    fn name(&self) -> &str {
        "kvvfs"
    }

    fn max_pathname(&self) -> usize {
        1024
    }

    /// `kvvfsOpen`: "local" or "session", or their "-journal".
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let name = name.map_or(&[][..], |n| &n.path[..]);
        let name = String::from_utf8_lossy(name).into_owned();
        let is_journal = name.ends_with("-journal");
        let class = match name.as_str() {
            "session-journal" => "session",
            "local-journal" => "local",
            // (A historical restriction that journaling depends on.)
            "local" | "session" => name.as_str(),
            _ => return Err(ErrorCode::CANTOPEN),
        };
        let f = KvFile {
            store: Arc::clone(&self.store),
            class: class.to_owned(),
            is_journal,
            jrnl: None,
            page_size: -1,
            db_size: -1,
        };
        Ok((Box::new(f), flags))
    }

    /// `kvvfsDelete`: only the journals are deleted.
    fn delete(&self, path: &[u8], _dir_sync: bool) -> Result<()> {
        match path {
            b"local-journal" => self.store.delete("local", "jrnl"),
            b"session-journal" => self.store.delete("session", "jrnl"),
            _ => {}
        }
        Ok(())
    }

    /// `kvvfsAccess`
    fn access(&self, path: &[u8], _check: AccessCheck) -> Result<bool> {
        Ok(match path {
            b"local-journal" => self.has("local", "jrnl"),
            b"session-journal" => self.has("session", "jrnl"),
            b"local" => self.has("local", "sz"),
            b"session" => self.has("session", "sz"),
            _ => false,
        })
    }

    /// `kvvfsFullPathname`: the name as it is.
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        let n = path.len().min(self.max_pathname());
        Ok((path[..n].to_vec(), false))
    }

    /// `kvvfsRandomness`: zeros.
    fn randomness(&self, buf: &mut [u8]) -> usize {
        buf.fill(0);
        buf.len()
    }

    /// `kvvfsSleep`: no sleep.
    fn sleep(&self, _micros: i32) -> i32 {
        0
    }

    /// `kvvfsCurrentTimeInt64`
    fn current_time_i64(&self) -> Result<i64> {
        const UNIX_EPOCH: i64 = 24_405_875 * 8_640_000;
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Ok(UNIX_EPOCH + d.as_millis() as i64)
    }
}

/// `sqlite3KvvfsInit`: register "kvvfs" over [`FileStore`] (not as the
/// default).
pub fn register() {
    crate::os::vfs_register(Arc::new(KvVfs::new(Arc::new(FileStore))), false);
}

/// The magic filenames of `openDatabase`: `:localStorage:` and
/// `:sessionStorage:` are the kvvfs databases (as URIs).
pub fn magic_filename(name: &str) -> Option<&'static str> {
    match name {
        ":localStorage:" => Some("file:local?vfs=kvvfs"),
        ":sessionStorage:" => Some("file:session?vfs=kvvfs"),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
