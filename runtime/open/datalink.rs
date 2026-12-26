//! The Open Runtime's side of the file bridge (component 29, services/files),
//! on AArch64: what data.rs is on AArch32, as requests (services/files/
//! proto.rs) to the process that runs data.rs and holds /data.
//!
//! This process holds no Storage capability: it maps neither Storage's
//! window nor /data's files, and Runtime takes no Storage request from it.
//! It forwards an app's file calls under /data (vfs.rs), naming the app (its
//! owner and the manifest it runs under), and the bridge applies the
//! policy's path rule to them before it touches /data. The background
//! write-back runs there, one pass per pass of this loop (`flush`); an
//! app's fsync waits as before (Wait::Sync), its answer asked for each pass.
//! What is still this process's goes through the bridge, which relays it to
//! Storage: the volume key at boot (UNLOCK, DISK_INFO) and the installed
//! apps' extent and its tag (volume.rs: SECTORS, APPS_SEAL, APPS_CHECK).
//! Full-system updates (update.rs) are the bridge's own work: it writes the
//! staged pieces it holds into the inactive boot slot (`update`).
//!
//! The names are data.rs's, so mod.rs, syscall.rs, device.rs, power.rs,
//! guard.rs, appstore.rs and update.rs call them as they do on AArch32.
use super::fileops::Written;
use super::fs::{Stat, S_IFDIR, S_IFMT};
use super::{Files, Who};
use crate::protocol::Message;
use alloc::string::String;
use alloc::vec::Vec;

#[path = "../../services/files/proto.rs"]
pub mod proto;
use proto::*;
#[path = "../../services/storage/writeback.rs"]
pub mod writeback;
use writeback::proto::{encode_raw, Req, REPLY};
use writeback::Reply;

pub const DIR: &str = "/data";

/// How requests travel: the bridge's endpoint and the shared window on the
/// phone, the bridge's own code in memory on a host (tests/integration).
pub trait Link {
    fn call(&mut self, m: Message) -> Message;
    fn window(&mut self) -> &mut [u8];
}

#[cfg(target_os = "none")]
mod wire {
    use super::proto::WINDOW;
    use crate::protocol::Message;
    /// supervisor.c OPEN_SLOT_FILES, sys.rs FILES_WINDOW.
    const SLOT: u32 = 27;
    pub struct Wire;
    impl super::Link for Wire {
        fn call(&mut self, m: Message) -> Message {
            m.call(SLOT)
        }
        fn window(&mut self) -> &mut [u8] {
            unsafe { core::slice::from_raw_parts_mut(super::super::sys::FILES_WINDOW as *mut u8, WINDOW) }
        }
    }
    pub fn with<R>(f: impl FnOnce(&mut dyn super::Link) -> R) -> R {
        f(&mut Wire)
    }
}
#[cfg(target_os = "none")]
use wire::with;

#[cfg(not(target_os = "none"))]
pub mod host {
    use std::cell::RefCell;
    std::thread_local!(static LINK: RefCell<Option<Box<dyn super::Link>>> = RefCell::new(None));
    /// This thread's bridge (each host test has its own phone).
    pub fn set(link: Box<dyn super::Link>) {
        LINK.with(|l| *l.borrow_mut() = Some(link));
        *super::state() = super::FRESH;
    }
    pub fn with<R>(f: impl FnOnce(&mut dyn super::Link) -> R) -> R {
        LINK.with(|l| f(l.borrow_mut().as_mut().expect("no file bridge on this thread").as_mut()))
    }
}
#[cfg(not(target_os = "none"))]
use host::with;

/// What this side keeps (single-threaded, as the Open Runtime is).
struct State {
    /// The write-back's state in the last answer (proto.rs KEPT ...).
    flags: u32,
    /// The bridge's starts in the last answer; a new number is a restart.
    starts: u32,
    /// Restarts seen (EIO answers to the request in flight).
    restarts: u32,
    /// /data was loaded (`load`), so a restarted bridge loads it again.
    loaded: bool,
    /// Apps' reads and writes of open files that Storage works on while
    /// the loop serves other calls (`submit`), oldest first.
    jobs: Vec<Entry>,
    next_job: u32,
}
const FRESH: State = State { flags: 0, starts: 0, restarts: 0, loaded: false, jobs: Vec::new(), next_job: 0 };
#[cfg(target_os = "none")]
struct Shared(core::cell::UnsafeCell<State>);
#[cfg(target_os = "none")]
unsafe impl core::marker::Sync for Shared {}
#[cfg(target_os = "none")]
static STATE: Shared = Shared(core::cell::UnsafeCell::new(FRESH));
#[cfg(target_os = "none")]
fn state() -> &'static mut State {
    unsafe { &mut *STATE.0.get() }
}
#[cfg(not(target_os = "none"))]
fn state() -> &'static mut State {
    std::thread_local!(static STATE: core::cell::UnsafeCell<State> = const { core::cell::UnsafeCell::new(FRESH) });
    STATE.with(|s| unsafe { &mut *s.get() })
}

