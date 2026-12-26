//! The file bridge's requests (server.rs answers them, the Open Runtime's
//! runtime/open/datalink.rs asks). One `Message` per request on the
//! bridge's endpoint, which only the Open Runtime holds; names and bytes go
//! through one 64 KiB window both map. Plain constants and codecs, no
//! kernel calls: the host tests build both sides with it.
//!
//! A request about a path carries, in the window, who it is made for: the
//! app's owner name (empty: the Open Runtime itself), the origin and text of
//! the manifest it runs under (the Sentinel's `Profile`), then the path (and
//! a second one for a rename), then its data. The bridge applies the
//! policy's path rule (system/sentinel/decide.rs `path_rule`) to every path
//! of an app's request before it touches /data: an app's calls reach only
//! its own view.
//!
//! A reply: `op` 0 or a negative errno as u32, `value`, `data` eight u32
//! words, bytes at the start of the window. Every reply also carries the
//! write-back's state in `key` (KEPT, BUSY, WAITING, WANTED, LOADED) and in
//! `arg` how many times the bridge has started: a new number means it
//! faulted and was started again with /data unloaded.
//! The module that includes it names `Message`.
use super::Message;

/// The shared window.
pub const WINDOW: usize = 0x1_0000;
/// A path request's head: the lengths (u16 each) of the owner, the manifest,
/// the path and the second path, the origin (u8), three zero bytes; then
/// those bytes in that order, then the data at `data_at`.
pub const HEAD: usize = 12;
/// sentinel/common.rs OWNER_MAX and MANIFEST_MAX.
pub const OWNER_MAX: usize = 64;
pub const MANIFEST_MAX: usize = 2048;
/// "/data/" and Storage's 1024 below it (fs.rs `keepable`), with room to spare.
pub const PATH_MAX: usize = 1100;
/// The most bytes one request or reply carries.
pub const DATA_MAX: usize = 56 * 1024;
const _: () = assert!(HEAD + OWNER_MAX + MANIFEST_MAX + 2 * PATH_MAX + 8 + DATA_MAX <= WINDOW);

// ---- the write-back (runtime/open/data.rs, services/storage/writeback.rs) ----

/// The state alone.
pub const STATE: u32 = 1;
/// Read /data from Storage (data.rs `load`): `value` files read, words [the
/// status: 0, ENXIO for no data volume, another errno for a volume not read
/// whole]. `value` 1: the Open Runtime itself starts and holds no open file
/// (Storage closes every handle; 0: the bridge alone started again, and the
/// runtime's open files stay open).
pub const LOAD: u32 = 2;
/// One pass of the background write-back (data.rs `flush`).
pub const PASS: u32 = 3;
/// The runtime's own sync of everything (data.rs `sync`): `value` 1 if all
/// of it is on the volume and committed.
pub const SYNC: u32 = 4;
/// fsync, fdatasync (the path: the file or folder) or sync (no path),
/// words [now (ns) low, high, the app's slot]: `value` 0 and words [errno]
/// for an answer now, `value` 1 and words [id] for one later (`ANSWER`).
pub const FSYNC: u32 = 5;
/// The answer to sync `value` of app slot `arg`: `value` 1 and words
/// [errno], or `value` 0 while it is not there yet. A sync asked before the
/// bridge last started is answered EIO.
pub const ANSWER: u32 = 6;

// ---- files under /data, for the app named in the request ----
// (`arg` is always the length of the request's data in the window.)

