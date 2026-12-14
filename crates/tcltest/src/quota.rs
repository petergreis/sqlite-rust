//! The quota VFS (test_quota.c): a shim over another VFS that adds up the
//! sizes of the main database and WAL files whose names match a quota
//! group's glob pattern, and fails a write that takes a group over its
//! limit (after the group's callback, [::harness_quota_cb ...], had the
//! chance to raise it); and `quota_FILE`, the same accounting over stdio
//! files.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    SyncFlags, Vfs, VfsFile,
};

use crate::test1func::quota_strglob;
use crate::{int, s, send, serve_until_ret, Lent};

/// `quotaFile`: a file of a group.
struct QFile {
    id: u64,
    name: Vec<u8>,
    size: i64,
    nref: i32,
    delete_on_close: bool,
}

/// `quotaGroup`
struct Group {
    id: u64,
    pattern: Vec<u8>,
    limit: i64,
    size: i64,
    /// The callback's id in the script's table (`::db::FN`), 0 for none.
    callback: i64,
    /// Newest first, as `quotaFindFile` links them.
    files: Vec<QFile>,
}

impl Group {
    /// `quotaGroupOpenFileCount`
    fn open_file_count(&self) -> usize {
        self.files.iter().filter(|f| f.nref > 0).count()
    }
}

/// `gQuota`
struct Quota {
    orig: Arc<dyn Vfs>,
    vfs: Arc<dyn Vfs>,
    /// Newest first.
    groups: Vec<Group>,
    next_id: u64,
}

impl Quota {
    /// `quotaGroupFind`: the index of the first group matching `name`.
    fn group_find(&self, name: &[u8]) -> Option<usize> {
        self.groups
            .iter()
            .position(|g| quota_strglob(&g.pattern, name))
    }

    fn group_by_id(&mut self, gid: u64) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == gid)
    }

    fn file_by_id(&mut self, gid: u64, fid: u64) -> Option<(&mut i64, &mut QFile)> {
        let g = self.groups.iter_mut().find(|g| g.id == gid)?;
        let f = g.files.iter_mut().find(|f| f.id == fid)?;
        Some((&mut g.size, f))
    }

    /// `quotaFindFile`: the index of `name` in group `gi`, created (first
    /// in the list) if `create`.
    fn find_file(&mut self, gi: usize, name: &[u8], create: bool) -> Option<usize> {
        if let Some(i) = self.groups[gi].files.iter().position(|f| f.name == name) {
            return Some(i);
        }
        if !create {
            return None;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.groups[gi].files.insert(
            0,
            QFile {
                id,
                name: name.to_vec(),
                size: 0,
                nref: 0,
                delete_on_close: false,
            },
        );
        Some(0)
    }

    /// `quotaRemoveFile`
    fn remove_file(&mut self, gi: usize, fi: usize) {
        let f = self.groups[gi].files.remove(fi);
        self.groups[gi].size -= f.size;
    }

    /// `quotaGroupDeref`: drop group `gi` if it has no limit and no open
    /// files.
    fn group_deref(&mut self, gi: usize) {
        let g = &self.groups[gi];
        if g.limit == 0 && g.open_file_count() == 0 {
            self.groups.remove(gi);
        }
    }

    fn group_index(&self, gid: u64) -> Option<usize> {
        self.groups.iter().position(|g| g.id == gid)
    }

    /// The end of `quotaClose` and `sqlite3_quota_fclose`: one reference
    /// less to the file; at none, delete it if it is to be deleted on
    /// close, and drop the group if it is unused.
    fn release(&mut self, gid: u64, fid: u64) {
        let Some(gi) = self.group_index(gid) else {
            return;
        };
        let Some(fi) = self.groups[gi].files.iter().position(|f| f.id == fid) else {
            return;
        };
        let f = &mut self.groups[gi].files[fi];
        f.nref -= 1;
        if f.nref == 0 {
            if f.delete_on_close {
                let name = f.name.clone();
                let _ = self.orig.delete(&name, false);
                self.remove_file(gi, fi);
            }
            self.group_deref(gi);
        }
    }
}

static G: Mutex<Option<Quota>> = Mutex::new(None);

fn g() -> MutexGuard<'static, Option<Quota>> {
    G.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `tclQuotaCallback`: [::harness_quota_cb ID FILE LIMIT SIZE RND] gives