fn window<R>(f: impl FnOnce(&mut [u8]) -> R) -> R {
    with(|l| f(l.window()))
}
fn raw(m: Message) -> Message {
    let r = with(|l| l.call(m));
    state().flags = r.key;
    r
}
/// One request. When the answer says the bridge has started again since the
/// last one (it faulted, the supervisor started it alone; this request, the
/// one it was serving, is EIO), /data is read into it again before anything
/// else is asked: what was not yet written back when it faulted is lost,
/// what fsync said was stored is not.
fn call(m: Message) -> Message {
    let r = raw(m);
    // An error: what the bridge logged about it (it has no log page).
    if r.op != 0 && m.op != NOTES {
        let n = raw(request(NOTES, 0, 0, &[])).value as usize;
        if n > 0 {
            window(|win| {
                for line in String::from_utf8_lossy(&win[..n.min(win.len())]).lines() {
                    crate::log!("files: {}", line);
                }
            });
        }
    }
    let s = state();
    if r.arg != s.starts {
        let first = s.starts == 0;
        s.starts = r.arg;
        if !first {
            s.restarts = s.restarts.wrapping_add(1);
            let again = if s.loaded { Some(raw(request(LOAD, 0, 0, &[]))) } else { None };
            note_restart(s.restarts, again.map(|a| (a.value, word(&a, 0) as i32)));
        }
    }
    r
}
#[cfg(target_os = "none")]
fn note_restart(n: u32, again: Option<(u32, i32)>) {
    match again {
        Some((files, status)) => crate::log!("files: the file bridge faulted and was started again ({} since boot): that request failed (EIO); /data read again: {} saved files, status {}", n, files, status),
        None => crate::log!("files: the file bridge faulted and was started again ({} since boot): that request failed (EIO)", n),
    }
}
#[cfg(not(target_os = "none"))]
fn note_restart(n: u32, again: Option<(u32, i32)>) {
    crate::log!("files: the file bridge faulted and was started again ({} since boot): that request failed (EIO); /data read again: {:?}", n, again);
}
/// The bridge's start count in its last answer (0 before any answer).
pub fn starts() -> u32 {
    state().starts
}
/// Times the bridge was started again after a fault.
pub fn restarts() -> u32 {
    state().restarts
}
/// Emulator test images only: make the bridge fault on a request (proto.rs
/// PROBE_FAULT). What that request got.
#[cfg(any(files_fault_probe, not(target_os = "none")))]
pub fn probe_fault() -> i32 {
    call(request(PROBE_FAULT, 0, 0, &[])).op as i32
}

/// A request about `path` (and `path2`) for `who`, with `data`.
fn about(op: u32, who: &Who, path: &str, path2: &str, data: &[u8], value: u32, w: &[u32]) -> Message {
    let p = Paths { owner: &who.owner, origin: who.origin, manifest: &who.manifest, path, path2 };
    match window(|win| put(win, &p, data)) {
        Some(n) => call(request(op, value, n as u32, w)),
        None => proto::answer(Err(ENAMETOOLONG)),
    }
}
fn lo(v: u64) -> u32 {
    v as u32
}
fn hi(v: u64) -> u32 {
    (v >> 32) as u32
}
fn wide(m: &Message, i: usize) -> u64 {
    word(m, i) as u64 | (word(m, i + 1) as u64) << 32
}

// ---- files under /data (vfs.rs) ----