/// words [mode, size low, size high, mtime, inode low, inode high]; ENOENT.
pub const STAT: u32 = 10;
/// At most DATA_MAX bytes from words [offset low, high] into the window:
/// `value` how many.
pub const READ: u32 = 11;
/// open()'s part: `value` bit 0 make it, bit 1 empty it; words [now].
pub const CREATE: u32 = 12;
/// The data at words [offset low, high, now, append]: `value` and words
/// [0] the offset after it (low, high), word [1] the count accepted.
pub const WRITE: u32 = 13;
/// words [length low, high, now].
pub const RESIZE: u32 = 14;
pub const MKDIR: u32 = 15;
/// `value` 1: a folder.
pub const UNLINK: u32 = 16;
/// The path to the second path.
pub const RENAME: u32 = 17;
/// Names in a folder from index `value`, as records (1 for a folder or 0,
/// the name's length, the name) in the window: words [how many bytes], the
/// answer's `value` the index to go on from (0: no more).
pub const LIST: u32 = 18;
/// Whether the volume holds exactly the data for the path (fileops.rs
/// `saved`): `value` 1 or 0. The runtime's own files only.
pub const STORED: u32 = 19;
/// Whole-file replacement: value total length, words [offset, mtime].
/// Contiguous pieces from one caller, published only on the last piece.
pub const REPLACE: u32 = 20;

// ---- an app's open files, which Storage holds (server.rs `stored`) ----

/// open() of the path: `value` bits OPEN_MAKE, OPEN_EMPTY, OPEN_NEW (fail
/// if it is there), OPEN_READ, OPEN_WRITE; words [now]. The answer's
/// `value` 0: the bridge holds the file itself (a system name, or no data
/// volume), and the requests by path above serve it. 1: Storage has it open,
/// words [handle low, high, mode, size low, high, mtime, inode low, high];
/// the handle names the file, whatever becomes of its name, until `HCLOSE`.
pub const OPEN: u32 = 21;
pub const OPEN_MAKE: u32 = 1;
pub const OPEN_EMPTY: u32 = 2;
pub const OPEN_NEW: u32 = 4;
pub const OPEN_READ: u32 = 8;
pub const OPEN_WRITE: u32 = 16;
// The requests by handle carry no names: words [handle low, high, ...],
// and `arg` bytes of data at the start of the window.
/// words [.., offset low, high, how many]: `value` bytes in the window.
pub const HREAD: u32 = 22;
/// words [.., offset low, high, now, append]: `value` the count accepted
/// (a short count is progress: the quota or the volume stopped it), words
/// [the offset after it low, high, the file's size low, high].
pub const HWRITE: u32 = 23;
/// words [.., length low, high, now].
pub const HRESIZE: u32 = 24;
/// The answer's words as STAT's.
pub const HSTAT: u32 = 25;
pub const HCLOSE: u32 = 26;
/// HREAD or HWRITE (`value` says which; the words and data as theirs)
/// handed to Storage and not waited for: the bridge returns at once and
/// Storage works while the Open Runtime serves its other apps. The answer's
/// `value` 1: sent (`HTAKE` has the answer); 0: not now, ask again (the
/// write-back's own request, or an earlier HSEND, is with Storage).
pub const HSEND: u32 = 27;
/// The answer to HSEND: `value` 0 while Storage works; 1 with, for a read,
/// words [how many bytes] in the window, for a write words [the count
/// accepted, the offset after it low, high, the file's size low, high]. An
/// error if Storage refused it, or none was asked (a bridge started again
/// has none: EIO).
pub const HTAKE: u32 = 28;
/// statfs() of /data for the app: words [the volume's blocks, the blocks
/// the app may still use, the volume's files, the files it may still make],
/// in 4 KiB blocks (Storage's STATFS: the least of its quota and of the
/// volume above the system's reserve). All zeros with no data volume. The
/// path is /data itself; the answer is the asking app's whatever it names.
pub const STATFS: u32 = 29;

// ---- Storage itself, for what is still the Open Runtime's ----