/// the new limit; `None` if the script failed (a background error).
fn tcl_callback(id: i64, file: &[u8], limit: i64, size: i64) -> Option<i64> {
    let mut rnd = [0u8; 4];
    sqlite3::random::randomness(&mut rnd);
    let rnd = u32::from_ne_bytes(rnd) & 0x7FFF_FFFF;
    send(vec![
        s("tcl"),
        s("call"),
        s("::harness_quota_cb"),
        int(id),
        file.to_vec(),
        int(limit),
        int(size),
        int(i64::from(rnd)),
    ]);
    let mut lent: Lent<'_> = None;
    match serve_until_ret(&mut lent) {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
            std::str::from_utf8(&r[1][1.min(r[1].len())..])
                .ok()
                .and_then(|x| x.parse::<i64>().ok())
        }
        _ => None,
    }
}

/// The over-quota check of `quotaWrite` and `sqlite3_quota_fwrite`: the
/// group's new size if file `fid` grows to `end`, after the callback (run
/// without the lock held) had its chance to raise the limit.  `None` if
/// the file is no longer tracked.  Also the group's limit afterwards.
fn grow_check(gid: u64, fid: u64, end: i64) -> Option<(i64, i64)> {
    let (cb, name, limit, sz_new) = {
        let mut q = g();
        let q = q.as_mut()?;
        let g = q.group_by_id(gid)?;
        let (gsize, limit, cb) = (g.size, g.limit, g.callback);
        let f = g.files.iter().find(|f| f.id == fid)?;
        let sz_new = gsize - f.size + end;
        if !(sz_new > limit && limit > 0) || cb == 0 {
            return Some((sz_new, limit));
        }
        (cb, f.name.clone(), limit, sz_new)
    };
    let new_limit = tcl_callback(cb, &name, limit, sz_new);
    let mut q = g();
    let g = q.as_mut()?.group_by_id(gid)?;
    if let Some(l) = new_limit {
        g.limit = l;
    }
    Some((sz_new, g.limit))
}

/// `quotaConn`: an open tracked file.
struct QuotaConn {
    orig: Option<Box<dyn VfsFile>>,
    gid: u64,
    fid: u64,
}

impl QuotaConn {
    fn sub(&mut self) -> &mut dyn VfsFile {
        self.orig.as_deref_mut().expect("open")
    }

    /// The file's size is now `size` (`quotaTruncate`, `quotaFileSize`).
    fn set_size(&self, size: i64) {
        if let Some(q) = g().as_mut() {
            if let Some((gsize, f)) = q.file_by_id(self.gid, self.fid) {
                *gsize += size - f.size;
                f.size = size;
            }
        }
    }
}

impl Drop for QuotaConn {
    /// `quotaClose`
    fn drop(&mut self) {
        drop(self.orig.take());
        if let Some(q) = g().as_mut() {
            q.release(self.gid, self.fid);
        }
    }
}

impl VfsFile for QuotaConn {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        self.sub().read(buf, offset)
    }

    /// `quotaWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let end = offset + buf.len() as i64;
        let cur = g()
            .as_mut()
            .and_then(|q| q.file_by_id(self.gid, self.fid).map(|(_, f)| f.size));
        if cur.is_some_and(|c| c < end) {
            if let Some((sz_new, limit)) = grow_check(self.gid, self.fid, end) {
                if sz_new > limit && limit > 0 {
                    return Err(ErrorCode::FULL);
                }
                if let Some(q) = g().as_mut() {
                    if let Some((gsize, f)) = q.file_by_id(self.gid, self.fid) {
                        *gsize = sz_new;
                        f.size = end;
                    }
                }
            }
        }
        self.sub().write(buf, offset)
    }

    /// `quotaTruncate`
    fn truncate(&mut self, size: i64) -> Result<()> {
        self.sub().truncate(size)?;
        self.set_size(size);
        Ok(())
    }

    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        self.sub().sync(flags)
    }

    /// `quotaFileSize`
    fn file_size(&mut self) -> Result<i64> {
        let sz = self.sub().file_size()?;
        self.set_size(sz);
        Ok(sz)
    }

    fn lock(&mut self, level: LockLevel) -> Result<()> {
        self.sub().lock(level)
    }

    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        self.sub().unlock(level)
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        self.sub().check_reserved_lock()
    }

    /// `quotaFileControl`
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        let r = self.sub().file_control(op);
        if r.is_ok() {
            if let FileControl::VfsName(Some(n)) = op {
                *n = format!("quota/{n}");
            }
        }
        r
    }

    fn sector_size(&mut self) -> i32 {
        self.sub().sector_size()
    }

    fn device_characteristics(&mut self) -> IoCap {
        self.sub().device_characteristics()
    }

    /// `sIoMethodsV1` or `sIoMethodsV2`, as the file below.
    fn io_version(&self) -> i32 {
        if self.orig.as_ref().map_or(1, |f| f.io_version()) == 1 {
            1
        } else {
            2
        }
    }

    fn has_shm(&self) -> bool {
        self.io_version() >= 2 && self.orig.as_ref().is_some_and(|f| f.has_shm())
    }

    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        self.sub().shm_map(region, region_size, extend)
    }

    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        self.sub().shm_lock(offset, n, op)
    }

    fn shm_barrier(&mut self) {
        self.sub().shm_barrier();
    }

    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        self.sub().shm_unmap(delete)
    }
}

