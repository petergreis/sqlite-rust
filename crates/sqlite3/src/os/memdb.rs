//! The in-memory VFS behind `sqlite3_serialize` and `sqlite3_deserialize`
//! (`memdb.c`).
//!
//! A file of the "memdb" VFS is a byte vector (`MemStore`).  A name that
//! starts with `/` (or `\`) names a store shared by every connection that
//! opens it, for as long as one of them has it open; any other name gets
//! a private store.  The VFS's randomness, sleep and clock are the default
//! VFS's (C's `ORIGVFS`).  It has no shared memory, so a memdb database
//! cannot use WAL.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, SyncFlags, Vfs, VfsFile,
};
use crate::error::{ErrorCode, Result};

/// `SQLITE_DESERIALIZE_FREEONCLOSE`
pub const DESERIALIZE_FREEONCLOSE: u32 = 1;
/// `SQLITE_DESERIALIZE_RESIZEABLE`: the database may grow.
pub const DESERIALIZE_RESIZEABLE: u32 = 2;
/// `SQLITE_DESERIALIZE_READONLY`
pub const DESERIALIZE_READONLY: u32 = 4;
/// `SQLITE_SERIALIZE_NOCOPY`
pub const SERIALIZE_NOCOPY: u32 = 1;
/// `SQLITE_MEMDB_DEFAULT_MAXSIZE`: the default size limit of a store.
pub const DEFAULT_MAXSIZE: i64 = 1_073_741_824;
/// `SQLITE_FCNTL_SIZE_LIMIT`
pub const FCNTL_SIZE_LIMIT: i32 = 36;

/// The contents of a memdb file (`MemStore`).
#[derive(Debug)]
pub struct MemStore {
    /// `aData[0..sz]`: the file.
    pub data: Vec<u8>,
    /// `szAlloc`: the space the file may use before it must grow.
    pub sz_alloc: i64,
    /// `szMax`: the largest the file may become.
    pub sz_max: i64,
    /// `mFlags`: `SQLITE_DESERIALIZE_*`.
    pub flags: u32,
    /// `nRdLock`
    n_rd_lock: i32,
    /// `nWrLock`
    n_wr_lock: i32,
    /// `nMmap`: pages given out by `fetch` (the store does not grow while
    /// there are any).
    n_mmap: i32,
    /// `zFName`: the name of a shared store.
    name: Option<Vec<u8>>,
}

/// A store, as files and the shared-store list hold it.
pub type StoreRef = Arc<Mutex<MemStore>>;

fn lock(s: &StoreRef) -> MutexGuard<'_, MemStore> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// `memdb_g`: the shared stores, held weakly: a store goes when its last
/// file closes (`memdbClose`).
fn shared() -> MutexGuard<'static, Vec<std::sync::Weak<Mutex<MemStore>>>> {
    static G: OnceLock<Mutex<Vec<std::sync::Weak<Mutex<MemStore>>>>> = OnceLock::new();
    G.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn new_store(name: Option<Vec<u8>>) -> MemStore {
    MemStore {
        data: Vec::new(),
        sz_alloc: 0,
        sz_max: DEFAULT_MAXSIZE,
        flags: DESERIALIZE_RESIZEABLE | DESERIALIZE_FREEONCLOSE,
        n_rd_lock: 0,
        n_wr_lock: 0,
        n_mmap: 0,
        name,
    }
}

/// An open memdb file (`MemFile`).
#[derive(Debug)]
pub struct MemFile {
    store: StoreRef,
    /// `eLock`
    e_lock: LockLevel,
}

impl MemStore {
    /// Whether this is a store shared by name (`zFName`).
    pub fn is_shared(&self) -> bool {
        self.name.is_some()
    }

    /// `memdbEnlarge`: make room for `new_sz` bytes.
    fn enlarge(&mut self, new_sz: i64) -> Result<()> {
        if self.flags & DESERIALIZE_RESIZEABLE == 0 || self.n_mmap > 0 || new_sz > self.sz_max {
            return Err(ErrorCode::FULL);
        }
        self.sz_alloc = (new_sz * 2).min(self.sz_max);
        Ok(())
    }
}

