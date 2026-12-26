//! The file bridge's answers (proto.rs): the Open Runtime's requests for
//! its apps' files under /data, applied to /data as this process holds it
//! (runtime/open/fs.rs and fileops.rs, written back to Storage by data.rs),
//! and the few requests to Storage the runtime still makes, relayed.
//!
//! Every path of an app's request passes the policy's path rule first
//! (system/sentinel/decide.rs `path_rule`, for the owner and the manifest
//! the request names), as the Sentinel would judge it: another app's names
//! and the runtime's dot files answer ENOENT, /data itself is read-only, and
//! a listing of /data shows only what the app may see. Only a request that
//! names no app (the runtime's own: its settings, the consent answers, the
//! Bluetooth bonds, an uninstalled app's files) reaches all of /data.
use super::data::writeback;
use super::data::writeback::proto as vfs;
use super::decide::{self, Origin, Profile};
use super::fs::Fs;
use super::proto::*;
use super::Message;
use alloc::string::String;
#[path = "../storage/credential/mod.rs"]
mod credential;

/// The runtime sends a replacement in consecutive calls on its sole
/// endpoint. This one private buffer never has a name or enters write-back.
struct Replacement {
    asker: Asker,
    path: String,
    total: usize,
    bytes: alloc::vec::Vec<u8>,
}

pub struct Server {
    /// What HSEND handed to Storage (HREAD or HWRITE), until HTAKE.
    sent: Option<u32>,
    /// A pass of the write-back is owed before the next HSEND.
    owed: bool,
    replacement: Option<Replacement>,
    pub fs: Fs,
    /// This thread's starts (process.rs): in every answer's `arg`.
    pub starts: u32,
    loaded: bool,
    /// Requests answered and refused since start.
    pub served: u32,
    pub refused: u32,
}

/// The answer to the request the bridge was serving when it faulted, sent
/// first when the supervisor has started it again (process.rs).
pub fn after_fault(starts: u32) -> Message {
    answer(Err(EIO)).with_arg(starts)
}

/// A path the bridge serves: /data or a name under it, as fs.rs `normalize`
/// leaves it (absolute, no empty, "." or ".." parts).
fn under_data(path: &str) -> bool {
    let rest = match path.strip_prefix("/data") {
        Some("") => return true,
        Some(r) => r,
        None => return false,
    };
    rest.strip_prefix('/').is_some_and(|r| r.split('/').all(|p| !p.is_empty() && p != "." && p != ".."))
}

/// Who a request is for: an app's owner name and its manifest's origin
/// and text (proto.rs `Paths`); no owner is the runtime itself.
#[derive(PartialEq, Eq)]
pub struct Asker {
    pub owner: String,
    pub origin: u8,
    pub manifest: String,
}
/// May the request's app reach `path` (for writing or not)? The runtime's
/// own requests (no owner) may reach all of /data.
pub fn allowed(a: &Asker, path: &str, write: bool) -> Result<(), i32> {
    if !under_data(path) {
        return Err(ENOENT);
    }
    if a.owner.is_empty() {
        return Ok(());
    }
    let origin = match a.origin {
        0 => Origin::Image,
        1 => Origin::Installed,
        _ => Origin::Other,
    };
    decide::path_rule(&a.owner, &Profile::parse(&a.manifest, origin), path, write)
}