/// The bridge answered that `path` does not exist (ENOENT), as opposed to
/// any other failure (EIO after a fault in the bridge, say).
pub fn absent(who: &Who, path: &str) -> bool {
    about(STAT, who, path, "", &[], 0, &[]).op == ENOENT as u32
}
pub fn stat(who: &Who, path: &str) -> Option<Stat> {
    let r = about(STAT, who, path, "", &[], 0, &[]);
    (r.op == 0).then(|| Stat { mode: word(&r, 0), size: wide(&r, 1), mtime: word(&r, 3), inode: wide(&r, 4) })
}
/// At most `len` bytes from `offset`: None if it is not a file the app may read.
pub fn read_at(who: &Who, path: &str, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let want = (len - out.len()).min(DATA_MAX);
        let at = offset.saturating_add(out.len() as u64);
        let r = about(READ, who, path, "", &[], 0, &[lo(at), hi(at)]);
        let r = about_read(r, want, &mut out)?;
        if r == 0 || out.len() >= len {
            return Some(out);
        }
    }
}
fn about_read(r: Message, want: usize, out: &mut Vec<u8>) -> Option<usize> {
    if r.op != 0 {
        return None;
    }
    let n = (r.value as usize).min(want).min(DATA_MAX);
    window(|win| out.extend_from_slice(&win[..n]));
    Some(n)
}
/// The whole file.
pub fn read(who: &Who, path: &str) -> Option<Vec<u8>> {
    // (Whole, in this process's memory: no more than a file in memory may be.)
    let size = stat(who, path).filter(|s| s.mode & S_IFMT != S_IFDIR && s.size <= super::vma::FILE_MAX)?.size;
    read_at(who, path, 0, usize::try_from(size).ok()?)
}
pub fn create(who: &Who, path: &str, create: bool, truncate: bool, now: u32) -> bool {
    about(CREATE, who, path, "", &[], create as u32 | (truncate as u32) << 1, &[now]).op == 0
}
pub fn write_at(who: &Who, path: &str, at: u64, append: bool, data: &[u8], now: u32) -> Result<Written, i32> {
    let mut written = Written { count: 0, end: at };
    // One request even for an empty write: the bridge still checks access.
    loop {
        let piece = &data[written.count..data.len().min(written.count + DATA_MAX)];
        let appending = append && written.count == 0;
        let r = about(WRITE, who, path, "", piece, 0, &[lo(written.end), hi(written.end), now, appending as u32]);
        let count = word(&r, 1) as usize;
        if r.op != 0 || count > piece.len() || (count == 0 && !piece.is_empty()) {
            return if written.count > 0 { Ok(written) } else { Err(if r.op == 0 { EIO } else { r.op as i32 }) };
        }
        written.count += count;
        written.end = r.value as u64 | (word(&r, 0) as u64) << 32;
        if count < piece.len() || written.count == data.len() {
            return Ok(written);
        }
    }
}

// ---- an app's open files, which Storage holds (proto.rs OPEN) ----