/// `gQuota.sThisVfs`: the VFS below, but for opens and deletes.
struct QuotaVfs {
    orig: Arc<dyn Vfs>,
}

impl Vfs for QuotaVfs {
    fn name(&self) -> &str {
        "quota"
    }

    fn max_pathname(&self) -> usize {
        self.orig.max_pathname()
    }

    /// `quotaOpen`: main databases and WAL files of a group are tracked.
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        if !flags.contains(OpenFlags::MAIN_DB) && !flags.contains(OpenFlags::WAL) {
            return self.orig.open(name, flags);
        }
        let mut q = g();
        let gi = match (q.as_ref(), name) {
            (Some(qq), Some(n)) => qq.group_find(&n.path),
            _ => None,
        };
        let Some(gi) = gi else {
            drop(q);
            return self.orig.open(name, flags);
        };
        let (f, out) = self.orig.open(name, flags)?;
        let q = q.as_mut().expect("initialized");
        let path = name.map(|n| n.path.clone()).unwrap_or_default();
        let fi = q.find_file(gi, &path, true).expect("created");
        let g = &mut q.groups[gi];
        let file = &mut g.files[fi];
        file.delete_on_close = flags.contains(OpenFlags::DELETEONCLOSE);
        file.nref += 1;
        let conn = QuotaConn {
            orig: Some(f),
            gid: g.id,
            fid: file.id,
        };
        Ok((Box::new(conn), out))
    }

    /// `quotaDelete`
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        self.orig.delete(path, dir_sync)?;
        if let Some(q) = g().as_mut() {
            if let Some(gi) = q.group_find(path) {
                if let Some(fi) = q.find_file(gi, path, false) {
                    let f = &mut q.groups[gi].files[fi];
                    if f.nref > 0 {
                        f.delete_on_close = true;
                    } else {
                        q.remove_file(gi, fi);
                        q.group_deref(gi);
                    }
                }
            }
        }
        Ok(())
    }

    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        self.orig.access(path, check)
    }

    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        self.orig.full_pathname(path)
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

/// `sqlite3_quota_initialize`
pub fn initialize(orig: Option<&str>, make_default: bool) -> ErrorCode {
    let mut q = g();
    if q.is_some() {
        return ErrorCode::MISUSE;
    }
    let Some(orig) = sqlite3::os::vfs_find(orig) else {
        return ErrorCode::ERROR;
    };
    let vfs: Arc<dyn Vfs> = Arc::new(QuotaVfs {
        orig: Arc::clone(&orig),
    });
    sqlite3::os::vfs_register(Arc::clone(&vfs), make_default);
    *q = Some(Quota {
        orig,
        vfs,
        groups: Vec::new(),
        next_id: 0,
    });
    ErrorCode::OK
}

/// `sqlite3_quota_shutdown`
pub fn shutdown() -> ErrorCode {
    let mut q = g();
    let Some(qq) = q.as_ref() else {
        return ErrorCode::MISUSE;
    };
    if qq.groups.iter().any(|g| g.open_file_count() > 0) {
        return ErrorCode::MISUSE;
    }
    let qq = q.take().expect("initialized");
    sqlite3::os::vfs_unregister(&qq.vfs);
    ErrorCode::OK
}

