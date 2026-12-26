//! Crash-safe alternating-slot persistence (`/data/NAME.a` and `/data/NAME.b`)
//! with monotonic sequence numbers. Also honours `VIOLET_FAKE_DATA` when
//! `VIOLET_FAKE=1` so Rust apps can be tested headlessly on macOS.
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Alternating-slot journal storing plain text or key=value snapshots.
pub struct Journal {
    app: String,
    seq: u64,
    next_b: bool,
}

impl Journal {
    /// Open (or create) a journal for `app` (up to 12 chars).
    pub fn new(app: &str) -> Self {
        let mut j = Self {
            app: app.to_string(),
            seq: 0,
            next_b: false,
        };
        let _ = j.load_raw();
        j
    }

    fn data_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("VIOLET_FAKE_DATA") {
            if !dir.is_empty() {
                let p = PathBuf::from(dir);
                let _ = fs::create_dir_all(&p);
                return p;
            }
        }
        PathBuf::from("/data")
    }

    fn slot_path(&self, suffix: char) -> PathBuf {
        let base = if self.app.len() > 12 { &self.app[..12] } else { &self.app };
        Self::data_dir().join(format!("{base}.{suffix}"))
    }

    fn parse_record(raw: &str) -> Option<(u64, &str)> {
        let (head, body) = raw.split_once('\n')?;
        let seq = head.strip_prefix("V1:")?.parse::<u64>().ok()?;
        let (payload, end) = body.rsplit_once("\nEND")?;
        if !end.trim().is_empty() {
            return None;
        }
        Some((seq, payload))
    }

    fn load_raw(&mut self) -> Option<String> {
        let mut best: Option<(u64, String, bool)> = None;
        for (is_b, suffix) in [(false, 'a'), (true, 'b')] {
            if let Ok(raw) = fs::read_to_string(self.slot_path(suffix)) {
                if let Some((seq, payload)) = Self::parse_record(&raw) {
                    if best.as_ref().map_or(true, |(bseq, _, _)| seq > *bseq) {
                        best = Some((seq, payload.to_string(), is_b));
                    }
                }
            }
        }
        if let Some((seq, payload, is_b)) = best {
            self.seq = seq;
            self.next_b = !is_b;
            Some(payload)
        } else {
            None
        }
    }

    /// Load the latest valid string payload, or `default`.
    pub fn load_str(&mut self, default: &str) -> String {
        self.load_raw().unwrap_or_else(|| default.to_string())
    }

    /// Save a string payload to the inactive alternating slot.
    pub fn save_str(&mut self, payload: &str) {
        self.seq += 1;
        let suffix = if self.next_b { 'b' } else { 'a' };
        self.next_b = !self.next_b;
        let record = format!("V1:{}\n{}\nEND\n", self.seq, payload);
        let _ = fs::write(self.slot_path(suffix), record);
    }

    /// Load a single integer, or `default`.
    pub fn load_i32(&mut self, default: i32) -> i32 {
        self.load_raw()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .unwrap_or(default)
    }

    /// Save a single integer.
    pub fn save_i32(&mut self, v: i32) {
        self.save_str(&v.to_string());
    }

    /// Load key=value pairs (one per line).
    pub fn load_kv(&mut self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if let Some(raw) = self.load_raw() {
            for line in raw.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        map
    }

    /// Save key=value pairs (one per line).
    pub fn save_kv(&mut self, map: &BTreeMap<String, String>) {
        let mut out = String::new();
        for (k, v) in map {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
        self.save_str(&out);
    }

    /// Helper to read an i32 from a loaded KV map.
    pub fn get_i32(map: &BTreeMap<String, String>, key: &str, default: i32) -> i32 {
        map.get(key).and_then(|v| v.parse::<i32>().ok()).unwrap_or(default)
    }

    /// Helper to read a bool from a loaded KV map.
    pub fn get_bool(map: &BTreeMap<String, String>, key: &str, default: bool) -> bool {
        map.get(key).map(|v| v == "1" || v == "true").unwrap_or(default)
    }
}

/// Bytes this app may still store in `/data`: what its quota leaves or what
/// the phone has free, whichever is less. Ask before a large download, and
/// still handle a failed `write` (`EDQUOT`, `ENOSPC`): other apps write too.
/// None if the system does not say (an older VioletOS, a 32-bit phone).
pub fn free_bytes() -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::CString::new(Journal::data_dir().as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { core::mem::zeroed() };
    if unsafe { libc::statvfs(dir.as_ptr(), &mut s) } != 0 || s.f_blocks == 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}