pub enum Opened {
    /// The bridge holds the file itself: it is served by its path.
    Here,
    /// Storage has it open: the handle, and the file as it is.
    Stored(u64, Stat),
}
fn stat_words(r: &Message, at: usize) -> Stat {
    Stat { mode: word(r, at), size: wide(r, at + 1), mtime: word(r, at + 3), inode: wide(r, at + 4) }
}
/// open() of a path under /data for `who` (`bits`: proto.rs OPEN_*).
pub fn open(who: &Who, path: &str, bits: u32, now: u32) -> Result<Opened, i32> {
    let r = about(OPEN, who, path, "", &[], bits, &[now]);
    match r.op {
        0 if r.value == 0 => Ok(Opened::Here),
        0 => Ok(Opened::Stored(wide(&r, 0), stat_words(&r, 2))),
        e => Err(e as i32),
    }
}
/// At most `len` bytes of the open file from `offset`.
pub fn hread(h: u64, offset: u64, len: usize) -> Result<Vec<u8>, i32> {
    let mut out = Vec::new();
    loop {
        let want = (len - out.len()).min(DATA_MAX);
        let at = offset.saturating_add(out.len() as u64);
        let r = call(request(HREAD, 0, 0, &[lo(h), hi(h), lo(at), hi(at), want as u32]));
        match about_read(r, want, &mut out) {
            None if out.is_empty() => return Err(r.op as i32),
            Some(n) if n > 0 && out.len() < len => {}
            _ => return Ok(out),
        }
    }
}
/// write() to the open file: a short count is progress (its owner's quota
/// or the volume stopped it); nothing written at all is the error.
pub fn hwrite(h: u64, at: u64, append: bool, data: &[u8], now: u32) -> Result<Written, i32> {
    let mut written = Written { count: 0, end: at };
    loop {
        let piece = &data[written.count..data.len().min(written.count + DATA_MAX)];
        // Appended pieces follow one another: only the first asks for the end.
        let appending = append && written.count == 0;
        window(|win| win[..piece.len()].copy_from_slice(piece));
        let r = call(request(HWRITE, 0, piece.len() as u32, &[lo(h), hi(h), lo(written.end), hi(written.end), now, appending as u32]));
        let count = r.value as usize;
        if r.op != 0 || count > piece.len() || (count == 0 && !piece.is_empty()) {
            return if written.count > 0 { Ok(written) } else { Err(if r.op == 0 { EIO } else { r.op as i32 }) };
        }
        written.count += count;
        written.end = wide(&r, 0);
        if count < piece.len() || written.count == data.len() {
            return Ok(written);
        }
    }
}
pub fn hresize(h: u64, len: u64, now: u32) -> Result<(), i32> {
    result(&call(request(HRESIZE, 0, 0, &[lo(h), hi(h), lo(len), hi(len), now]))).map(|_| ())
}
pub fn hstat(h: u64) -> Option<Stat> {
    let r = call(request(HSTAT, 0, 0, &[lo(h), hi(h)]));
    (r.op == 0).then(|| stat_words(&r, 0))
}
/// The description is gone: Storage frees the file if it has no name left.
pub fn hclose(h: u64) {
    call(request(HCLOSE, 0, 0, &[lo(h), hi(h)]));
}

// ---- reads and writes the caller's thread waits for (mod.rs Wait::File) ----

/// A read or write of an open file, as far as it has got.
pub enum Job {
    /// At most `len` bytes from `at`: `out` so far.
    Read { h: u64, at: u64, len: usize, out: Vec<u8> },
    /// `data` at `at` (or at the end, `append`): `done` bytes accepted,
    /// `end` the offset after them.
    Write { h: u64, at: u64, append: bool, data: Vec<u8>, done: usize, end: u64, now: u32 },
}
struct Entry {
    id: u32,
    /// The process that waits for it: a job nobody waits for is dropped.
    pid: u32,
    job: Job,
    /// Its request is with Storage (one at a time: HSEND).
    sent: bool,
    result: Option<Result<(), i32>>,
}
/// A read or write for a thread of process `pid` that waits for it: the
/// loop carries it on a piece a pass (`files_tick`) and `finished` has it.
pub fn submit(pid: u32, job: Job) -> u32 {
    let s = state();
    s.next_job = s.next_job % 0x7fff_ffff + 1;
    s.jobs.push(Entry { id: s.next_job, pid, job, sent: false, result: None });
    s.next_job
}
/// The job, when it is done: for a read its bytes, for a write its count
/// and end; the error if nothing was read or written at all.
pub fn finished(id: u32) -> Option<Result<Job, i32>> {
    let s = state();
    let Some(k) = s.jobs.iter().position(|e| e.id == id) else { return Some(Err(EIO)) };
    let r = s.jobs[k].result?;
    let e = s.jobs.remove(k);
    Some(r.map(|()| e.job))
}
/// Is a job waiting for Storage or for its turn? The loop comes round soon.
pub fn files_busy() -> bool {
    state().jobs.iter().any(|e| e.result.is_none())
}
/// One pass of the loop: the answer to the piece Storage has, if it is
/// there, and the next piece (of that job, or of the next in turn) handed
/// over. `alive`: is the process still there to wait for its job?
pub fn files_tick(alive: impl Fn(u32) -> bool) {
    state().jobs.retain(|e| e.sent || alive(e.pid));
    if let Some(k) = state().jobs.iter().position(|e| e.sent) {
        let r = call(request(HTAKE, 0, 0, &[]));
        if r.op == 0 && r.value == 0 {
            return; // Storage works on it
        }
        let e = &mut state().jobs[k];
        e.sent = false;
        match &mut e.job {
            Job::Read { len, out, .. } => {
                let want = (*len - out.len()).min(DATA_MAX);
                let n = if r.op == 0 { (word(&r, 0) as usize).min(want) } else { 0 };
                window(|win| out.extend_from_slice(&win[..n]));
                if r.op != 0 && out.is_empty() {
                    e.result = Some(Err(r.op as i32));
                } else if r.op != 0 || n < want || out.len() >= *len {
                    e.result = Some(Ok(()));
                }
            }
            Job::Write { data, done, end, .. } => {
                let piece = (data.len() - *done).min(DATA_MAX);
                let count = if r.op == 0 { (word(&r, 0) as usize).min(piece) } else { 0 };
                if count > 0 {
                    *done += count;
                    *end = wide(&r, 1);
                }
                if count == 0 && *done == 0 {
                    e.result = Some(Err(if r.op == 0 { EIO } else { r.op as i32 }));
                } else if count < piece || *done == data.len() {
                    e.result = Some(Ok(()));
                }
            }
        }
        // The one served goes to the back: each waiting job gets its turn.
        let e = state().jobs.remove(k);
        if e.result.is_none() || alive(e.pid) {
            state().jobs.push(e);
        }
    }
    let Some(k) = state().jobs.iter().position(|e| e.result.is_none()) else { return };
    let r = match &state().jobs[k].job {
        Job::Read { h, at, len, out } => {
            let (at, want) = (at.saturating_add(out.len() as u64), (*len - out.len()).min(DATA_MAX));
            call(request(HSEND, HREAD, 0, &[lo(*h), hi(*h), lo(at), hi(at), want as u32]))
        }
        Job::Write { h, at, append, data, done, end, now } => {
            let piece = &data[*done..data.len().min(*done + DATA_MAX)];
            window(|win| win[..piece.len()].copy_from_slice(piece));
            let at = if *done == 0 { *at } else { *end };
            call(request(HSEND, HWRITE, piece.len() as u32, &[lo(*h), hi(*h), lo(at), hi(at), *now, (*append && *done == 0) as u32]))
        }
    };
    let e = &mut state().jobs[k];
    match r.op {
        0 => e.sent = r.value == 1,
        // Refused outright: what it had got so far is its answer.
        err => e.result = Some(match &e.job {
            Job::Read { out, .. } if !out.is_empty() => Ok(()),
            Job::Write { done, .. } if *done > 0 => Ok(()),
            _ => Err(err as i32),
        }),
    }
}