/// A request to Storage's filesystem server of `arg` bytes in the window
/// (services/storage/vfsproto.rs), one of UNLOCK, DISK_INFO, APPS_SEAL and
/// APPS_CHECK only, with no path: its answer (vfsproto `REPLY` onwards) in
/// the window, words [status, epoch, value low, high, more, length].
pub const RELAY: u32 = 30;
/// Sectors of the installed apps' extent: Runtime's APPSTORE request words
/// [op (GET or EXECUTE)], `value` (never with vfsproto's VFS bit nor the
/// boot slot's SLOT or HASH bits: updates are `UPDATE`'s) and `arg`, the
/// sectors through the window. words [Runtime's answer: op, value, arg].
pub const SECTORS: u32 = 31;
/// A full-system update's step into the inactive boot slot (runtime/open/
/// update.rs), which the bridge does itself with the staged piece it holds
/// under /data: `value` UPDATE_INFO (words [Runtime's answer: op, value,
/// arg]), UPDATE_HASH (words [first, count]: the answer's words likewise)
/// or UPDATE_WRITE (the path: one of `UPDATERS`' staging files; words
/// [sector, exact length or 0]): the piece is read, removed and written at
/// `sector`, `value` the sectors written. The runtime's own request only.
pub const UPDATE: u32 = 32;
/// Sectors [`value`, `value` + `arg`) of the installed apps' extent (at
/// most 128; never the slot), asked of Storage and not waited for: the
/// bridge returns at once, Storage reads while the Open Runtime serves its
/// apps (runtime/open/pagein.rs). `value` 1 if asked, 0 while an earlier
/// one is not taken.
pub const SECTORS_SEND: u32 = 33;
/// The answer to SECTORS_SEND: `value` 0 while Storage reads, 1 with the
/// sectors in the window (words [bytes]), 2 if the read failed or none was
/// asked (a bridge started again has none).
pub const SECTORS_TAKE: u32 = 34;
/// The bridge's own log lines since it was last asked (it has no log page):
/// `value` bytes of text in the window. The Open Runtime asks after an
/// answer that is an error and writes them to its log (datalink.rs `call`).
pub const NOTES: u32 = 35;
pub const UPDATE_INFO: u32 = 0;
pub const UPDATE_HASH: u32 = 1;
pub const UPDATE_WRITE: u32 = 2;
/// The staging files an update is written from (update.rs `staging` of
/// wifi.rs SETTINGS_APP and appstore.rs INSTALLER).
pub const UPDATERS: [&str; 3] = [
    "/data/settings.ota-staging",
    "/data/agent.ota-staging",
    "/data/home.ota-staging",
];
/// In APPSTORE's value: the inactive boot slot, and its read-back hash
/// (services/storage/storage.rs).
pub const SLOT: u32 = 1 << 31;
pub const HASH: u32 = 1 << 30;
/// Emulator test images only (cfg files_fault_probe, never the handset nor
/// a release): the bridge panics while serving it, to show the supervisor
/// restarts it alone and the Open Runtime gets EIO (runtime/open/mod.rs).
pub const PROBE_FAULT: u32 = 0x7f;

// ---- the state in every reply's `key` ----
/// /data was read whole and what changes is written back (data.rs `kept`).
pub const KEPT: u32 = 1;
/// Something is on its way to Storage (`busy`).
pub const BUSY: u32 = 2;
/// A write-back request is with Storage, its answer not heard (`waiting`).
pub const WAITING: u32 = 4;
/// A sync waits for the write-back's passes (`wanted`).
pub const WANTED: u32 = 8;
/// /data is loaded (LOAD answered) since the bridge last started.
pub const LOADED: u32 = 16;

pub const EPERM: i32 = -1;
pub const ENOENT: i32 = -2;
/// The bridge faulted while it served this request and the supervisor
/// started it again (services/files/process.rs), or Storage failed.
pub const EIO: i32 = -5;
pub const EINVAL: i32 = -22;
pub const ENAMETOOLONG: i32 = -36;