/// Who Storage is told a request about `path` is for, and SHARED if the
/// app reaches the name by its manifest and not as its own (path_rule's
/// `shared`): Storage checks the app's own names itself. The runtime's
/// requests, and those of an owner Storage keeps no name for, name nobody.
fn who_of<'a>(a: &'a Asker, path: &str) -> (&'a str, u32) {
    if a.owner.is_empty() || a.owner.len() > 24 || a.owner.contains(['.', '/']) {
        return ("", 0);
    }
    let name = path.strip_prefix("/data/").unwrap_or("").split('/').next().unwrap_or("");
    (&a.owner, if super::common::covers(&a.owner, name) { 0 } else { vfs::SHARED })
}
/// The high word of the inode number of a file on the volume: apart from
/// those of the files this process holds.
const STORED_INODES: u32 = 1 << 8;
const EXDEV: i32 = -18;
const ENOTDIR: i32 = -20;
const EISDIR: i32 = -21;
fn word_of(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn wide(m: &Message, i: usize) -> u64 {
    word(m, i) as u64 | (word(m, i + 1) as u64) << 32
}

impl Server {
    pub fn new(starts: u32) -> Server {
        Server { sent: None, owed: false, replacement: None, fs: Fs::new(&[]), starts, loaded: false, served: 0, refused: 0 }
    }

    /// The write-back's state, for every answer's `key`.
    fn flags(&self) -> u32 {
        let d = |on: bool, bit: u32| if on { bit } else { 0 };
        d(super::data::kept(), KEPT) | d(super::data::busy(), BUSY) | d(super::data::waiting(), WAITING)
            | d(super::data::wanted(), WANTED) | d(self.loaded, LOADED)
    }

    pub fn handle(&mut self, m: &Message, win: &mut [u8]) -> Message {
        if m.op != REPLACE || word(m, 0) == 0 {
            self.replacement = None;
        }
        let mut r = self.answer(m, win);
        if r.op != 0 {
            self.replacement = None;
        }
        if r.op == 0 {
            self.served = self.served.wrapping_add(1);
        } else {
            self.refused = self.refused.wrapping_add(1);
        }
        r.key = self.flags();
        r.arg = self.starts;
        r
    }

    fn answer(&mut self, m: &Message, win: &mut [u8]) -> Message {
        match m.op {
            STATE => answer(Ok(0)),
            LOAD => {
                let (files, status) = super::data::load_counted(&mut self.fs);
                self.loaded = true;
                if m.value == 1 && status == 0 {
                    let _ = super::data::direct(&mut self.fs, vfs::HCLOSE, 0, 0, 0, 0, b"", b"", b"", &[], &mut []);
                }
                with_words(answer(Ok(files as u32)), &[status as u32])
            }
            // (Not while Storage works on an app's read or write: the pass
            // would wait for it, and the runtime with it.)
            PASS => {
                if !super::data::job_busy() {
                    super::data::flush(&mut self.fs);
                    self.owed = false;
                }
                answer(Ok(0))
            }
            SYNC => answer(Ok(super::data::sync(&mut self.fs) as u32)),
            ANSWER => {
                // A sync asked of an earlier start of this bridge is lost with it.
                if m.value >> 24 != self.starts & 0xff {
                    return with_words(answer(Ok(1)), &[EIO as u32]);
                }
                match super::data::answer(m.value & 0xff_ffff, m.arg as usize) {
                    Some(e) => with_words(answer(Ok(1)), &[e as u32]),
                    None => answer(Ok(0)),
                }
            }
            STAT | READ | CREATE | WRITE | REPLACE | RESIZE | MKDIR | UNLINK | RENAME | LIST | STORED | FSYNC | OPEN | STATFS => self.file(m, win),
            HREAD | HWRITE | HRESIZE | HSTAT | HCLOSE => self.by_handle(m, win),
            HSEND if self.owed && super::data::busy() => answer(Ok(0)),
            HSEND => {
                let (h, len) = (wide(m, 0), m.arg as usize);
                let sent = match m.value {
                    HREAD => super::data::direct_send(vfs::READ, vfs::HANDLE, wide(m, 2), (word(m, 4) as usize).min(DATA_MAX) as u32, 0, h, &[]),
                    HWRITE if len <= DATA_MAX => {
                        let flags = vfs::HANDLE | if word(m, 5) != 0 { vfs::APPEND } else { 0 };
                        super::data::direct_send(vfs::WRITE, flags, wide(m, 2), 0, word(m, 4), h, &win[..len])
                    }
                    _ => return answer(Err(EINVAL)),
                };
                // The write-back takes its turn between two of these.
                self.owed |= sent && super::data::busy();
                self.sent = sent.then_some(m.value);
                answer(Ok(sent as u32))
            }
            HTAKE => {
                let Some((r, data)) = super::data::direct_take() else { return answer(Ok(0)) };
                let what = self.sent.take();
                if r.status != 0 {
                    return answer(Err(r.status));
                }
                match what {
                    Some(HREAD) => {
                        let n = data.len().min(DATA_MAX);
                        win[..n].copy_from_slice(&data[..n]);
                        with_words(answer(Ok(1)), &[n as u32])
                    }
                    Some(HWRITE) if data.len() == 16 => with_words(answer(Ok(1)), &[r.value as u32, word_of(&data, 0), word_of(&data, 4), word_of(&data, 8), word_of(&data, 12)]),
                    _ => answer(Err(EIO)),
                }
            }
            RELAY => self.relay(m, win),
            SECTORS => self.sectors(m, win),
            // A page-in's read, made while the Open Runtime serves on: the
            // bridge waits for nothing here (data.rs `app_send`, `app_take`).
            NOTES => answer(Ok(take_notes(win) as u32)),
            SECTORS_SEND if m.arg == 0 || m.arg > 128 || m.value & (vfs::VFS | SLOT | HASH) != 0 => answer(Err(EINVAL)),
            SECTORS_SEND => answer(Ok(super::data::app_send(m.value, m.arg) as u32)),
            SECTORS_TAKE => {
                let mut bytes = alloc::vec::Vec::new();
                match super::data::app_take(&mut bytes) {
                    None => answer(Ok(0)),
                    Some(true) if bytes.len() <= win.len() => {
                        win[..bytes.len()].copy_from_slice(&bytes);
                        with_words(answer(Ok(1)), &[bytes.len() as u32])
                    }
                    Some(_) => answer(Ok(2)),
                }
            }
            UPDATE => self.update(m, win),
            #[cfg(files_fault_probe)]
            PROBE_FAULT => panic!("the file bridge's fault probe"),
            _ => answer(Err(EINVAL)),
        }
    }

    /// A request about a path, for the app (or the runtime) it names.
    fn file(&mut self, m: &Message, win: &mut [u8]) -> Message {
        // The names are copied out first: answers go back through the window.
        let Some((a, path, to, at, len)) = take(win, m.arg as usize).map(|(p, data)| {
            let a = Asker { owner: String::from(p.owner), origin: p.origin, manifest: String::from(p.manifest) };
            (a, String::from(p.path), String::from(p.path2), data.as_ptr() as usize - win.as_ptr() as usize, data.len())
        }) else {
            return answer(Err(EINVAL));
        };
        let write = !matches!(m.op, STAT | READ | LIST | FSYNC | STATFS) && (m.op != OPEN || m.value & (OPEN_MAKE | OPEN_EMPTY | OPEN_WRITE) != 0);
        let check = if m.op == FSYNC && path.is_empty() { Ok(()) } else { allowed(&a, &path, write) };
        if let Err(e) = check.and_then(|()| if m.op == RENAME { allowed(&a, &to, true) } else { Ok(()) }) {
            return answer(Err(e));
        }
        let runtime = a.owner.is_empty();
        if m.op == STATFS {
            return self.space(&a);
        }
        // An app's files are Storage's to hold, not this process's: only
        // the system's own names (and everything, with no data volume) are
        // in `fs` here.
        let here = |p: &str| writeback::resident(p) || !super::data::kept();
        if m.op == RENAME && here(&path) != here(&to) {
            return answer(Err(EXDEV));
        }
        if m.op != FSYNC && !here(&path) {
            return self.stored(m, &a, &path, &to, (at, len), win);
        }
        if m.op == OPEN {
            return answer(Ok(0));
        }
        let data = &win[at..at + len];
        match m.op {
            STAT => match self.fs.stat(&path) {
                Some(s) => with_words(answer(Ok(0)), &[s.mode, s.size as u32, (s.size >> 32) as u32, s.mtime, s.inode as u32, (s.inode >> 32) as u32]),
                None => answer(Err(ENOENT)),
            },
            READ => {
                if let Some(size) = self.fs.remote_size(&path) {
                    let off = wide(m, 0);
                    if off >= size {
                        answer(Ok(0))
                    } else {
                        match super::data::read_chunk(&mut self.fs, &path, off, DATA_MAX) {
                            Ok(bytes) => {
                                win[..bytes.len()].copy_from_slice(&bytes);
                                answer(Ok(bytes.len() as u32))
                            }
                            Err(e) => answer(Err(e)),
                        }
                    }
                } else {
                    match self.fs.read_at(&path, wide(m, 0), DATA_MAX) {
                        Some(bytes) => {
                            win[..bytes.len()].copy_from_slice(&bytes);
                            answer(Ok(bytes.len() as u32))
                        }
                        None => answer(Err(EIO)),
                    }
                }
            }
            CREATE => match self.fs.create(&path, m.value & 1 != 0, m.value & 2 != 0, word(m, 0)) {
                true => answer(Ok(0)),
                false => answer(Err(ENOENT)),
            },
            WRITE => {
                match super::data::write_at(&mut self.fs, &path, wide(m, 0), word(m, 3) != 0, data, word(m, 2)) {
                    Ok(w) => with_words(answer(Ok(w.end as u32)), &[(w.end >> 32) as u32, w.count as u32]),
                    Err(e) => answer(Err(e)),
                }
            }
            REPLACE => {
                let offset = word(m, 0) as usize;
                let total = m.value as usize;
                if total as u64 > super::vma::FILE_MAX {
                    return answer(Err(super::vma::EFBIG));
                }
                if offset > total || data.len() > total - offset || (data.is_empty() && total != 0) {
                    return answer(Err(EINVAL));
                }
                let mut staged = match self.replacement.take() {
                    Some(s) if s.asker == a && s.path == path && s.total == total && s.bytes.len() == offset => s,
                    None if offset == 0 => {
                        let mut bytes = alloc::vec::Vec::new();
                        if bytes.try_reserve_exact(total).is_err() {
                            return answer(Err(super::vma::ENOSPC));
                        }
                        Replacement { asker: a, path, total, bytes }
                    }
                    _ => return answer(Err(EINVAL)),
                };
                staged.bytes.extend_from_slice(data);
                if staged.bytes.len() == total {
                    answer(self.fs.publish(&staged.path, staged.bytes, word(m, 1), || Ok(())).map(|_| 0))
                } else {
                    self.replacement = Some(staged);
                    answer(Ok(0))
                }
            }
            RESIZE => answer(super::data::resize(&mut self.fs, &path, wide(m, 0), word(m, 2)).map(|()| 0)),
            MKDIR => answer(self.fs.mkdir(&path).map(|()| 0)),
            UNLINK => answer(self.fs.unlink(&path, m.value == 1).map(|()| 0)),
            RENAME => {
                if let Err(e) = super::data::materialize(&mut self.fs, &path) {
                    return answer(Err(e));
                }
                answer(self.fs.rename(&path, &to).map(|()| 0))
            }
            LIST => {
                // A listing of /data shows an app only what it may reach.
                let mine = |name: &str| path != "/data" || allowed(&a, &alloc::format!("/data/{}", name), false).is_ok();
                let mut names = self.fs.list(&path);
                if path == "/data" && super::data::kept() {
                    // The system's names are here, the apps' on the volume.
                    names.retain(|(n, _)| writeback::system_name(n));
                    let (who, flags) = who_of(&a, "");
                    match self.names(b"", who.as_bytes(), flags | vfs::SHARED, win) {
                        Ok(stored) => names.extend(stored.into_iter().filter(|(n, _)| !writeback::system_name(n))),
                        Err(e) => return answer(Err(e)),
                    }
                    names.sort();
                }
                let names: alloc::vec::Vec<(String, bool)> = names.into_iter().filter(|(n, _)| mine(n)).collect();
                let mut at = 0;
                let mut next = 0;
                for (k, (name, dir)) in names.iter().enumerate().skip(m.value as usize) {
                    if !put_name(&mut win[..DATA_MAX], &mut at, name, *dir) {
                        next = k as u32;
                        break;
                    }
                }
                with_words(answer(Ok(next)), &[at as u32])
            }
            STORED if runtime => answer(Ok(self.fs.saved(&path, data) as u32)),
            STORED => answer(Err(ENOENT)),
            FSYNC => {
                let scope = if path.is_empty() { None } else { Some(path.as_str()) };
                match super::data::fsync(&mut self.fs, &(), scope, word(m, 2) as usize, wide(m, 0)) {
                    super::data::Sync::Now(e) => with_words(answer(Ok(0)), &[e as u32]),
                    super::data::Sync::Later(id) => with_words(answer(Ok(1)), &[(self.starts & 0xff) << 24 | (id & 0xff_ffff)]),
                }
            }
            _ => answer(Err(EINVAL)),
        }
    }

    /// What the app may still store. Storage counts it for `who`; an owner
    /// it is told nothing of (`who_of`) is found by its name's path.
    fn space(&mut self, a: &Asker) -> Message {
        if !super::data::kept() {
            return with_words(answer(Ok(0)), &[0; 4]);
        }
        let mut out = [0u8; 32];
        let (who, _) = who_of(a, "");
        match super::data::direct(&mut self.fs, vfs::STATFS, 0, 0, 0, 0, a.owner.as_bytes(), b"", who.as_bytes(), &[], &mut out) {
            Ok((_, 32)) => with_words(answer(Ok(0)), &[word_of(&out, 0), word_of(&out, 4), word_of(&out, 8), word_of(&out, 12)]),
            Ok(_) => answer(Err(EIO)),
            Err(e) => answer(Err(e)),
        }
    }

    /// A request about an app's path: the file is on the volume, and
    /// Storage answers for it, told which app asks (`who_of`), so that its
    /// own check of the app's names and the app's quota stand behind the
    /// policy's path rule, which `file` has applied already.
    fn stored(&mut self, m: &Message, a: &Asker, path: &str, to: &str, data: (usize, usize), win: &mut [u8]) -> Message {
        let rel = |p: &str| p.strip_prefix("/data/").unwrap_or("").as_bytes().to_vec();
        let (who, shared) = who_of(a, path);
        let (p, who) = (rel(path), who.as_bytes());
        let mut small = [0u8; 32];
        let stat = |d: &[u8]| {
            let w = |k: usize| u32::from_le_bytes(d[k..k + 4].try_into().unwrap());
            [w(0), w(8), w(12), w(16), w(24), STORED_INODES]
        };
        match m.op {
            STAT => match super::data::direct(&mut self.fs, vfs::STAT, shared, 0, 0, 0, &p, b"", who, &[], &mut small) {
                Ok((_, 32)) => with_words(answer(Ok(0)), &stat(&small)),
                Ok(_) => answer(Err(EIO)),
                Err(e) => answer(Err(e)),
            },
            OPEN => {
                let bit = |b: u32, f: u32| if m.value & b != 0 { f } else { 0 };
                let flags = shared | bit(OPEN_MAKE, vfs::CREATE) | bit(OPEN_EMPTY, vfs::TRUNC) | bit(OPEN_NEW, vfs::EXCL) | bit(OPEN_READ, vfs::WANT_READ) | bit(OPEN_WRITE, vfs::WANT_WRITE);
                match super::data::direct(&mut self.fs, vfs::HOPEN, flags, 0, 0o644, word(m, 0), &p, b"", who, &[], &mut small) {
                    Ok((r, 32)) => {
                        let s = stat(&small);
                        with_words(answer(Ok(1)), &[r.value as u32, (r.value >> 32) as u32, s[0], s[1], s[2], s[3], s[4], s[5]])
                    }
                    Ok(_) => answer(Err(EIO)),
                    Err(e) => answer(Err(e)),
                }
            }
            READ => match super::data::direct(&mut self.fs, vfs::READ, shared, wide(m, 0), DATA_MAX as u32, 0, &p, b"", who, &[], &mut win[..DATA_MAX]) {
                Ok((_, n)) => answer(Ok(n as u32)),
                Err(e) => answer(Err(e)),
            },
            // open() by path, for a caller that keeps no handle.
            CREATE => {
                let flags = shared | if m.value & 1 != 0 { vfs::CREATE } else { 0 } | if m.value & 2 != 0 { vfs::TRUNC | vfs::WANT_WRITE } else { 0 };
                match super::data::direct(&mut self.fs, vfs::HOPEN, flags, 0, 0o644, word(m, 0), &p, b"", who, &[], &mut small) {
                    Ok((r, _)) => {
                        let _ = super::data::direct(&mut self.fs, vfs::HCLOSE, vfs::HANDLE, 0, 0, 0, &r.value.to_le_bytes(), b"", b"", &[], &mut small);
                        answer(Ok(0))
                    }
                    Err(_) => answer(Err(ENOENT)),
                }
            }
            WRITE => {
                let flags = shared | vfs::WRITE_RESULT | if word(m, 3) != 0 { vfs::APPEND } else { 0 };
                let (at, len) = data;
                if len == 0 {
                    return match super::data::direct(&mut self.fs, vfs::STAT, shared, 0, 0, 0, &p, b"", who, &[], &mut small) {
                        Ok(_) => with_words(answer(Ok(word(m, 0))), &[word(m, 1), 0]),
                        Err(_) => answer(Err(EIO)),
                    };
                }
                match super::data::direct(&mut self.fs, vfs::WRITE, flags, wide(m, 0), 0o644, word(m, 2), &p, b"", who, &win[at..at + len], &mut small) {
                    Ok((r, 16)) => with_words(answer(Ok(word_of(&small, 0))), &[word_of(&small, 4), r.value as u32]),
                    Ok(_) => answer(Err(EIO)),
                    Err(e) => answer(Err(e)),
                }
            }
            // A whole-file replacement goes to Storage as it comes, which
            // shows it under its name only when the last piece is there.
            REPLACE => {
                let (offset, total) = (word(m, 0) as usize, m.value as usize);
                let (at, len) = data;
                if offset > total || len > total - offset || (len == 0 && total != 0) {
                    return answer(Err(EINVAL));
                }
                if offset == 0 && super::data::staging() {
                    // Storage stages one file at a time: the write-back's first.
                    super::data::sync(&mut self.fs);
                }
                let flags = shared | vfs::FORCE | if offset == 0 { vfs::FIRST } else { 0 } | if offset + len == total { vfs::LAST } else { 0 };
                answer(super::data::direct(&mut self.fs, vfs::PUT, flags, offset as u64, 0o644, word(m, 1), &p, b"", who, &win[at..at + len], &mut small).map(|_| 0))
            }
            RESIZE => answer(super::data::direct(&mut self.fs, vfs::TRUNCATE, shared, wide(m, 0), 0, word(m, 2), &p, b"", who, &[], &mut small).map(|_| 0)),
            MKDIR => answer(super::data::direct(&mut self.fs, vfs::MKDIR, shared, 0, 0o755, 0, &p, b"", who, &[], &mut small).map(|_| 0)),
            UNLINK => {
                // unlink() is for files and rmdir() for folders; Storage has one request.
                let dir = match super::data::direct(&mut self.fs, vfs::STAT, shared, 0, 0, 0, &p, b"", who, &[], &mut small) {
                    Ok(_) => stat(&small)[0] & 0xf000 == 0x4000,
                    Err(e) => return answer(Err(e)),
                };
                if dir != (m.value == 1) {
                    return answer(Err(if dir { EISDIR } else { ENOTDIR }));
                }
                answer(super::data::direct(&mut self.fs, vfs::REMOVE, shared, 0, 0, 0, &p, b"", who, &[], &mut small).map(|_| 0))
            }
            // One request, one transaction: the new name has the old file
            // or the new one after a power cut, never neither.
            RENAME => answer(super::data::direct(&mut self.fs, vfs::RENAME, shared | who_of(a, to).1, 0, 0, 0, &p, &rel(to), who, &[], &mut small).map(|_| 0)),
            LIST => {
                let names = match self.names(&p, who, shared, win) {
                    Ok(n) => n,
                    Err(e) => return answer(Err(e)),
                };
                let (mut at, mut next) = (0, 0);
                for (k, (name, dir)) in names.iter().enumerate().skip(m.value as usize) {
                    if !put_name(&mut win[..DATA_MAX], &mut at, name, *dir) {
                        next = k as u32;
                        break;
                    }
                }
                with_words(answer(Ok(next)), &[at as u32])
            }
            // Is the file exactly this? (The runtime's own question.)
            STORED if a.owner.is_empty() => {
                let (at, len) = data;
                let want = win[at..at + len].to_vec();
                let same = matches!(super::data::direct(&mut self.fs, vfs::READ, 0, 0, DATA_MAX as u32, 0, &p, b"", b"", &[], &mut win[..DATA_MAX]), Ok((_, n)) if n < DATA_MAX && win[..n] == want[..]);
                answer(Ok(same as u32))
            }
            STORED => answer(Err(ENOENT)),
            _ => answer(Err(EINVAL)),
        }
    }

    /// The names in a folder on the volume, as `who` may see them.
    fn names(&mut self, path: &[u8], who: &[u8], flags: u32, win: &mut [u8]) -> Result<alloc::vec::Vec<(String, bool)>, i32> {
        let mut names = alloc::vec::Vec::new();
        let mut cookie = 0;
        loop {
            let (r, n) = super::data::direct(&mut self.fs, vfs::LIST, flags, cookie, 0, 0, path, b"", who, &[], &mut win[..DATA_MAX])?;
            let mut at = 0;
            while let Some((e, to)) = vfs::entry(&win[..n], at) {
                at = to;
                if let Ok(name) = core::str::from_utf8(e.name) {
                    names.push((String::from(name), e.mode & 0xf000 == 0x4000));
                }
            }
            if !r.more {
                return Ok(names);
            }
            cookie = r.value;
        }
    }

    /// A request about a file Storage has open (OPEN's handle). The handle
    /// is Storage's own, checked there; the Open Runtime keeps each with the
    /// descriptor of the app that opened it.
    fn by_handle(&mut self, m: &Message, win: &mut [u8]) -> Message {
        let h = wide(m, 0).to_le_bytes();
        let mut small = [0u8; 32];
        let len = m.arg as usize;
        match m.op {
            HREAD => {
                let want = (word(m, 4) as usize).min(DATA_MAX) as u32;
                match super::data::direct(&mut self.fs, vfs::READ, vfs::HANDLE, wide(m, 2), want, 0, &h, b"", b"", &[], &mut win[..DATA_MAX]) {
                    Ok((_, n)) => answer(Ok(n as u32)),
                    Err(e) => answer(Err(e)),
                }
            }
            HWRITE if len > DATA_MAX => answer(Err(EINVAL)),
            HWRITE => {
                let flags = vfs::HANDLE | if word(m, 5) != 0 { vfs::APPEND } else { 0 };
                match super::data::direct(&mut self.fs, vfs::WRITE, flags, wide(m, 2), 0, word(m, 4), &h, b"", b"", &win[..len], &mut small) {
                    Ok((r, 16)) => with_words(answer(Ok(r.value as u32)), &[word_of(&small, 0), word_of(&small, 4), word_of(&small, 8), word_of(&small, 12)]),
                    Ok(_) => answer(Err(EIO)),
                    Err(e) => answer(Err(e)),
                }
            }
            HRESIZE => answer(super::data::direct(&mut self.fs, vfs::TRUNCATE, vfs::HANDLE, wide(m, 2), 0, word(m, 4), &h, b"", b"", &[], &mut small).map(|_| 0)),
            HSTAT => match super::data::direct(&mut self.fs, vfs::STAT, vfs::HANDLE, 0, 0, 0, &h, b"", b"", &[], &mut small) {
                Ok((_, 32)) => {
                    let w = |k: usize| word_of(&small, k);
                    with_words(answer(Ok(0)), &[w(0), w(8), w(12), w(16), w(24), STORED_INODES])
                }
                Ok(_) => answer(Err(EIO)),
                Err(e) => answer(Err(e)),
            },
            HCLOSE => answer(super::data::direct(&mut self.fs, vfs::HCLOSE, vfs::HANDLE, 0, 0, 0, &h, b"", b"", &[], &mut small).map(|_| 0)),
            _ => answer(Err(EINVAL)),
        }
    }

    /// A request for Storage's filesystem server the runtime may still make
    /// (the volume key at boot, the eMMC facts, the app store's tag), copied
    /// into Storage's window and its answer back. Anything else, a path or
    /// an app named, is refused: /data's files are reached only above.
    fn relay(&mut self, m: &Message, win: &mut [u8]) -> Message {
        let n = (m.arg as usize).min(vfs::WINDOW).min(win.len());
        let Some((r, parts)) = vfs::decode(win, n) else { return answer(Err(EINVAL)) };
        use credential::wire::*;
        if matches!(r.op, VAULT_WRAP | VAULT_UNWRAP | VAULT_EPOCH | VAULT_LOCK | VAULT_REWRAP | VAULT_VALIDATE) {
            let mut frame = [0u8; MAX_REQUEST];
            if n > frame.len() {
                credential::wipe(win);
                return answer(Err(EINVAL));
            }
            frame[..n].copy_from_slice(&win[..n]);
            if !relay_allowed(&frame, n) {
                credential::wipe(&mut frame);
                credential::wipe(win);
                return answer(Err(EINVAL));
            }
            let decoded = credential::wire::decode(&frame, n).expect("validated credential request");
            let expected = match decoded.op { VAULT_WRAP | VAULT_REWRAP => credential::SEALED_BYTES, VAULT_UNWRAP => credential::KEY_BYTES, _ => 0 };
            let epoch = decoded.epoch;
            super::data::settle();
            let storage = super::data::storage_window();
            credential::wipe(storage);
            storage[..n].copy_from_slice(&frame[..n]);
            credential::wipe(&mut frame);
            let mut len = 0;
            let a = super::data::call_encoded(n, &mut len);
            credential::wipe(win);
            let valid = a.status == 0 && a.value == 0 && !a.more && len == expected
                && a.epoch != 0 && (epoch == 0 || a.epoch == epoch);
            if valid { win[vfs::REPLY..vfs::REPLY+len].copy_from_slice(&storage[vfs::REPLY..vfs::REPLY+len]); }
            credential::wipe(storage);
            return if valid { with_words(answer(Ok(0)), &[0, a.epoch, 0, 0, 0, len as u32]) }
                else { answer(Err(if a.status != 0 { a.status } else { EIO })) };
        }
        if !matches!(r.op, vfs::UNLOCK | vfs::DISK_INFO | vfs::APPS_SEAL | vfs::APPS_CHECK) || parts[..3].iter().any(|&(start, end)| end != start) {
            return answer(Err(EINVAL));
        }
        super::data::settle();
        let storage = super::data::storage_window();
        storage[..n].copy_from_slice(&win[..n]);
        let mut len = 0;
        let a = super::data::call_encoded(n, &mut len);
        let len = len.min(vfs::WINDOW - vfs::REPLY).min(win.len() - vfs::REPLY);
        win[vfs::REPLY..vfs::REPLY + len].copy_from_slice(&storage[vfs::REPLY..vfs::REPLY + len]);
        with_words(answer(Ok(0)), &[a.status as u32, a.epoch, a.value as u32, (a.value >> 32) as u32, a.more as u32, len as u32])
    }

    /// Sectors of the installed apps' extent (Runtime's APPSTORE), through
    /// Storage's window and this one; never a filesystem request (vfsproto's
    /// VFS bit) nor the inactive boot slot (SLOT, HASH): updates are this
    /// process's own work (`update`).
    fn sectors(&mut self, m: &Message, win: &mut [u8]) -> Message {
        let op = word(m, 0);
        if !matches!(op, crate::protocol::GET | crate::protocol::EXECUTE) || m.value & (vfs::VFS | SLOT | HASH) != 0 {
            return answer(Err(EINVAL));
        }
        let bytes = (m.arg.min(128) as usize * 512).min(win.len());
        let moved = bytes > 0;
        super::data::settle();
        let storage = super::data::storage_window();
        if moved && op == crate::protocol::EXECUTE {
            storage[..bytes].copy_from_slice(&win[..bytes]);
        }
        let r = super::data::app_call(op, m.value, m.arg);
        if moved && op == crate::protocol::GET && r.op == crate::protocol::OK {
            win[..bytes].copy_from_slice(&storage[..bytes]);
        }
        with_words(answer(Ok(0)), &[r.op, r.value, r.arg])
    }

    /// A full-system update's step into the inactive boot slot (UPDATE),
    /// asked by the runtime alone (no app named): the slot's facts, its
    /// read-back hash, or a staged piece, which this process reads from its
    /// own /data, removes and writes there itself. Runtime's answer.
    fn update(&mut self, m: &Message, win: &mut [u8]) -> Message {
        use crate::protocol::{EXECUTE, GET};
        let Some((owner, path)) = take(win, m.arg as usize).map(|(p, _)| (!p.owner.is_empty(), String::from(p.path))) else {
            return answer(Err(EINVAL));
        };
        if owner {
            return answer(Err(EPERM));
        }
        let (first, count) = (word(m, 0), word(m, 1));
        let mut sectors = 0;
        let r = match m.value {
            UPDATE_INFO => super::data::app_call(GET, SLOT, 0),
            UPDATE_HASH if first < HASH => super::data::app_call(EXECUTE, SLOT | HASH | first, count),
            UPDATE_WRITE if first < HASH && UPDATERS.contains(&path.as_str()) => {
                let Some(data) = self.fs.with(&path, |d| d.to_vec()) else { return answer(Err(ENOENT)) };
                if data.is_empty() || data.len() > 128 * 512 || (count != 0 && count as usize != data.len()) {
                    return answer(Err(EINVAL));
                }
                let n = data.len().div_ceil(512);
                sectors = n as u32;
                let _ = self.fs.unlink(&path, false);
                super::data::settle();
                let storage = super::data::storage_window();
                storage[..data.len()].copy_from_slice(&data);
                storage[data.len()..n * 512].fill(0);
                super::data::app_call(EXECUTE, SLOT | first, n as u32)
            }
            _ => return answer(Err(EINVAL)),
        };
        with_words(answer(Ok(sectors)), &[r.op, r.value, r.arg])
    }
}

/// The bridge's log lines not yet taken (process.rs `log!`): one process,
/// one thread, so a plain buffer. Full, the newest line is dropped.
static mut NOTES_BUF: [u8; 1024] = [0; 1024];
static mut NOTES_LEN: usize = 0;
/// Keep a log line for the Open Runtime (`NOTES`).
pub fn note(args: core::fmt::Arguments) {
    struct W;
    impl core::fmt::Write for W {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let (buf, len) = unsafe { (&mut *core::ptr::addr_of_mut!(NOTES_BUF), &mut *core::ptr::addr_of_mut!(NOTES_LEN)) };
            let k = s.len().min(buf.len() - *len);
            buf[*len..*len + k].copy_from_slice(&s.as_bytes()[..k]);
            *len += k;
            Ok(())
        }
    }
    let _ = core::fmt::write(&mut W, args);
    let _ = core::fmt::Write::write_str(&mut W, "\n");
}
/// The lines kept, into `win`: their length. Taken: kept no more.
fn take_notes(win: &mut [u8]) -> usize {
    let (buf, len) = unsafe { (&*core::ptr::addr_of!(NOTES_BUF), &mut *core::ptr::addr_of_mut!(NOTES_LEN)) };
    let n = (*len).min(win.len());
    win[..n].copy_from_slice(&buf[..n]);
    *len = 0;
    n
}