/// Unlike write, a replacement must never publish a prefix.
pub fn replace(who: &Who, path: &str, bytes: &[u8], now: u32) -> Result<(), i32> {
    let total = u32::try_from(bytes.len()).map_err(|_| super::vma::EFBIG)?;
    let mut offset = 0;
    loop {
        let end = (offset + DATA_MAX).min(bytes.len());
        result(&about(REPLACE, who, path, "", &bytes[offset..end], total, &[offset as u32, now]))?;
        if end == bytes.len() {
            return Ok(());
        }
        offset = end;
    }
}

pub fn resize(who: &Who, path: &str, len: u64, now: u32) -> Result<(), i32> {
    result(&about(RESIZE, who, path, "", &[], 0, &[lo(len), hi(len), now])).map(|_| ())
}
/// What the app may still store in /data, for statfs().
pub fn statfs(who: &Who) -> Result<super::fs::Space, i32> {
    let r = about(STATFS, who, DIR, "", &[], 0, &[]);
    result(&r)?;
    Ok(super::fs::Space { blocks: word(&r, 0), free: word(&r, 1), files: word(&r, 2), files_free: word(&r, 3) })
}
pub fn mkdir(who: &Who, path: &str) -> Result<(), i32> {
    result(&about(MKDIR, who, path, "", &[], 0, &[])).map(|_| ())
}
pub fn unlink(who: &Who, path: &str, dir: bool) -> Result<(), i32> {
    result(&about(UNLINK, who, path, "", &[], dir as u32, &[])).map(|_| ())
}
pub fn rename(who: &Who, from: &str, to: &str) -> Result<(), i32> {
    result(&about(RENAME, who, from, to, &[], 0, &[])).map(|_| ())
}
/// The names in a folder the app may see (none if it may not see the folder).
pub fn list(who: &Who, path: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut from = 0;
    loop {
        let r = about(LIST, who, path, "", &[], from, &[]);
        if r.op != 0 {
            return out;
        }
        let n = (word(&r, 0) as usize).min(DATA_MAX);
        window(|win| out.extend(names(&win[..n]).map(|(name, dir)| (String::from(name), dir))));
        if r.value == 0 || r.value <= from {
            return out;
        }
        from = r.value;
    }
}
/// Unlike the ordinary UI listing, an installer erasure may not interpret
/// a failed or truncated listing as an empty namespace.
pub fn list_checked(who: &Who, path: &str) -> Option<Vec<(String, bool)>> {
    let mut out = Vec::new();
    let mut from = 0;
    loop {
        let r = about(LIST, who, path, "", &[], from, &[]);
        if r.op != 0 { return None; }
        let n = word(&r, 0) as usize;
        if n > DATA_MAX { return None; }
        let page = window(|win| {
            let mut at = 0;
            let mut page = Vec::new();
            while at < n {
                let dir = *win.get(at)?;
                let len = *win.get(at + 1)? as usize;
                if dir > 1 || len == 0 || at + 2 + len > n { return None; }
                let name = core::str::from_utf8(&win[at + 2..at + 2 + len]).ok()?;
                if name == "." || name == ".." || name.contains('/') || name.contains('\0') { return None; }
                page.push((String::from(name), dir != 0));
                at += 2 + len;
            }
            Some(page)
        })?;
        out.extend(page);
        if r.value == 0 { return Some(out); }
        if r.value <= from || n == 0 { return None; }
        from = r.value;
    }
}