pub fn word(m: &Message, i: usize) -> u32 {
    u32::from_le_bytes(m.data[4 * i..4 * i + 4].try_into().unwrap())
}
pub fn with_words(mut m: Message, w: &[u32]) -> Message {
    for (i, v) in w.iter().take(8).enumerate() {
        m.data[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
    m
}
pub fn request(op: u32, value: u32, arg: u32, w: &[u32]) -> Message {
    with_words(Message::new(op, 0, value).with_arg(arg), w)
}
pub fn answer(r: Result<u32, i32>) -> Message {
    match r {
        Ok(v) => Message::new(0, 0, v),
        Err(e) => Message::new(e as u32, 0, 0),
    }
}
pub fn result(m: &Message) -> Result<u32, i32> {
    if m.op == 0 { Ok(m.value) } else { Err(m.op as i32) }
}

/// Who a request is for and about what, as the window holds it.
pub struct Paths<'a> {
    pub owner: &'a str,
    pub origin: u8,
    pub manifest: &'a str,
    pub path: &'a str,
    pub path2: &'a str,
}
fn data_at(head: usize) -> usize {
    (head + 7) & !7
}
/// Write a request's names and data into the window: the data's length,
/// or None if something is too long.
pub fn put(win: &mut [u8], p: &Paths, data: &[u8]) -> Option<usize> {
    let parts = [p.owner.as_bytes(), p.manifest.as_bytes(), p.path.as_bytes(), p.path2.as_bytes()];
    let max = [OWNER_MAX, MANIFEST_MAX, PATH_MAX, PATH_MAX];
    if parts.iter().zip(max).any(|(b, m)| b.len() > m) || data.len() > DATA_MAX || win.len() < WINDOW {
        return None;
    }
    let mut at = HEAD;
    for (k, b) in parts.iter().enumerate() {
        win[2 * k..2 * k + 2].copy_from_slice(&(b.len() as u16).to_le_bytes());
        win[at..at + b.len()].copy_from_slice(b);
        at += b.len();
    }
    win[8..12].copy_from_slice(&[p.origin, 0, 0, 0]);
    let d = data_at(at);
    win[d..d + data.len()].copy_from_slice(data);
    Some(data.len())
}
/// The names of the request in the window and its `len` bytes of data.
/// None: lengths that do not fit, or names that are not UTF-8.
pub fn take(win: &[u8], len: usize) -> Option<(Paths<'_>, &[u8])> {
    if win.len() < WINDOW || len > DATA_MAX {
        return None;
    }
    let lens = [0, 1, 2, 3].map(|k| u16::from_le_bytes([win[2 * k], win[2 * k + 1]]) as usize);
    let max = [OWNER_MAX, MANIFEST_MAX, PATH_MAX, PATH_MAX];
    if lens.iter().zip(max).any(|(l, m)| *l > m) {
        return None;
    }
    let mut at = HEAD;
    let mut s = [""; 4];
    for k in 0..4 {
        s[k] = core::str::from_utf8(&win[at..at + lens[k]]).ok()?;
        at += lens[k];
    }
    let d = data_at(at);
    Some((Paths { owner: s[0], origin: win[8], manifest: s[1], path: s[2], path2: s[3] }, &win[d..d + len]))
}

/// One LIST record into `out` at `at`; false when it does not fit.
pub fn put_name(out: &mut [u8], at: &mut usize, name: &str, dir: bool) -> bool {
    let n = name.len();
    if n > 255 || *at + 2 + n > out.len() {
        return false;
    }
    out[*at] = dir as u8;
    out[*at + 1] = n as u8;
    out[*at + 2..*at + 2 + n].copy_from_slice(name.as_bytes());
    *at += 2 + n;
    true
}
/// The records of a LIST reply.
pub fn names(win: &[u8]) -> impl Iterator<Item = (&str, bool)> {
    let mut at = 0;
    core::iter::from_fn(move || {
        if at + 2 > win.len() {
            return None;
        }
        let (dir, n) = (win[at] != 0, win[at + 1] as usize);
        let name = core::str::from_utf8(win.get(at + 2..at + 2 + n)?).ok()?;
        at += 2 + n;
        Some((name, dir))
    })
}