impl VfsFile for MemFile {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        let p = lock(&self.store);
        let sz = p.data.len() as i64;
        let end = offset + buf.len() as i64;
        if end > sz {
            buf.fill(0);
            if offset < sz {
                let n = (sz - offset) as usize;
                buf[..n].copy_from_slice(&p.data[offset as usize..]);
            }
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        buf.copy_from_slice(&p.data[offset as usize..end as usize]);
        Ok(())
    }

    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let mut p = lock(&self.store);
        if p.flags & DESERIALIZE_READONLY != 0 {
            return Err(ErrorCode::IOERR_WRITE);
        }
        let end = offset + buf.len() as i64;
        if end > p.data.len() as i64 {
            if end > p.sz_alloc {
                p.enlarge(end)?;
            }
            p.data.resize(end as usize, 0);
        }
        p.data[offset as usize..end as usize].copy_from_slice(buf);
        Ok(())
    }

    fn truncate(&mut self, size: i64) -> Result<()> {
        let mut p = lock(&self.store);
        if size > p.data.len() as i64 {
            // (Only a corrupt WAL-mode database asks for this.)
            return Err(ErrorCode::CORRUPT);
        }
        p.data.truncate(size as usize);
        Ok(())
    }

    fn sync(&mut self, _flags: SyncFlags) -> Result<()> {
        Ok(())
    }

    fn file_size(&mut self) -> Result<i64> {
        Ok(lock(&self.store).data.len() as i64)
    }

    fn lock(&mut self, level: LockLevel) -> Result<()> {
        if level <= self.e_lock {
            return Ok(());
        }
        let mut p = lock(&self.store);
        let rc = if level > LockLevel::Shared && p.flags & DESERIALIZE_READONLY != 0 {
            Err(ErrorCode::READONLY)
        } else {
            match level {
                LockLevel::Shared => {
                    if p.n_wr_lock > 0 {
                        Err(ErrorCode::BUSY)
                    } else {
                        p.n_rd_lock += 1;
                        Ok(())
                    }
                }
                LockLevel::Reserved | LockLevel::Pending => {
                    if self.e_lock == LockLevel::Shared {
                        if p.n_wr_lock > 0 {
                            Err(ErrorCode::BUSY)
                        } else {
                            p.n_wr_lock = 1;
                            Ok(())
                        }
                    } else {
                        Ok(())
                    }
                }
                _ => {
                    if p.n_rd_lock > 1 {
                        Err(ErrorCode::BUSY)
                    } else {
                        if self.e_lock == LockLevel::Shared {
                            p.n_wr_lock = 1;
                        }
                        Ok(())
                    }
                }
            }
        };
        if rc.is_ok() {
            self.e_lock = level;
        }
        rc
    }

    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        if level >= self.e_lock {
            return Ok(());
        }
        let mut p = lock(&self.store);
        if level == LockLevel::Shared {
            if self.e_lock > LockLevel::Shared {
                p.n_wr_lock -= 1;
            }
        } else {
            if self.e_lock > LockLevel::Shared {
                p.n_wr_lock -= 1;
            }
            p.n_rd_lock -= 1;
        }
        self.e_lock = level;
        Ok(())
    }

    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        let mut p = lock(&self.store);
        match op {
            FileControl::VfsName(out) => {
                *out = Some(format!("memdb({:p},{})", p.data.as_ptr(), p.data.len()));
                Ok(())
            }
            FileControl::Other {
                op: FCNTL_SIZE_LIMIT,
                arg,
            } => {
                let sz = p.data.len() as i64;
                let mut limit = *arg;
                if limit < sz {
                    limit = if limit < 0 { p.sz_max } else { sz };
                }
                p.sz_max = limit;
                *arg = limit;
                Ok(())
            }
            _ => Err(ErrorCode::NOTFOUND),
        }
    }

    fn device_characteristics(&mut self) -> IoCap {
        IoCap(
            IoCap::ATOMIC.0
                | IoCap::POWERSAFE_OVERWRITE.0
                | IoCap::SAFE_APPEND.0
                | IoCap::SEQUENTIAL.0,
        )
    }

    /// `memdbFetch`: the page, from a store that cannot grow.
    fn fetch(&mut self, offset: i64, amt: usize) -> Result<Option<Vec<u8>>> {
        let mut p = lock(&self.store);
        let end = offset + amt as i64;
        if end > p.data.len() as i64 || p.flags & DESERIALIZE_RESIZEABLE != 0 {
            return Ok(None);
        }
        p.n_mmap += 1;
        Ok(Some(p.data[offset as usize..end as usize].to_vec()))
    }

    /// `memdbUnfetch` (which counts down also when asked to drop the
    /// mapping, as C does).
    fn unfetch(&mut self, _offset: i64, _page: bool) -> Result<()> {
        lock(&self.store).n_mmap -= 1;
        Ok(())
    }

    fn memdb_store(&self) -> Option<StoreRef> {
        Some(self.store.clone())
    }
}

/// The "memdb" VFS (`memdb_vfs`).
pub struct MemdbVfs {
    /// `ORIGVFS`: the VFS whose randomness, sleep and clock it uses.
    orig: Arc<dyn Vfs>,
}

impl std::fmt::Debug for MemdbVfs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemdbVfs")
    }
}

impl MemdbVfs {
    /// `sqlite3MemdbInit`: the memdb VFS over `orig` (the default VFS).
    pub fn new(orig: Arc<dyn Vfs>) -> MemdbVfs {
        MemdbVfs { orig }
    }
}

impl Vfs for MemdbVfs {
    fn name(&self) -> &str {
        "memdb"
    }

    fn max_pathname(&self) -> usize {
        1024
    }

    /// `memdbOpen`
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let z = name.map(|n| n.path.clone()).unwrap_or_default();
        let store = if z.len() > 1 && (z[0] == b'/' || z[0] == b'\\') {
            let mut g = shared();
            g.retain(|w| w.strong_count() > 0);
            let found = g
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .find(|s| lock(s).name.as_deref() == Some(&z[..]));
            match found {
                Some(s) => s,
                None => {
                    let s = Arc::new(Mutex::new(new_store(Some(z))));
                    g.push(Arc::downgrade(&s));
                    s
                }
            }
        } else {
            Arc::new(Mutex::new(new_store(None)))
        };
        Ok((
            Box::new(MemFile {
                store,
                e_lock: LockLevel::None,
            }),
            flags | OpenFlags::MEMORY,
        ))
    }

    fn delete(&self, _path: &[u8], _dir_sync: bool) -> Result<()> {
        Err(ErrorCode::IOERR_DELETE)
    }

    /// `memdbAccess`: nothing exists.
    fn access(&self, _path: &[u8], _check: AccessCheck) -> Result<bool> {
        Ok(false)
    }

    /// `memdbFullPathname`: the name as it is.
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        Ok((path.to_vec(), false))
    }

    fn randomness(&self, buf: &mut [u8]) -> usize {
        self.orig.randomness(buf)
    }

    fn sleep(&self, micros: i32) -> i32 {
        self.orig.sleep(micros)
    }

    fn current_time_i64(&self) -> Result<i64> {
        self.orig.current_time_i64()
    }

    fn get_last_error(&self) -> i32 {
        self.orig.get_last_error()
    }
}