/// Does the volume hold exactly `data` for the runtime's own file `path`?
pub fn stored(path: &str, data: &[u8]) -> bool {
    data.len() <= DATA_MAX && about(STORED, &Who::RUNTIME, path, "", data, 0, &[]).value == 1
}

// ---- the write-back: data.rs's names ----

/// Read /data into the bridge (data.rs `load`). True if all of it was read
/// (or Storage has no data volume): only then does a missing file mean it
/// is not stored, which the passcode depends on (trusted_ui.rs `boot`).
pub fn load(_fs: &mut Files) -> bool {
    // (1: this process starts; no descriptor of an earlier run is left.)
    let r = call(request(LOAD, 1, 0, &[]));
    let status = if r.op == 0 { word(&r, 0) as i32 } else { r.op as i32 };
    state().loaded = true;
    crate::log!("/data: {} saved files, status {}", r.value, status);
    status == 0 || status == writeback::ENXIO
}
/// Write back every changed file now, however long it takes (the runtime's
/// own saves). True if all of them are on the volume and committed.
pub fn sync(_fs: &mut Files) -> bool {
    call(request(SYNC, 0, 0, &[])).value == 1
}
pub enum Sync {
    Now(i32),
    Later(u32),
}
/// fsync and fdatasync of `scope`, or sync (None), for app slot `app`
/// (data.rs `fsync`; the bridge runs that one).
pub fn fsync(_fs: &mut Files, who: &Who, scope: Option<&str>, app: usize, now_ns: u64) -> Sync {
    if scope.is_some_and(|s| s != DIR && !s.starts_with("/data/")) {
        return Sync::Now(0); // nothing outside /data is ever stored (as data.rs)
    }
    let r = about(FSYNC, who, scope.unwrap_or(""), "", &[], 0, &[lo(now_ns), hi(now_ns), app as u32]);
    match r.op {
        0 if r.value == 1 => Sync::Later(word(&r, 0)),
        0 => Sync::Now(word(&r, 0) as i32),
        e => Sync::Now(e as i32),
    }
}
/// The answer to the sync `id` of app slot `app`, once the write-back has it.
pub fn answer(id: u32, app: usize) -> Option<i32> {
    let r = call(request(ANSWER, id, app as u32, &[]));
    match r.op {
        0 if r.value == 1 => Some(word(&r, 0) as i32),
        0 => None,
        e => Some(e as i32),
    }
}
pub fn wanted() -> bool {
    state().flags & WANTED != 0
}
pub fn kept() -> bool {
    state().flags & KEPT != 0
}
pub fn busy() -> bool {
    state().flags & BUSY != 0
}
pub fn waiting() -> bool {
    state().flags & WAITING != 0
}
/// One pass of the background write-back, in the bridge: one request handed
/// to Runtime's Storage lane there, or one answer heard (data.rs `flush`).
pub fn flush(_fs: &mut Files) {
    call(request(PASS, 0, 0, &[]));
}
/// Nothing to wait for here: the bridge waits for its own write-back's
/// request before it uses Storage's window for anything else.
pub fn settle() {}