/// `sqlite3_quota_set`: `callback` is the script's id, 0 for none.
pub fn set(pattern: &[u8], limit: i64, callback: i64) -> ErrorCode {
    let mut q = g();
    let Some(q) = q.as_mut() else {
        // (The C code would dereference gQuota.pMutex, unallocated.)
        return ErrorCode::MISUSE;
    };
    let gi = match q.groups.iter().position(|g| g.pattern == pattern) {
        Some(i) => i,
        None => {
            if limit <= 0 {
                return ErrorCode::OK;
            }
            q.next_id += 1;
            q.groups.insert(
                0,
                Group {
                    id: q.next_id,
                    pattern: pattern.to_vec(),
                    limit: 0,
                    size: 0,
                    callback: 0,
                    files: Vec::new(),
                },
            );
            0
        }
    };
    q.groups[gi].limit = limit;
    q.groups[gi].callback = callback;
    q.group_deref(gi);
    ErrorCode::OK
}

/// The full pathname of `name` by the VFS below.
fn full_path(q: &Quota, name: &[u8]) -> Result<Vec<u8>> {
    q.orig.full_pathname(name).map(|(p, _)| p)
}

/// `sqlite3_quota_file`: bring the size of `name` into its group (or drop
/// it from the group if it cannot be opened).
pub fn file(name: &[u8]) -> ErrorCode {
    let (vfs, full) = {
        let q = g();
        let Some(q) = q.as_ref() else {
            return ErrorCode::MISUSE;
        };
        match full_path(q, name) {
            Ok(p) => (Arc::clone(&q.vfs), p),
            Err(e) => return e,
        }
    };
    let fname = FileName::new(full.clone());
    match vfs.open(Some(&fname), OpenFlags::READONLY | OpenFlags::MAIN_DB) {
        Ok((mut f, _)) => {
            let _ = f.file_size();
            drop(f);
            ErrorCode::OK
        }
        Err(e) => {
            if e == ErrorCode::CANTOPEN {
                if let Some(q) = g().as_mut() {
                    if let Some(gi) = q.group_find(&full) {
                        if let Some(fi) = q.find_file(gi, &full, false) {
                            q.remove_file(gi, fi);
                        }
                    }
                }
            }
            e
        }
    }
}

/// `sqlite3_quota_remove`: delete `name`, or the files under the
/// directory `name`, of its group (or mark the open ones for deletion on
/// close).
pub fn remove(name: &[u8]) -> ErrorCode {
    let mut q = g();
    let Some(q) = q.as_mut() else {
        return ErrorCode::MISUSE;
    };
    let mut full = match full_path(q, name) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if matches!(full.last(), Some(b'/' | b'\\')) {
        full.pop();
    }
    let Some(gi) = q.group_find(&full) else {
        return ErrorCode::OK;
    };
    let n = full.len();
    let mut rc = ErrorCode::OK;
    let ids: Vec<u64> = q.groups[gi].files.iter().map(|f| f.id).collect();
    for id in ids {
        if rc != ErrorCode::OK {
            break;
        }
        // (The group may be gone: quotaGroupDeref ran.)
        let Some(gi) = q
            .groups
            .iter()
            .position(|g| g.files.iter().any(|f| f.id == id))
        else {
            break;
        };
        let fi = q.groups[gi]
            .files
            .iter()
            .position(|f| f.id == id)
            .expect("found");
        let f = &mut q.groups[gi].files[fi];
        let matches = f.name.len() >= n
            && f.name[..n] == full[..]
            && matches!(f.name.get(n), None | Some(b'/' | b'\\'));
        if !matches {
            continue;
        }
        if f.nref > 0 {
            f.delete_on_close = true;
        } else {
            let fname = f.name.clone();
            rc = match q.orig.delete(&fname, false) {
                Ok(()) => ErrorCode::OK,
                Err(e) => e,
            };
            q.remove_file(gi, fi);
            q.group_deref(gi);
        }
    }
    rc
}

/// One group of `sqlite3_quota_dump`: pattern, limit, size, and its files
/// (name, size, references, delete-on-close).
pub type DumpGroup = (Vec<u8>, i64, i64, Vec<(Vec<u8>, i64, i32, bool)>);

