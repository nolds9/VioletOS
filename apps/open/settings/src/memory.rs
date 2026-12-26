//! Parsing and formatting for `/dev/violet/sys memory` (runtime/open/mod.rs
//! `lifecycle_report` and runtime/open/lifecycle.rs `write_proc` / `Book::report`),
//! for Settings › Memory.
use std::collections::BTreeMap;

use super::pages::{self, Installed};

/// Memory pressure level reported by the runtime (`lifecycle::Pressure`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pressure {
    Normal,
    Low,
    Critical,
}

impl Pressure {
    pub fn label(self) -> &'static str {
        match self {
            Pressure::Normal => "Normal",
            Pressure::Low => "Low",
            Pressure::Critical => "Critical",
        }
    }

    pub fn phrase(self) -> &'static str {
        match self {
            Pressure::Normal => "normal pressure",
            Pressure::Low => "low memory",
            Pressure::Critical => "critical memory",
        }
    }
}

/// Process lifecycle state (`lifecycle::State`), ordered from least to most
/// active so a grouped multi-process app takes its highest-activity state.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum ProcState {
    Frozen = 0,
    Cached = 1,
    Visible = 2,
    Foreground = 3,
}

impl ProcState {
    pub fn label(self) -> &'static str {
        match self {
            ProcState::Foreground => "Foreground",
            ProcState::Visible => "Visible",
            ProcState::Cached => "Cached",
            ProcState::Frozen => "Frozen",
        }
    }
}

/// One raw process entry from `/dev/violet/sys memory`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcEntry {
    pub name: String,
    pub owner: String,
    pub pages_kib: u64,
    pub surface_kib: u64,
    pub tables: u64,
    pub state: ProcState,
}

/// One running app's combined memory usage (all processes sharing `owner`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AppUsage {
    pub owner: String,
    pub title: String,
    pub pages_kib: u64,
    pub surface_kib: u64,
    pub tables: u64,
    pub procs: usize,
    pub state: ProcState,
}

impl AppUsage {
    pub fn total_kib(&self) -> u64 {
        self.pages_kib.saturating_add(self.surface_kib)
    }

    pub fn caption(&self) -> String {
        if self.procs > 1 {
            format!("{} \u{b7} {} processes", self.state.label(), self.procs)
        } else {
            self.state.label().into()
        }
    }
}

/// One recently closed app entry from `last=name:reason:kib@s,...`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClosedApp {
    pub name: String,
    pub title: String,
    pub reason: String,
    pub kib: u64,
    pub at_s: u64,
}

impl ClosedApp {
    pub fn caption(&self) -> String {
        format!("{} \u{b7} {}", self.reason, format_uptime(self.at_s))
    }
}

/// Parsed snapshot of `/dev/violet/sys memory`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Report {
    pub free_kib: u64,
    pub total_kib: u64,
    pub apps_pool_kib: u64,
    pub heap_free_kib: u64,
    pub heap_kib: u64,
    pub pm_heap_free_kib: u64,
    pub running_procs: u32,
    pub app_limit: u32,
    pub refused: u64,
    pub pressure: Pressure,
    pub total_closed: u32,
    /// Running apps grouped by owning app, sorted largest-first.
    pub apps: Vec<AppUsage>,
    /// Recently closed apps, most recent first.
    pub closed: Vec<ClosedApp>,
}

impl Report {
    /// Total app pool in KiB (falls back to `total_kib` if `apps_pool` was omitted).
    pub fn pool_kib(&self) -> u64 {
        if self.apps_pool_kib > 0 { self.apps_pool_kib } else { self.total_kib }
    }

    /// Used app-pool memory in KiB (`apps_pool - free`, matching `runtime/open/pool.rs`).
    pub fn used_kib(&self) -> u64 {
        self.pool_kib().saturating_sub(self.free_kib)
    }

    /// Fraction of the app pool currently used, clamped to `0.0..=1.0`.
    pub fn used_share(&self) -> f32 {
        let pool = self.pool_kib();
        if pool == 0 {
            0.0
        } else {
            (self.used_kib() as f32 / pool as f32).clamp(0.0, 1.0)
        }
    }

    /// Readout `(value, unit)` for the used pool memory.
    pub fn used_figure(&self) -> (String, &'static str) {
        format_figure(self.used_kib())
    }
}