// ---- what is still this process's, relayed to Storage (volume.rs) ----

/// Where sectors and Storage's answers are: the window shared with the bridge.
#[cfg(target_os = "none")]
pub const WINDOW: *mut u8 = super::sys::FILES_WINDOW as *mut u8;

/// Storage's answer to a request the bridge relays (proto.rs RELAY).
pub struct Storage(pub usize);
impl writeback::Port for Storage {
    fn call(&mut self, r: &Req, path: &[u8], data: &[u8]) -> Reply {
        self.0 = 0;
        let n = window(|win| unsafe { encode_raw(win.as_mut_ptr(), r, path, data) });
        let a = call(request(RELAY, 0, n as u32, &[]));
        if a.op != 0 {
            return Reply { status: a.op as i32, epoch: 0, value: 0, more: false };
        }
        self.0 = (word(&a, 5) as usize).min(WINDOW_BYTES - REPLY);
        Reply { status: word(&a, 0) as i32, epoch: word(&a, 1), value: wide(&a, 2), more: word(&a, 4) != 0 }
    }
    fn data(&self) -> &[u8] {
        let n = self.0;
        // The window outlives the answer it holds until the next request.
        window(|win| unsafe { core::slice::from_raw_parts(win.as_ptr().add(REPLY), n) })
    }
}
const WINDOW_BYTES: usize = proto::WINDOW;
/// One request to Storage through Runtime (APPSTORE: the installed apps'
/// extent; never the inactive boot slot), which the bridge makes, with the
/// sectors through the window both ways: Runtime's answer.
pub fn app_call(op: u32, first: u32, count: u32) -> Message {
    let r = call(request(SECTORS, first, count, &[op]));
    if r.op != 0 {
        return Message::error(crate::protocol::OFFLINE);
    }
    let mut m = Message::new(word(&r, 0), 0, word(&r, 1));
    m.arg = word(&r, 2);
    m
}

/// Sectors [first, first + count) of the installed apps' extent asked of
/// Storage, not waited for (proto.rs SECTORS_SEND: the bridge sends the
/// request and returns; runtime/open/pagein.rs): `app_take` has them. False
/// while an earlier one is not taken, or if the bridge refused.
pub fn app_send(first: u32, count: u32) -> bool {
    let r = call(request(SECTORS_SEND, first, count, &[]));
    r.op == 0 && r.value == 1
}
/// The answer to `app_send` (SECTORS_TAKE): None while Storage reads;
/// Some(true) with the sectors in `out`; Some(false) if the read failed,
/// none was asked, or the bridge started again since.
pub fn app_take(out: &mut Vec<u8>) -> Option<bool> {
    let r = call(request(SECTORS_TAKE, 0, 0, &[]));
    match (r.op, r.value) {
        (0, 0) => None,
        (0, 1) => {
            let n = (word(&r, 0) as usize).min(WINDOW_BYTES);
            out.clear();
            window(|win| out.extend_from_slice(&win[..n]));
            Some(true)
        }
        _ => Some(false),
    }
}

/// A full-system update's step (proto.rs UPDATE: `step`, the staging file
/// `path` for UPDATE_WRITE, words `w`), which the bridge does itself:
/// Runtime's answer and the bridge's value (the sectors written), or Err
/// with the bridge's refusal (ENOENT: nothing staged; EINVAL: a bad piece
/// or number).
pub fn update(step: u32, path: &str, w: &[u32]) -> Result<(Message, u32), i32> {
    let r = about(UPDATE, &Who::RUNTIME, path, "", &[], step, w);
    if r.op != 0 {
        return Err(r.op as i32);
    }
    let mut m = Message::new(word(&r, 0), 0, word(&r, 1));
    m.arg = word(&r, 2);
    Ok((m, r.value))
}

#[cfg(target_os = "none")]
#[path = "volume.rs"]
mod volume;
#[cfg(target_os = "none")]
pub use volume::{log_rate, unlock, AppWindow};

#[cfg(target_os = "none")]
pub fn wipe_credential_window() { window(|win| { for b in win { unsafe { core::ptr::write_volatile(b,0) } } }); }
#[cfg(target_os = "none")]
pub use volume::credential_call;