/// `test_quota_dump`
pub fn dump() -> Vec<DumpGroup> {
    let q = g();
    let Some(q) = q.as_ref() else {
        return Vec::new();
    };
    q.groups
        .iter()
        .map(|g| {
            let files = g
                .files
                .iter()
                .map(|f| {
                    let name = f
                        .name
                        .iter()
                        .map(|&c| if c == b'\\' { b'/' } else { c })
                        .collect();
                    (name, f.size, f.nref, f.delete_on_close)
                })
                .collect();
            (g.pattern.clone(), g.limit, g.size, files)
        })
        .collect()
}

/// `quota_FILE`: a stdio-like file, tracked if its name is in a group.
pub struct QuotaFile {
    f: File,
    /// The group and file ids, if tracked.
    track: Option<(u64, u64)>,
    error: bool,
}

/// `fopen`'s open options for `mode` ("r", "w", "a", each with an
/// optional "+" and "b"), and whether the position starts at the end.
fn open_options(mode: &[u8]) -> Option<(OpenOptions, bool)> {
    let plus = mode.contains(&b'+');
    let mut o = OpenOptions::new();
    let mut at_end = false;
    match mode.first()? {
        b'r' => {
            o.read(true).write(plus);
        }
        b'w' => {
            o.write(true).create(true).truncate(true).read(plus);
        }
        b'a' => {
            o.append(true).create(true).read(plus);
            // (glibc: "a" starts at the end, "a+" at the start.)
            at_end = !plus;
        }
        _ => return None,
    }
    Some((o, at_end))
}

fn path_of(name: &[u8]) -> std::path::PathBuf {
    std::path::PathBuf::from(String::from_utf8_lossy(name).into_owned())
}

/// `sqlite3_quota_fopen`
pub fn fopen(name: &[u8], mode: &[u8]) -> Option<QuotaFile> {
    let full = {
        let q = g();
        full_path(q.as_ref()?, name).ok()?
    };
    let (o, at_end) = open_options(mode)?;
    let mut f = o.open(path_of(&full)).ok()?;
    if at_end {
        f.seek(SeekFrom::End(0)).ok()?;
    }
    let mut q = g();
    let q = q.as_mut()?;
    let track = match q.group_find(&full) {
        Some(gi) => {
            let fi = q.find_file(gi, &full, true)?;
            let g = &mut q.groups[gi];
            g.files[fi].nref += 1;
            Some((g.id, g.files[fi].id))
        }
        None => None,
    };
    Some(QuotaFile {
        f,
        track,
        error: false,
    })
}

impl QuotaFile {
    /// `ftell`
    pub fn ftell(&mut self) -> i64 {
        self.f.stream_position().map_or(-1, |p| p as i64)
    }