/// Fixed sample `/dev/violet/sys memory` line shown off the phone (host preview
/// and deterministic tests, matching `faceplate::device_name()`).
const SAMPLE_REPORT: &str = concat!(
    "free=364544 total=573440 apps_pool=524288 heap_free=14336 heap=16384 pm_heap_free=28672 apps=7/12 refused=0 ",
    "Ladybird=38912+9000(t36,visible,ladybird) ",
    "WebContent=26624+0(t24,visible,ladybird) ",
    "RequestServer=6144+0(t10,visible,ladybird) ",
    "settings=6144+9000(t14,fg,settings) ",
    "home=5120+9000(t12,visible,home) ",
    "music=8192+0(t14,cached,music) ",
    "notes=4096+0(t10,frozen,notes) ",
    "pressure=normal closed=2 last=pixels:low_memory:14336@412,maps:low_memory:28672@845"
);

/// Deterministic sample report for host preview off the phone.
pub fn sample(installed: &[Installed]) -> Report {
    parse(SAMPLE_REPORT, installed).expect("sample memory report must parse")
}

/// Read live memory status from `/dev/violet/sys memory`, or fixed sample data
/// off the phone (matching `faceplate::device_name()`).
pub fn read(installed: &[Installed]) -> Option<Report> {
    if cfg!(any(test, target_os = "macos")) {
        return Some(sample(installed));
    }
    parse(&violet::sys("memory"), installed)
}

/// Parse a `/dev/violet/sys memory` report line.
///
/// Iterates whitespace tokens directly rather than into a map so multiple
/// processes sharing the same binary name (such as two `WebContent` helpers)
/// are all counted. Accepts both the current `(tN,state,owner)` entry format
/// and legacy `(tN,state)` entries (falling back to the process name as owner).
pub fn parse(text: &str, installed: &[Installed]) -> Option<Report> {
    let text = text.trim();
    if text.is_empty() || text == "ok" || text.starts_with("error") {
        return None;
    }
    let mut free_kib = None;
    let mut total_kib = None;
    let mut apps_pool_kib = 0u64;
    let mut heap_free_kib = 0u64;
    let mut heap_kib = 0u64;
    let mut pm_heap_free_kib = 0u64;
    let mut running_procs = 0u32;
    let mut app_limit = 0u32;
    let mut refused = 0u64;
    let mut pressure = Pressure::Normal;
    let mut total_closed = 0u32;
    let mut procs = Vec::new();
    let mut closed = Vec::new();

    for tok in text.split_whitespace() {
        let Some((key, val)) = tok.split_once('=') else { continue };
        // Process entries have the distinctive `pages+surface(tN,state[,owner])`
        // value shape; test that first so an app named after a header key cannot
        // be confused with a header metric.
        if let Some(entry) = parse_proc(key, val) {
            procs.push(entry);
            continue;
        }
        match key {
            "free" => free_kib = val.parse().ok(),
            "total" => total_kib = val.parse().ok(),
            "apps_pool" => apps_pool_kib = val.parse().unwrap_or(0),
            "heap_free" => heap_free_kib = val.parse().unwrap_or(0),
            "heap" => heap_kib = val.parse().unwrap_or(0),
            "pm_heap_free" => pm_heap_free_kib = val.parse().unwrap_or(0),
            "apps" => {
                if let Some((r, l)) = val.split_once('/') {
                    running_procs = r.parse().unwrap_or(0);
                    app_limit = l.parse().unwrap_or(0);
                }
            }
            "refused" => refused = val.parse().unwrap_or(0),
            "pressure" => {
                pressure = match val {
                    "low" => Pressure::Low,
                    "critical" => Pressure::Critical,
                    _ => Pressure::Normal,
                };
            }
            "closed" => total_closed = val.parse().unwrap_or(0),
            "last" => {
                for item in val.split(',') {
                    if let Some(c) = parse_closed_item(item, installed) {
                        closed.push(c);
                    }
                }
            }
            _ => {}
        }
    }

    let free_kib = free_kib?;
    let total_kib = total_kib.or_else(|| (apps_pool_kib > 0).then_some(apps_pool_kib))?;

    // Group processes by owning app, summing private pages and screen surfaces.
    let mut grouped: BTreeMap<String, AppUsage> = BTreeMap::new();
    for p in procs {
        let slot = grouped.entry(p.owner.clone()).or_insert_with(|| AppUsage {
            title: pages::app_title(&p.owner, installed),
            owner: p.owner,
            pages_kib: 0,
            surface_kib: 0,
            tables: 0,
            procs: 0,
            state: p.state,
        });
        slot.pages_kib = slot.pages_kib.saturating_add(p.pages_kib);
        slot.surface_kib = slot.surface_kib.saturating_add(p.surface_kib);
        slot.tables = slot.tables.saturating_add(p.tables);
        slot.procs += 1;
        if p.state > slot.state {
            slot.state = p.state;
        }
    }
    let mut apps: Vec<AppUsage> = grouped.into_values().collect();
    apps.sort_by(|a, b| {
        b.total_kib()
            .cmp(&a.total_kib())
            .then_with(|| b.state.cmp(&a.state))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.owner.cmp(&b.owner))
    });
    // `Book::report` lists oldest-to-newest; show the most recent closings first.
    closed.reverse();

    Some(Report {
        free_kib,
        total_kib,
        apps_pool_kib,
        heap_free_kib,
        heap_kib,
        pm_heap_free_kib,
        running_procs,
        app_limit,
        refused,
        pressure,
        total_closed,
        apps,
        closed,
    })
}

fn parse_proc(name: &str, val: &str) -> Option<ProcEntry> {
    if name.is_empty() {
        return None;
    }
    let (sizes, meta_with_close) = val.split_once('(')?;
    let meta = meta_with_close.strip_suffix(')')?;
    let (pages_s, surface_s) = sizes.split_once('+')?;
    let pages_kib = pages_s.parse().ok()?;
    let surface_kib = surface_s.parse().ok()?;
    let mut fields = meta.split(',');
    let tables = fields.next()?.strip_prefix('t')?.parse().ok()?;
    let state = match fields.next()? {
        "fg" => ProcState::Foreground,
        "visible" => ProcState::Visible,
        "cached" => ProcState::Cached,
        "frozen" => ProcState::Frozen,
        _ => return None,
    };
    let owner = fields
        .next()
        .map(|s| s.strip_prefix("owner=").unwrap_or(s))
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    Some(ProcEntry {
        name: name.into(),
        owner: owner.into(),
        pages_kib,
        surface_kib,
        tables,
        state,
    })
}

fn parse_closed_item(item: &str, installed: &[Installed]) -> Option<ClosedApp> {
    let (before_at, at_s) = item.rsplit_once('@')?;
    let at_s = at_s.parse().ok()?;
    let (name_and_reason, kib_s) = before_at.rsplit_once(':')?;
    let kib = kib_s.parse().ok()?;
    let (name, reason) = name_and_reason.split_once(':')?;
    if name.is_empty() {
        return None;
    }
    Some(ClosedApp {
        title: pages::app_title(name, installed),
        name: name.into(),
        reason: reason.replace('_', " "),
        kib,
        at_s,
    })
}

/// Format a KiB value as `(number, unit)` for the top figure / readout.
pub fn format_figure(kib: u64) -> (String, &'static str) {
    if kib < 1024 {
        return (kib.to_string(), "KiB");
    }
    if kib < 10 * 1024 {
        let tenths = (kib * 10 + 512) / 1024;
        if tenths % 10 == 0 {
            return ((tenths / 10).to_string(), "MiB");
        }
        return (format!("{}.{}", tenths / 10, tenths % 10), "MiB");
    }
    if kib < 1024 * 1024 {
        return (((kib + 512) / 1024).to_string(), "MiB");
    }
    let tenths = (kib * 10 + 512 * 1024) / (1024 * 1024);
    if tenths % 10 == 0 {
        ((tenths / 10).to_string(), "GiB")
    } else {
        (format!("{}.{}", tenths / 10, tenths % 10), "GiB")
    }
}

/// Format a KiB size for rows ("512 KiB", "4.5 MiB", "58 MiB", "1.2 GiB").
pub fn format_kib(kib: u64) -> String {
    let (value, unit) = format_figure(kib);
    format!("{value} {unit}")
}