    /// `sqlite3_quota_fread`: the whole elements read.
    pub fn fread(&mut self, size: usize, nmemb: usize) -> Vec<u8> {
        let want = size * nmemb;
        let mut buf = vec![0u8; want];
        let mut got = 0;
        while got < want {
            match self.f.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.error = true;
                    break;
                }
            }
        }
        let n = got.checked_div(size).unwrap_or(0) * size;
        buf.truncate(n);
        buf
    }

    /// `sqlite3_quota_fwrite`: the elements written, as many as fit the
    /// quota.
    pub fn fwrite(&mut self, buf: &[u8], size: usize, mut nmemb: usize) -> usize {
        let ofst = self.ftell();
        let mut end = ofst + (size * nmemb) as i64;
        let mut track = None;
        if let Some((gid, fid)) = self.track {
            let cur = g()
                .as_mut()
                .and_then(|q| q.file_by_id(gid, fid).map(|(_, f)| f.size));
            if cur.is_some_and(|c| c < end) {
                if let Some((mut sz_new, limit)) = grow_check(gid, fid, end) {
                    let mut q = g();
                    if let Some((gsize, f)) = q.as_mut().and_then(|q| q.file_by_id(gid, fid)) {
                        if sz_new > limit && limit > 0 {
                            end = limit - *gsize + f.size;
                            nmemb = usize::try_from((end - ofst) / size as i64).unwrap_or(0);
                            end = ofst + (size * nmemb) as i64;
                            sz_new = *gsize - f.size + end;
                        }
                        *gsize = sz_new;
                        f.size = end;
                        track = Some((gid, fid));
                    }
                }
            }
        }
        let want = (size * nmemb).min(buf.len());
        let mut written = 0;
        while written < want {
            match self.f.write(&buf[written..want]) {
                Ok(0) => break,
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.error = true;
                    break;
                }
            }
        }
        let rc = written.checked_div(size).unwrap_or(0);
        // An incomplete write: adjust the file and group sizes.
        if rc < nmemb {
            if let Some((gid, fid)) = track {
                let new_end = (ofst + (size * rc) as i64).max(end);
                if let Some((gsize, f)) = g().as_mut().and_then(|q| q.file_by_id(gid, fid)) {
                    *gsize += new_end - f.size;
                    f.size = new_end;
                }
            }
        }
        rc
    }

    /// `sqlite3_quota_fflush`: 0, or 1 on failure.
    pub fn fflush(&mut self, sync: bool) -> i32 {
        let mut ok = self.f.flush().is_ok();
        if ok && sync {
            ok = self.f.sync_all().is_ok();
        }
        i32::from(!ok)
    }

    /// `sqlite3_quota_fseek`: 0, or -1 on failure.
    pub fn fseek(&mut self, offset: i64, whence: i32) -> i32 {
        let pos = match whence {
            0 => match u64::try_from(offset) {
                Ok(o) => SeekFrom::Start(o),
                Err(_) => return -1,
            },
            1 => SeekFrom::Current(offset),
            _ => SeekFrom::End(offset),
        };
        if self.f.seek(pos).is_ok() {
            0
        } else {
            -1
        }
    }

    /// `sqlite3_quota_rewind`
    pub fn rewind(&mut self) {
        let _ = self.f.seek(SeekFrom::Start(0));
        self.error = false;
    }

    /// `sqlite3_quota_ferror`
    pub fn ferror(&self) -> i32 {
        i32::from(self.error)
    }

    /// `sqlite3_quota_ftruncate`: 0, or -1 on failure (and on an attempt
    /// to grow a tracked file).
    pub fn ftruncate(&mut self, sz_new: i64) -> i32 {
        if let Some((gid, fid)) = self.track {
            if let Some((_, f)) = g().as_mut().and_then(|q| q.file_by_id(gid, fid)) {
                if f.size < sz_new {
                    return -1;
                }
            }
        }
        let Ok(len) = u64::try_from(sz_new) else {
            return -1;
        };
        if self.f.set_len(len).is_err() {
            return -1;
        }
        if let Some((gid, fid)) = self.track {
            if let Some((gsize, f)) = g().as_mut().and_then(|q| q.file_by_id(gid, fid)) {
                *gsize += sz_new - f.size;
                f.size = sz_new;
            }
        }
        0
    }

    /// `sqlite3_quota_file_size`: the tracked size, -1 if untracked.
    pub fn file_size(&self) -> i64 {
        self.track
            .and_then(|(gid, fid)| {
                g().as_mut()
                    .and_then(|q| q.file_by_id(gid, fid).map(|(_, f)| f.size))
            })
            .unwrap_or(-1)
    }

    /// `sqlite3_quota_file_truesize`
    pub fn truesize(&self) -> i64 {
        self.f.metadata().map_or(-1, |m| m.len() as i64)
    }

    /// `sqlite3_quota_file_available`: the bytes from here to the end.
    pub fn available(&mut self) -> i64 {
        let p1 = self.ftell();
        if p1 < 0 {
            return -1;
        }
        let Ok(p2) = self.f.seek(SeekFrom::End(0)) else {
            return -1;
        };
        if self.fseek(p1, 0) != 0 {
            return -1;
        }
        p2 as i64 - p1
    }

    /// `sqlite3_quota_fclose`
    pub fn fclose(self) -> i32 {
        let QuotaFile { f, track, .. } = self;
        drop(f);
        if let Some((gid, fid)) = track {
            if let Some(q) = g().as_mut() {
                q.release(gid, fid);
            }
        }
        0
    }
}

/// Back to no quota VFS (between replayed logs), open files or not.
pub fn reset() {
    if let Some(q) = g().take() {
        sqlite3::os::vfs_unregister(&q.vfs);
    }
}