/// Format seconds since boot for a closed-app entry.
pub fn format_uptime(at_s: u64) -> String {
    if at_s < 60 {
        format!("at {at_s}s")
    } else if at_s < 3600 {
        format!("at {}m {:02}s", at_s / 60, at_s % 60)
    } else {
        format!("at {}h {:02}m", at_s / 3600, (at_s % 3600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_multiprocess_apps_sorts_largest_first_and_orders_recent_closings() {
        let installed = pages::parse_installed("ladybird\t2048\tLadybird\nmy-app\t1024\tMy App\n");
        let raw = concat!(
            "free=102400 total=300000 apps_pool=262144 heap_free=12000 heap=16384 pm_heap_free=20000 apps=6/12 refused=0 ",
            "Ladybird=20480+9000(t20,visible,ladybird) ",
            "WebContent=30720+0(t25,cached,ladybird) ",
            "WebContent=10240+0(t12,visible,ladybird) ",
            "settings=4096+9000(t10,fg,settings) ",
            "my-app=2048+0(t6,frozen,my-app) ",
            "pressure=low closed=3 last=cache:low_memory:8192@120,maps:out_of_memory:32768@3665\n"
        );
        let r = parse(raw, &installed).expect("valid report");
        assert_eq!(r.free_kib, 102400);
        assert_eq!(r.pool_kib(), 262144);
        assert_eq!(r.used_kib(), 262144 - 102400);
        assert_eq!(r.running_procs, 6);
        assert_eq!(r.app_limit, 12);
        assert_eq!(r.pressure, Pressure::Low);
        assert_eq!(r.total_closed, 3);

        // Two WebContent entries plus Ladybird all merge under owner `ladybird`,
        // keeping the highest-activity state (`Visible` > `Cached`).
        assert_eq!(r.apps.len(), 3);
        assert_eq!(r.apps[0].owner, "ladybird");
        assert_eq!(r.apps[0].title, "Ladybird");
        assert_eq!(r.apps[0].pages_kib, 20480 + 30720 + 10240);
        assert_eq!(r.apps[0].surface_kib, 9000);
        assert_eq!(r.apps[0].total_kib(), 70440);
        assert_eq!(r.apps[0].procs, 3);
        assert_eq!(r.apps[0].state, ProcState::Visible);
        assert_eq!(r.apps[0].caption(), "Visible \u{b7} 3 processes");

        assert_eq!(r.apps[1].owner, "settings");
        assert_eq!(r.apps[1].total_kib(), 13096);
        assert_eq!(r.apps[1].procs, 1);
        assert_eq!(r.apps[1].state, ProcState::Foreground);
        assert_eq!(r.apps[1].caption(), "Foreground");

        assert_eq!(r.apps[2].owner, "my-app");
        assert_eq!(r.apps[2].title, "My App");
        assert_eq!(r.apps[2].state, ProcState::Frozen);

        // Most recent closing comes first.
        assert_eq!(r.closed.len(), 2);
        assert_eq!(r.closed[0].title, "Maps");
        assert_eq!(r.closed[0].reason, "out of memory");
        assert_eq!(r.closed[0].kib, 32768);
        assert_eq!(r.closed[0].caption(), "out of memory \u{b7} at 1h 01m");
        assert_eq!(r.closed[1].title, "Cache");
        assert_eq!(r.closed[1].reason, "low memory");
        assert_eq!(r.closed[1].caption(), "low memory \u{b7} at 2m 00s");
    }

    #[test]
    fn parses_legacy_entries_without_owner_and_rejects_invalid_answers() {
        let legacy = "free=65536 total=131072 apps_pool=131072 apps=2/8 refused=0 notes=4096+0(t8,cached) settings=8192+4096(t10,fg) pressure=critical closed=0";
        let r = parse(legacy, &[]).expect("legacy format");
        assert_eq!(r.pressure, Pressure::Critical);
        assert_eq!(r.apps.len(), 2);
        assert_eq!(r.apps[0].owner, "settings");
        assert_eq!(r.apps[1].owner, "notes");
        assert!(r.closed.is_empty());

        assert_eq!(parse("", &[]), None);
        assert_eq!(parse("ok\n", &[]), None);
        assert_eq!(parse("error unknown command\n", &[]), None);
        assert_eq!(parse("pressure=normal closed=0", &[]), None);
    }

    #[test]
    fn sample_report_is_deterministic_and_grouped() {
        let r = sample(&[]);
        assert_eq!(r.pressure, Pressure::Normal);
        assert_eq!(r.apps[0].owner, "ladybird");
        assert_eq!(r.apps[0].procs, 3);
        assert_eq!(r.closed.len(), 2);
        assert_eq!(r.closed[0].name, "maps");
    }

    #[test]
    fn formats_sizes_and_uptime_cleanly() {
        assert_eq!(format_kib(0), "0 KiB");
        assert_eq!(format_kib(512), "512 KiB");
        assert_eq!(format_kib(1024), "1 MiB");
        assert_eq!(format_kib(4608), "4.5 MiB");
        assert_eq!(format_kib(15 * 1024), "15 MiB");
        assert_eq!(format_kib(1024 * 1024), "1 GiB");
        assert_eq!(format_kib(1536 * 1024), "1.5 GiB");
        assert_eq!(format_uptime(45), "at 45s");
        assert_eq!(format_uptime(125), "at 2m 05s");
        assert_eq!(format_uptime(3665), "at 1h 01m");
    }
}
