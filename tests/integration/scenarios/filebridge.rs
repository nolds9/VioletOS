//! The file bridge (component 29): /data out of the Open Runtime. The
//! shipped server and the runtime's shipped side of it (vfs.rs, datalink.rs)
//! over the shipped Storage: an app's calls reach only its own view, files
//! go through and come back after a restart, a fault fails only the call in
//! flight and restarts the bridge alone, and the Open Runtime holds no
//! Storage capability.
use crate::filebridge::{self as fb, bridge::proto, App, Who};

fn notes() -> Option<App> {
    // An app pushed or written since boot: the minimal profile.
    Some(App { owner: "notes".into(), origin: 2, manifest: String::new() })
}
fn settings() -> Option<App> {
    Some(App { owner: "settings".into(), origin: 0, manifest: "caps: net wifi-admin system\ndata: networks relay certificates\n".into() })
}
fn weather() -> Option<App> {
    // An Agent-built app: a manifest of its own, whose data: lines count for nothing.
    Some(App { owner: "weather".into(), origin: 1, manifest: "caps: net\ndata: networks\n".into() })
}
const ENOENT: i32 = -2;
const EACCES: i32 = -13;

#[test]
fn factory_code_is_visible_only_to_the_image_agent_after_a_restart() {
    for path in ["/data/.publish-code", "/data/.publish-key"] {
        let image_agent = Some(App { owner: "agent".into(), origin: 0, manifest: "caps: system".into() });
        let replacement = Some(App { owner: "agent".into(), origin: 1, manifest: "caps: system".into() });
        let (mut rt, bridge) = fb::phone(vec![image_agent, replacement, notes()]);
        assert!(rt.fs.replace(path, b"test credential", 1));
        assert!(fb::data::sync(&mut rt.fs));
        fb::restart(&bridge, &mut rt);
        // Access checks exercise the actual Files service independently of Runtime.
        let who = rt.who(0, path);
        assert_eq!(rt.fs.read_at_as(&who, path, 0, 32).as_deref(), Some(&b"test credential"[..]));
        assert!(!rt.fs.create_as(&who, path, true, true, 2));
        for i in [1, 2] {
            let who = rt.who(i, path);
            assert!(rt.fs.read_at_as(&who, path, 0, 32).is_none());
        }
    }
}

#[test]
fn an_apps_calls_reach_only_its_own_view() {
    let (mut rt, _b) = fb::phone(vec![notes(), settings(), weather()]);
    // The runtime's own saves name no app: its dot files, another app's, a shared one.
    for (p, d) in [("/data/.settings", &b"city=Lisbon\n"[..]), ("/data/weather.cache", b"sunny"), ("/data/networks", b"home\n")] {
        assert!(rt.fs.replace(p, d, 1), "{p}");
    }
    let me = rt.who(0, "/data/notes");
    assert!(rt.fs.create_as(&me, "/data/notes", true, true, 2));
    assert_eq!(rt.fs.write_as(&me, "/data/notes", 0, false, b"hello", 2).map(|w| w.end), Ok(5));
    assert_eq!(rt.fs.write_as(&me, "/data/notes", 0, true, b", world", 2).map(|w| w.end), Ok(12));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes", 0, 64).as_deref(), Some(&b"hello, world"[..]));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes", 7, 3).as_deref(), Some(&b"wor"[..]));
    assert!(rt.fs.mkdir_as(&me, "/data/notes.d").is_ok());
    // Everything else under /data is not there for it, whatever the
    // runtime's own check (which these calls skip) would have said.
    for p in ["/data/.settings", "/data/weather.cache", "/data/networks", "/data/notesx", "/data/.grants"] {
        let w = rt.who(0, p);
        assert!(rt.fs.stat_as(&w, p).is_none(), "{p}");
        assert_eq!(rt.fs.read_at_as(&w, p, 0, 64), None, "{p}");
        assert!(!rt.fs.create_as(&w, p, true, true, 3), "{p}");
        assert_eq!(rt.fs.write_as(&w, p, 0, false, b"x", 3), Err(ENOENT), "{p}");
        assert_eq!(rt.fs.resize_as(&w, p, 0, 3), Err(ENOENT), "{p}");
        assert_eq!(rt.fs.unlink_as(&w, p, false), Err(ENOENT), "{p}");
        assert_eq!(rt.fs.rename_as(&w, p, "/data/notes.stolen"), Err(ENOENT), "{p}");
    }
    // Nor can it move its own file onto another's name, or make /data's names.
    assert_eq!(rt.fs.rename_as(&me, "/data/notes", "/data/weather.cache"), Err(ENOENT));
    assert_eq!(rt.fs.mkdir_as(&me, "/data"), Err(EACCES));
    // Its listing of /data has its own names only; /data itself is there.
    let names: Vec<String> = rt.fs.list_as(&me, "/data").into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["notes", "notes.d"]);
    assert!(rt.fs.stat_as(&me, "/data").is_some());
    // Settings' image manifest shares networks; an installed app's naming it does not.
    let s = rt.who(1, "/data/networks");
    assert_eq!(rt.fs.read_at_as(&s, "/data/networks", 0, 64).as_deref(), Some(&b"home\n"[..]));
    let w = rt.who(2, "/data/networks");
    assert_eq!(rt.fs.read_at_as(&w, "/data/networks", 0, 64), None);
    assert_eq!(rt.fs.read_at_as(&w, "/data/weather.cache", 0, 64).as_deref(), Some(&b"sunny"[..]));
    // The runtime's own requests reach all of /data.
    assert_eq!(rt.fs.with("/data/notes", |d| d.to_vec()).as_deref(), Some(&b"hello, world"[..]));
    assert_eq!(rt.fs.list("/data").len(), 5);
    // A raw request for an app is held to the rule too, and nothing but a
    // resolved path under /data is served, even for the runtime.
    let ask = |owner: &str, path: &str| fb::ask(proto::STAT, 0, &[], &proto::Paths { owner, origin: 2, manifest: "", path, path2: "" }, &[]).op as i32;
    assert_eq!(ask("notes", "/data/.settings"), ENOENT);
    assert_eq!(ask("notes", "/data/notes"), 0);
    for p in ["/apps/home", "/tmp/x", "/data/../apps/home", "/data//notes", "/data/./notes", "data/notes", "/datax"] {
        assert_eq!(ask("", p), ENOENT, "{p}");
    }
    // A request with an owner that can own nothing reaches no file.
    assert_eq!(ask("/", "/data/notes"), ENOENT);
}

#[test]
fn files_go_through_the_bridge_and_come_back_after_a_restart() {
    let (mut rt, b) = fb::phone(vec![notes()]);
    let me = rt.who(0, "/data/notes");
    // A file larger than one request (the test volume is small: an app may
    // hold a quarter of it), a folder with a file in it, a rename,
    // a move in from /tmp (the runtime's) and one out to /tmp.
    let big: Vec<u8> = (0..60_000u32).map(|i| (i * 7 % 251) as u8).collect();
    assert!(rt.fs.create_as(&me, "/data/notes.big", true, true, 5));
    assert_eq!(rt.fs.write_as(&me, "/data/notes.big", 0, false, &big, 5).map(|w| w.end), Ok(big.len() as u64));
    assert_eq!(rt.fs.stat_as(&me, "/data/notes.big").map(|s| s.size), Some(big.len() as u64));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.big", 0, 1 << 20).as_deref(), Some(&big[..]));
    assert_eq!(rt.fs.rename_as(&me, "/data/notes.big", "/data/notes.bigger"), Ok(()));
    assert!(rt.fs.stat_as(&me, "/data/notes.big").is_none());
    assert_eq!(rt.fs.mkdir_as(&me, "/data/notes"), Ok(()));
    assert!(rt.fs.create_as(&me, "/data/notes/a.txt", true, false, 6));
    assert_eq!(rt.fs.write_as(&me, "/data/notes/a.txt", 3, false, b"abc", 6).map(|w| w.end), Ok(6));
    assert_eq!(rt.fs.resize_as(&me, "/data/notes/a.txt", 5, 6), Ok(()));
    assert!(rt.fs.local_mut().replace("/tmp/x", b"from tmp", 7));
    assert_eq!(rt.fs.rename_as(&me, "/tmp/x", "/data/notes.moved"), Ok(()));
    assert!(rt.fs.local().contents("/tmp/x").is_none());
    assert!(rt.fs.create_as(&me, "/data/notes.out", true, true, 7) && rt.fs.write_as(&me, "/data/notes.out", 0, false, b"out", 7).is_ok());
    assert_eq!(rt.fs.rename_as(&me, "/data/notes.out", "/tmp/out"), Ok(()));
    assert_eq!(rt.fs.local().contents("/tmp/out"), Some(&b"out"[..]));
    // An app's file is on the volume, not in the bridge's memory: its size
    // is bounded by its owner's quota (EDQUOT), not by 16 MiB (EFBIG).
    // (Here the quota lets in the first block of two, far past 16 MiB.)
    assert_eq!(rt.fs.write_as(&me, "/data/notes/a.txt", 17 << 20, false, &[7; 8192], 8).map(|w| w.end), Ok((17 << 20) + 4096));
    assert_eq!(rt.fs.write_as(&me, "/data/notes/a.txt", 18 << 20, false, &[7; 8192], 8), Err(-122));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes/a.txt", (17 << 20) - 1, 3), Some(vec![0, 7, 7]));
    assert_eq!(rt.fs.resize_as(&me, "/data/notes/a.txt", 5, 8), Ok(()));
    assert!(b.borrow().server.fs.list("/data").is_empty(), "the bridge holds none of the app's files");
    // An fsync of a file waits for the write-back's passes (Wait::Sync on
    // the phone), then says it is stored.
    let sync = fb::data::fsync(&mut rt.fs, &me, Some("/data/notes.bigger"), 0, 1);
    let mut answer = match sync {
        fb::data::Sync::Now(r) => Some(r),
        fb::data::Sync::Later(id) => {
            let mut a = None;
            for _ in 0..1000 {
                fb::data::flush(&mut rt.fs);
                a = fb::data::answer(id, 0);
                if a.is_some() {
                    break;
                }
            }
            a
        }
    };
    assert_eq!(answer.take(), Some(0));
    // An fsync of a file or folder outside /data has nothing to store and
    // answers 0 at once, as on 32-bit (data.rs), without asking the bridge.
    for p in ["/tmp/out", "/tmp", "/apps/home", "/", "/datax"] {
        assert!(matches!(fb::data::fsync(&mut rt.fs, &me, Some(p), 0, 1), fb::data::Sync::Now(0)), "{p}");
    }
    // The runtime's own small files: whether the volume holds them as they are.
    assert!(rt.fs.replace("/data/.shield-mode", b"sealed", 9) && !rt.fs.saved("/data/.shield-mode", b"sealed"));
    assert!(fb::data::sync(&mut rt.fs) && rt.fs.saved("/data/.shield-mode", b"sealed"));
    // After a clean restart the bridge has them all from Storage.
    fb::restart(&b, &mut rt);
    let me = rt.who(0, "/data/notes");
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.bigger", 0, 1 << 20).as_deref(), Some(&big[..]));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes/a.txt", 0, 64).as_deref(), Some(&b"\0\0\0ab"[..]));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.moved", 0, 64).as_deref(), Some(&b"from tmp"[..]));
    let mut names: Vec<String> = rt.fs.list_as(&me, "/data").into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, ["notes", "notes.bigger", "notes.moved"]);
    assert_eq!(rt.fs.with("/data/.shield-mode", |d| d.to_vec()).as_deref(), Some(&b"sealed"[..]));
}

#[test]
fn a_fault_in_the_bridge_fails_the_call_in_flight_and_restarts_it_alone() {
    let (mut rt, b) = fb::phone(vec![notes()]);
    let me = rt.who(0, "/data/notes");
    assert!(rt.fs.create_as(&me, "/data/notes", true, true, 1) && rt.fs.write_as(&me, "/data/notes", 0, false, b"kept", 1).is_ok());
    assert!(fb::data::sync(&mut rt.fs), "on the volume");
    assert!(rt.fs.local_mut().replace("/tmp/scratch", b"the runtime's", 1));
    // A write no commit covers yet, and an fsync waiting for the commit.
    assert!(rt.fs.create_as(&me, "/data/notes.more", true, true, 2) && rt.fs.write_as(&me, "/data/notes.more", 0, false, b"more", 2).is_ok());
    let fb::data::Sync::Later(id) = fb::data::fsync(&mut rt.fs, &me, Some("/data/notes.more"), 0, 2) else { panic!("the fsync waits for the passes") };
    // The bridge faults on the next request: that call fails with EIO, the
    // runtime sees the new start and reads /data into the new bridge.
    b.borrow_mut().fault_next = true;
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes", 0, 64), None, "the call in flight fails");
    assert_eq!(fb::data::restarts(), 1);
    assert_eq!(b.borrow().server.starts, 2);
    assert!(fb::data::kept(), "/data was read into the new bridge");
    // An app's files were never the bridge's: Storage has them, the write
    // the bridge had passed on included. The fsync that waited is answered
    // EIO, not left waiting: nothing has said the write is durable.
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes", 0, 64).as_deref(), Some(&b"kept"[..]));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.more", 0, 64).as_deref(), Some(&b"more"[..]));
    assert_eq!(fb::data::answer(id, 0), Some(-5));
    // The runtime's own files were never the bridge's; new calls go on.
    assert_eq!(rt.fs.local().contents("/tmp/scratch"), Some(&b"the runtime's"[..]));
    assert!(rt.fs.create_as(&me, "/data/notes.after", true, true, 3));
    assert!(fb::data::sync(&mut rt.fs));
    assert_eq!(fb::data::restarts(), 1);
    // An emulator image's probe request (proto.rs PROBE_FAULT) is refused by
    // a build without the probe: it does not fault the bridge.
    assert_eq!(fb::data::probe_fault(), proto::EINVAL);
}

#[test]
fn the_bridge_relays_only_what_the_runtime_still_asks_of_storage() {
    // phone(): the volume key request at boot went through RELAY.
    let (_rt, b) = fb::phone(vec![notes()]);
    assert!(b.borrow().seen.contains(&proto::RELAY));
    use fb::data::writeback::{proto as vfs, Port};
    let mut port = fb::data::Storage(0);
    // The eMMC facts (zeros off the handset), relayed.
    assert_eq!(port.call(&vfs::Req { op: vfs::DISK_INFO, ..Default::default() }, b"", &[]).status, 0);
    // A request for /data's files, or one with a path or an app named, is
    // not relayed: those are reached through the bridge's own requests only.
    for (op, path) in [(vfs::LIST, &b""[..]), (vfs::READ, b"notes"), (vfs::PUT, b"notes"), (vfs::REMOVE, b".grants"), (vfs::SETPIN, b""), (vfs::DISK_INFO, b"x")] {
        assert_eq!(port.call(&vfs::Req { op, ..Default::default() }, path, &[]).status, proto::EINVAL, "op {op}");
    }
    // Sectors: never with the filesystem's bit, never another op.
    assert_eq!(fb::data::app_call(crate::protocol::EXECUTE, vfs::VFS | 1, 1).op, crate::protocol::OFFLINE);
    assert_eq!(fb::data::app_call(7, 0, 0).op, crate::protocol::OFFLINE);
    let refused = b.borrow().server.refused;
    assert!(refused >= 8, "{refused}");
}

/// A page-in's read of the app extent that neither side waits for
/// (SECTORS_SEND, SECTORS_TAKE: runtime/open/pagein.rs): the sectors a
/// waited-for read gets (this small test disk has no app extent: Storage
/// answers OFFLINE, and the read taken later failed), one request at a
/// time, never the slot.
#[test]
fn a_read_of_the_app_extent_is_sent_and_taken_later() {
    let (_rt, _b) = fb::phone(vec![notes()]);
    assert_eq!(fb::data::app_call(crate::protocol::GET, 8, 4).op, crate::protocol::OFFLINE);
    assert!(fb::data::app_send(8, 4));
    assert!(!fb::data::app_send(9, 1), "a second read before the first was taken");
    let mut got = Vec::new();
    assert_eq!(fb::data::app_take(&mut got), Some(false), "a failed read taken as read");
    assert_eq!(fb::data::app_take(&mut got), Some(false), "nothing asked");
    assert!(fb::data::app_send(9, 1), "the next read, once the last was taken");
    assert_eq!(fb::data::app_take(&mut got), Some(false));
    assert!(!fb::data::app_send(proto::SLOT | 8, 1), "the boot slot");
    assert!(!fb::data::app_send(8, 129), "more than a window");
}

#[test]
fn the_open_runtime_holds_no_storage_capability() {
    // On AArch64 /data is the bridge's: data is datalink.rs, which (with
    // volume.rs and update.rs, which it serves) names neither Runtime's
    // endpoint nor Storage's window; the supervisor maps that window into
    // the bridge instead of the Open Runtime whenever the bridge runs, gives
    // the bridge alone a Runtime endpoint for Storage's lane, and Runtime
    // refuses that lane to the Open Runtime while the bridge runs
    // (runtime/process.rs `the_file_bridge_asks_for_storage_only`).
    let runtime = include_str!("../../../runtime/open/mod.rs");
    assert!(runtime.contains("#[cfg_attr(target_arch = \"aarch64\", path = \"datalink.rs\")]\npub mod data;"));
    for (name, src) in [
        ("datalink.rs", include_str!("../../../runtime/open/datalink.rs")),
        ("volume.rs", include_str!("../../../runtime/open/volume.rs")),
        ("update.rs", include_str!("../../../runtime/open/update.rs")),
        ("vfs.rs", include_str!("../../../runtime/open/vfs.rs")),
    ] {
        assert!(!src.contains("SLOT_RUNTIME") && !src.contains("STORAGE_WINDOW") && !src.contains("0x0913"), "{name} reaches Storage itself");
    }
    let supervisor = include_str!("../../../system/supervisor/supervisor.c");
    assert!(supervisor.contains(
        "      if (files_run())\n        map_shared(frame, &procs[FILES].task, FILES_STORAGE_WINDOW + i * PAGE, seL4_AllRights);\n      else\n        map_shared(frame, t, 0x09130000 + i * PAGE, seL4_AllRights);"
    ));
    assert!(supervisor.contains("grant(&procs[FILES].task, FILES_SLOT_RUNTIME, procs[RUNTIME].ep, FILES_RUNTIME_BADGE, false);"));
    assert!(supervisor.contains("if (VM_AARCH64 && found[OPEN_RT] && !found[FILES])"));
    let broker = include_str!("../../../runtime/router.rs");
    assert!(broker.contains("if who == FILES_BRIDGE || (who == OPEN_APPS && self.inventory & (1 << FILES_COMPONENT) == 0) =>"));
    // Every path under /data is the bridge's (vfs.rs `bridged`), and the
    // AArch64 runtime's own file layer refuses to lend one out.
    let mut fs = fb::Files::new(&[]);
    assert!(fs.contents("/data/notes").is_none() && fs.writable("/data/notes", true, true, 0).is_none());
    assert!(fs.local_mut().replace("/tmp/t", b"t", 0) && fs.contents("/tmp/t").is_some());
}

#[test]
fn the_bridge_writes_an_update_itself() {
    // update.rs on AArch64: the inactive boot slot is reached only through
    // the bridge's UPDATE, which writes the staged piece it holds; the
    // runtime's SECTORS never names the slot.
    let (mut rt, _b) = fb::phone(vec![notes()]);
    for bit in [proto::SLOT, proto::HASH] {
        assert_eq!(fb::data::app_call(crate::protocol::GET, bit, 0).op, crate::protocol::OFFLINE);
    }
    let piece = "/data/agent.ota-staging";
    // Only an updater's staging file, and only one that is there.
    assert!(rt.fs.replace("/data/notes", b"x", 1));
    assert_eq!(fb::data::update(proto::UPDATE_WRITE, "/data/notes", &[0, 0]).err(), Some(proto::EINVAL));
    assert_eq!(fb::data::update(proto::UPDATE_WRITE, piece, &[0, 0]).err(), Some(proto::ENOENT));
    assert_eq!(fb::data::update(proto::UPDATE_WRITE, piece, &[proto::HASH, 0]).err(), Some(proto::EINVAL));
    // A piece of the wrong exact size stays staged; a good one is read,
    // removed and written by the bridge (2 sectors; the host disk has no slot).
    assert!(rt.fs.replace(piece, &[7u8; 700], 1));
    assert_eq!(fb::data::update(proto::UPDATE_WRITE, piece, &[0, 512]).err(), Some(proto::EINVAL));
    assert!(rt.fs.stat(piece).is_some());
    let (_, n) = fb::data::update(proto::UPDATE_WRITE, piece, &[0, 0]).expect("written");
    assert_eq!(n, 2);
    assert!(rt.fs.absent(piece));
    // The slot's facts and hash are asked of the bridge too.
    assert!(fb::data::update(proto::UPDATE_INFO, "", &[]).is_ok());
    assert!(fb::data::update(proto::UPDATE_HASH, "", &[0, 1]).is_ok());
    assert_eq!(fb::data::update(7, "", &[]).err(), Some(proto::EINVAL));
}

#[test]
fn replacements_publish_only_complete_bytes() {
    let (mut rt, b) = fb::phone(vec![notes(), weather()]);
    let path = "/data/notes.db";
    let me = rt.who(0, path);
    assert!(rt.fs.replace(path, b"old", 1));
    assert!(fb::data::sync(&mut rt.fs));
    let piece = |owner: &str, at: u32, bytes: &[u8]| {
        let paths = proto::Paths { owner, origin: 2, manifest: "", path, path2: "" };
        fb::ask(proto::REPLACE, 6, &[at, 2], &paths, bytes).op as i32
    };
    // Storage shows a replacement under its name when its last piece is
    // there, and takes the pieces only in order.
    assert_eq!(piece("notes", 0, b"abc"), 0);
    assert_eq!(rt.fs.read_at_as(&me, path, 0, 6).as_deref(), Some(&b"old"[..]));
    assert_eq!(piece("weather", 3, b"def"), ENOENT);
    assert_eq!(piece("notes", 2, b"def"), proto::EINVAL);
    assert_eq!(piece("notes", 0, b"abc"), 0);
    fb::restart(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, path, 0, 6).as_deref(), Some(&b"old"[..]));
    let payload = vec![7; proto::DATA_MAX + 3];
    assert!(rt.fs.replace("/tmp/new", &payload, 3));
    let other = rt.who(1, path);
    assert_eq!(rt.fs.rename_as(&other, "/tmp/new", path), Err(ENOENT));
    assert_eq!(rt.fs.local().contents("/tmp/new"), Some(payload.as_slice()));
    assert_eq!(rt.fs.read_at_as(&me, path, 0, 6).as_deref(), Some(&b"old"[..]));
    rt.fs.rename_as(&me, "/tmp/new", path).unwrap();
    assert!(rt.fs.absent("/tmp/new"));
    fb::restart(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, path, 0, payload.len()), Some(payload));
    assert!(rt.fs.replace(path, b"", 4));
    assert_eq!(rt.fs.stat_as(&me, path).unwrap().size, 0);
    // The runtime's own file is the bridge's to hold, whole or not at all.
    let own = |at: u32, bytes: &[u8]| {
        let paths = proto::Paths { owner: "", origin: 2, manifest: "", path: "/data/.settings", path2: "" };
        fb::ask(proto::REPLACE, 6, &[at, 2], &paths, bytes).op as i32
    };
    assert_eq!(own(0, b"abc"), 0);
    assert!(b.borrow().server.fs.contents("/data/.settings").is_none() && b.borrow().server.fs.changed.is_empty());
    assert_eq!(own(3, b"def"), 0);
    assert_eq!(b.borrow().server.fs.contents("/data/.settings"), Some(&b"abcdef"[..]));
}

#[test]
fn empty_writes_validate_without_touching_contents_or_metadata() {
    let (mut rt, _b) = fb::phone(vec![notes(), weather()]);
    let me = rt.who(0, "/data/notes");
    let other = rt.who(1, "/data/notes");
    for (path, size) in [("/tmp/local", 3), ("/data/notes", 3), ("/data/notes.db", 80000), ("/data/.settings", 3)] {
        let who = if path == "/data/.settings" { Who::RUNTIME } else { me.clone() };
        assert!(rt.fs.replace(path, &vec![5; size], 1));
        assert!(fb::data::sync(&mut rt.fs));
        let before = rt.fs.stat_as(&who, path).unwrap();
        for append in [false, true] {
            let w = rt.fs.write_as(&who, path, u64::MAX, append, &[], 8).unwrap();
            assert_eq!((w.count, w.end), (0, u64::MAX));
        }
        let after = rt.fs.stat_as(&who, path).unwrap();
        assert_eq!((after.size, after.mtime), (before.size, before.mtime));
        assert_eq!(rt.fs.read_at_as(&who, path, 0, size), Some(vec![5; size]));
    }
    assert_eq!(rt.fs.write_as(&other, "/data/notes", 0, false, &[], 9), Err(ENOENT));
    assert_eq!(rt.fs.write_as(&me, "/data/notes.none", 0, false, &[], 9), Err(proto::EIO));
}

#[test]
fn quota_returns_the_accepted_count_and_append_position() {
    // Stop both within the first window and on the request after it.
    for extra_blocks in [13, 14] {
        check_quota(extra_blocks);
    }
}

fn check_quota(extra_blocks: usize) {
    use crate::storage::writeback::{proto::{le32, Req, HELLO, STATFS, QUOTA, EDQUOT}, Port};
    let (mut rt, b) = fb::phone(vec![notes(), weather()]);
    let path = "/data/notes.db";
    let me = rt.who(0, path);
    let other = rt.who(1, path);
    let original = 20 * 4096;
    assert!(rt.fs.replace(path, &vec![3; original], 1));
    assert!(fb::data::sync(&mut rt.fs));
    // Include any pointer blocks Storage charges to the owner.
    let mut port = crate::storage::Port;
    let epoch = port.call(&Req { op: HELLO, ..Req::default() }, b"", &[]).epoch;
    let stat = Req { op: STATFS, epoch, ..Req::default() };
    assert_eq!(port.call(&stat, b"notes.db", &[]).status, 0);
    let blocks = le32(port.data(), 16) as usize + extra_blocks;
    let quota = Req { op: QUOTA, epoch, offset: blocks as u64, mode: 8, ..Req::default() };
    assert_eq!(port.call(&quota, b"notes.db", &[]).status, 0);
    assert_eq!(rt.fs.write_as(&other, path, 0, true, b"x", 2), Err(ENOENT));
    let accepted = extra_blocks * 4096;
    let end = (original + accepted) as u64;
    // By the path, and by an open file's handle: write() itself says how
    // much the quota let in, then that nothing more fits.
    let fb::data::Opened::Stored(h, st) = fb::data::open(&me, path, proto::OPEN_READ | proto::OPEN_WRITE, 2).unwrap() else { panic!("an app's file is Storage's") };
    assert_eq!(st.size, original as u64);
    let w = fb::data::hwrite(h, 7, true, &vec![9; proto::DATA_MAX + 1], 2).unwrap();
    assert_eq!((w.count, w.end), (accepted, end));
    assert_eq!(fb::data::hwrite(h, w.end, false, b"x", 3), Err(EDQUOT));
    assert_eq!(rt.fs.write_as(&me, path, w.end, false, b"x", 3), Err(EDQUOT));
    assert_eq!(fb::data::hstat(h).map(|s| s.size), Some(end));
    fb::data::hclose(h);
    fb::restart(&b, &mut rt);
    assert_eq!(rt.fs.stat_as(&me, path).unwrap().size, end);
    assert_eq!(rt.fs.read_at_as(&me, path, original as u64 - 1, 2), Some(vec![3, 9]));
    assert_eq!(rt.fs.read_at_as(&me, path, end - 1, 2), Some(vec![9]));
    rt.fs.resize_as(&me, path, 11, 4).unwrap();
    fb::restart(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, path, 0, 20), Some(vec![3; 11]));
}

/// statfs() of /data says what the app itself may still store: it goes down
/// as the app writes, says nothing of another app's use, is what a write
/// then finds, and comes back when the app removes its files.
#[test]
fn statfs_says_what_the_app_may_still_store() {
    use crate::filebridge::fs::{statfs64, Space};
    // A disk of 1 GiB, as the Mac's Preview has.
    let (mut rt, b) = fb::phone_with(2048 * 1024, vec![notes(), weather(), settings()]);
    let (me, other) = (rt.who(0, "/data"), rt.who(1, "/data"));
    let start = fb::data::statfs(&me).unwrap();
    assert!(start.free > 0 && start.free < start.blocks / 3, "a quarter of the volume: {start:?}");
    assert!(start.files_free > 0 && start.files_free < start.files);
    assert_eq!(rt.fs.mkdir_as(&me, "/data/notes.d"), Ok(()));
    let path = "/data/notes.d/book.part";
    let bits = proto::OPEN_READ | proto::OPEN_WRITE | proto::OPEN_MAKE;
    let Ok(fb::data::Opened::Stored(h, _)) = fb::data::open(&me, path, bits, 1) else { panic!("open") };
    let w = fb::data::hwrite(h, 0, false, &vec![7; 1 << 20], 1).unwrap();
    assert_eq!(w.count, 1 << 20);
    let after = fb::data::statfs(&me).unwrap();
    assert!((256..264).contains(&(start.free - after.free)), "{start:?} {after:?}");
    assert_eq!(start.files_free - after.files_free, 2, "the folder and the file");
    assert_eq!(fb::data::statfs(&other).unwrap(), start, "another app's quota is its own");
    // Write what it says there is room for: all but the pointer blocks fits,
    // then nothing does.
    let mut end = w.end;
    let error = loop {
        match fb::data::hwrite(h, end, false, &vec![9; 1 << 20], 2) {
            Ok(w) => end = w.end,
            Err(e) => break e,
        }
    };
    let (said, fitted) = (after.free as u64 * 4096, end - w.end);
    assert_eq!(error, -122);
    assert!(fitted <= said && said - fitted < said / 100, "said {said}, took {fitted}");
    // (The last block may be one that would need a pointer block beside it.)
    assert!(fb::data::statfs(&me).unwrap().free <= 1);
    fb::data::hclose(h);
    assert_eq!(rt.fs.unlink_as(&me, path, false), Ok(()));
    assert_eq!(rt.fs.unlink_as(&me, "/data/notes.d", true), Ok(()));
    assert_eq!(fb::data::statfs(&me).unwrap(), start, "removed: the room is back");
    // A bridge that faulted answers EIO once, then as before.
    b.borrow_mut().fault_next = true;
    assert_eq!(fb::data::statfs(&me), Err(proto::EIO));
    assert_eq!(fb::data::statfs(&me).unwrap(), start);
    // As a program reads it: struct statfs64.
    let s = statfs64(Space { blocks: 5, free: 4, files: 3, files_free: 2 });
    let wide = |at: usize| u64::from_le_bytes(s[at..at + 8].try_into().unwrap());
    let word = |at: usize| u32::from_le_bytes(s[at..at + 4].try_into().unwrap());
    assert_eq!([8, 16, 24, 32, 40].map(wide), [5, 4, 4, 3, 2]);
    assert_eq!([4, 56, 60].map(word), [4096, 255, 4096]);
}

/// An app's files are on the volume and nowhere else: the bridge holds
/// none of their bytes, at any size, before a commit or after it.
#[test]
fn an_apps_files_are_read_and_written_on_the_volume_not_in_the_bridge() {
    let (mut rt, b) = fb::phone(vec![notes()]);
    let me = rt.who(0, "/data/notes");
    let path = "/data/notes.big";
    let payload: Vec<u8> = (0..80_000usize).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    assert!(rt.fs.create_as(&me, path, true, true, 1));
    let mut off = 0u64;
    for chunk in payload.chunks(32 * 1024) {
        off = rt.fs.write_as(&me, path, off, false, chunk, 1).expect("write").end;
    }
    assert_eq!(off, payload.len() as u64);
    let nothing_here = || {
        let b = b.borrow();
        assert!(b.server.fs.stat(path).is_none() && b.server.fs.changed.is_empty() && b.server.fs.list("/data").is_empty());
    };
    nothing_here();
    let read_all = |rt: &mut fb::Runtime| {
        let mut back = Vec::new();
        while back.len() < payload.len() {
            let part = rt.fs.read_at_as(&me, path, back.len() as u64, 40_000).expect("read");
            assert!(!part.is_empty());
            back.extend_from_slice(&part);
        }
        back
    };
    assert_eq!(read_all(&mut rt), payload, "before any commit");
    assert!(fb::data::sync(&mut rt.fs));
    assert_eq!(read_all(&mut rt), payload);
    fb::restart(&b, &mut rt);
    nothing_here();
    assert_eq!(rt.fs.read_at_as(&me, path, 70_000, 32).as_deref(), Some(&payload[70_000..70_032]));
    assert_eq!(rt.fs.write_as(&me, path, 70_000, false, b"VIOLETOS", 2).map(|w| w.end), Ok(70_008));
    assert_eq!(rt.fs.read_at_as(&me, path, 70_000, 8).as_deref(), Some(&b"VIOLETOS"[..]));
    // SQLite opens its database O_RDWR | O_CREAT at every start, and its
    // recovery renames one it cannot read: neither touches the bytes.
    assert!(rt.fs.create_as(&me, path, true, false, 2));
    let broken = "/data/notes.big.broken";
    assert_eq!(rt.fs.rename_as(&me, path, broken), Ok(()));
    assert_eq!(rt.fs.rename_as(&me, broken, path), Ok(()));
    fb::restart(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, path, 70_000, 8).as_deref(), Some(&b"VIOLETOS"[..]));
    assert_eq!(rt.fs.read_at_as(&me, path, 0, 70_000).as_deref(), Some(&payload[..70_000]));
}

/// An open file is the file, not its name (Storage's handle): it is read
/// and written after an unlink and after a rename over it, a new file under
/// the old name is another file, and the last close frees it.
#[test]
fn an_open_file_outlives_its_name_and_a_rename_over_it() {
    let (mut rt, b) = fb::phone(vec![notes(), weather()]);
    let me = rt.who(0, "/data/notes");
    let open = |who: &Who, path: &str, bits: u32| match fb::data::open(who, path, bits, 1) {
        Ok(fb::data::Opened::Stored(h, _)) => Ok(h),
        Ok(fb::data::Opened::Here) => panic!("{path} is Storage's to hold"),
        Err(e) => Err(e),
    };
    let rw = proto::OPEN_READ | proto::OPEN_WRITE;
    assert_eq!(open(&me, "/data/notes.db", rw), Err(ENOENT));
    let h = open(&me, "/data/notes.db", rw | proto::OPEN_MAKE).unwrap();
    assert_eq!(open(&me, "/data/notes.db", rw | proto::OPEN_MAKE | proto::OPEN_NEW), Err(-17));
    // Another app cannot open it, by any name.
    assert_eq!(open(&rt.who(1, "/data/notes.db"), "/data/notes.db", proto::OPEN_READ), Err(ENOENT));
    assert_eq!(fb::data::hwrite(h, 0, false, b"journal", 1).map(|w| w.end), Ok(7));
    // unlink: the name is gone, the file is not.
    assert_eq!(rt.fs.unlink_as(&me, "/data/notes.db", false), Ok(()));
    assert!(rt.fs.stat_as(&me, "/data/notes.db").is_none());
    assert_eq!(fb::data::hread(h, 0, 64).as_deref(), Ok(&b"journal"[..]));
    assert_eq!(fb::data::hwrite(h, 0, true, b"+more", 2).map(|w| w.end), Ok(12));
    assert_eq!(fb::data::hstat(h).map(|s| s.size), Some(12));
    // A new file under the old name is another file.
    let new = open(&me, "/data/notes.db", rw | proto::OPEN_MAKE).unwrap();
    assert_eq!(fb::data::hwrite(new, 0, false, b"new", 3).map(|w| w.end), Ok(3));
    assert_eq!(fb::data::hread(h, 0, 64).as_deref(), Ok(&b"journal+more"[..]));
    // A rename over an open file (SQLite's journal, an atomic save).
    assert!(rt.fs.replace("/data/notes.tmp", b"saved", 4));
    assert_eq!(rt.fs.rename_as(&me, "/data/notes.tmp", "/data/notes.db"), Ok(()));
    assert_eq!(fb::data::hread(new, 0, 64).as_deref(), Ok(&b"new"[..]));
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.db", 0, 64).as_deref(), Some(&b"saved"[..]));
    assert_eq!(fb::data::hresize(new, 1, 5), Ok(()));
    assert_eq!(fb::data::hread(new, 0, 64).as_deref(), Ok(&b"n"[..]));
    // The handles are Storage's: a fault in the bridge loses none of them.
    b.borrow_mut().fault_next = true;
    assert!(rt.fs.stat_as(&me, "/data/notes.db").is_none(), "the call in flight fails");
    assert_eq!(fb::data::hread(h, 7, 64).as_deref(), Ok(&b"+more"[..]));
    // The listing shows names only; the last close frees each file.
    let names: Vec<String> = rt.fs.list_as(&me, "/data").into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["notes.db"]);
    fb::data::hclose(h);
    fb::data::hclose(new);
    assert_eq!(fb::data::hread(h, 0, 1), Err(-9));
    assert!(fb::data::sync(&mut rt.fs));
    fb::power_cut(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.db", 0, 64).as_deref(), Some(&b"saved"[..]));
    assert_eq!(rt.fs.list_as(&Who::RUNTIME, "/data").len(), 1);
}

/// The memory of the test's processes, as mapsync.rs sees an app's.
#[derive(Default)]
struct Memory(std::collections::BTreeMap<(usize, u64), u8>);
impl Memory {
    /// mmap: the file's bytes are read in, as syscall.rs `mmap` does.
    fn map(&mut self, who: usize, start: u64, len: u64, h: u64, offset: u64) -> (usize, fb::mapsync::Map) {
        let bytes = fb::data::hread(h, offset, len as usize).unwrap();
        for k in 0..len {
            self.0.insert((who, start + k), bytes.get(k as usize).copied().unwrap_or(0));
        }
        let ino = fb::data::hstat(h).unwrap().inode;
        (who, fb::mapsync::Map { start, end: start + len, ino, handle: h, offset, writes: true })
    }
    fn poke(&mut self, who: usize, va: u64, data: &[u8]) {
        for (k, b) in data.iter().enumerate() {
            *self.0.get_mut(&(who, va + k as u64)).expect("mapped") = *b;
        }
    }
    fn unmap(&mut self, who: usize, from: u64, to: u64) {
        self.0.retain(|&(w, va), _| w != who || va < from || va >= to);
    }
}
impl fb::mapsync::Mem for Memory {
    fn read(&mut self, who: usize, va: u64, len: usize) -> Option<Vec<u8>> {
        (0..len as u64).map(|k| self.0.get(&(who, va + k)).copied()).collect()
    }
    fn write(&mut self, who: usize, va: u64, data: &[u8]) {
        for (k, b) in data.iter().enumerate() {
            if let Some(at) = self.0.get_mut(&(who, va + k as u64)) {
                *at = *b;
            }
        }
    }
}
struct Stored;
impl fb::mapsync::Store for Stored {
    fn size(&mut self, h: u64) -> u64 {
        fb::data::hstat(h).map_or(0, |s| s.size)
    }
    fn read(&mut self, h: u64, at: u64, len: usize) -> Option<Vec<u8>> {
        fb::data::hread(h, at, len).ok()
    }
    fn write(&mut self, h: u64, at: u64, data: &[u8]) -> bool {
        fb::data::hwrite(h, at, false, data, 9).is_ok_and(|w| w.count == data.len())
    }
}

/// A shared mapping of a /data file never puts an old byte over a newer
/// one: what is written to the file reaches its mappings at once, and a
/// write-back sends only what its own process changed (mapsync.rs, the
/// rules syscall.rs applies at write, ftruncate, msync, munmap and exit),
/// over the shipped bridge and Storage.
#[test]
fn a_shared_mapping_written_back_keeps_what_was_written_to_the_file_since() {
    use fb::mapsync::{cut, sync, unmap, written, Mem};
    let (rt, _b) = fb::phone_with(16 * 2048, vec![notes()]);
    let me = rt.who(0, "/data/notes");
    let rw = proto::OPEN_READ | proto::OPEN_WRITE | proto::OPEN_MAKE;
    let Ok(fb::data::Opened::Stored(h, stat)) = fb::data::open(&me, "/data/notes.map", rw, 1) else { panic!("open") };
    let all = |h: u64| fb::data::hread(h, 0, 1 << 20).unwrap();
    const PAGE: u64 = 4096;
    fb::data::hwrite(h, 0, false, &vec![b'.'; 3 * PAGE as usize], 1).unwrap();
    let mut mem = Memory::default();
    // write(): what the runtime does after Storage took the bytes.
    let write = |maps: &[(usize, fb::mapsync::Map)], mem: &mut Memory, at: u64, data: &[u8]| {
        fb::data::hwrite(h, at, false, data, 2).unwrap();
        written(maps, None, stat.inode, at, data, mem);
    };

    // 1. A write() to the file while it is mapped, then munmap.
    let mut maps = vec![mem.map(0, 0x10000, 3 * PAGE, h, 0)];
    mem.poke(0, 0x10000 + 5, b"MAP"); // the app writes into the mapping
    write(&maps, &mut mem, PAGE, b"WRITE"); // and to the file, in a page the mapping left alone
    write(&maps, &mut mem, 100, b"SAME PAGE"); // and in the page it changed
    assert_eq!(mem.read(0, 0x10000 + PAGE, 5).as_deref(), Some(&b"WRITE"[..]), "the mapping shows the write");
    assert!(sync(&maps, 0, 0x10000, 0x10000 + 3 * PAGE, 56 << 10, &mut mem, &mut Stored));
    let file = all(h);
    assert_eq!(&file[5..8], b"MAP");
    assert_eq!(&file[PAGE as usize..PAGE as usize + 5], b"WRITE", "munmap put the old page over the write");
    assert_eq!(&file[100..109], b"SAME PAGE");
    assert_eq!(file.iter().filter(|&&b| b != b'.').count(), 3 + 5 + 9);

    // 2. Two processes map it (a fork: the child's mappings are the parent's)
    // and each changes its own bytes of one page. The child ends first.
    maps.push((1, fb::mapsync::Map { ..maps[0].1 }));
    for k in 0..3 * PAGE {
        let b = mem.0[&(0, 0x10000 + k)];
        mem.0.insert((1, 0x10000 + k), b);
    }
    mem.poke(1, 0x10000 + 2 * PAGE, b"CHILD");
    mem.poke(0, 0x10000 + 2 * PAGE + 64, b"PARENT");
    assert!(sync(&maps, 1, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    assert_eq!(mem.read(0, 0x10000 + 2 * PAGE, 5).as_deref(), Some(&b"CHILD"[..]), "the parent's mapping has the child's bytes");
    assert_eq!(mem.read(0, 0x10000 + 2 * PAGE + 64, 6).as_deref(), Some(&b"PARENT"[..]), "and still its own");
    maps.pop();
    mem.unmap(1, 0, u64::MAX);
    assert!(sync(&maps, 0, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    let file = all(h);
    assert_eq!(&file[2 * PAGE as usize..2 * PAGE as usize + 5], b"CHILD", "the parent's old copy undid the child's write");
    assert_eq!(&file[2 * PAGE as usize + 64..2 * PAGE as usize + 70], b"PARENT");

    // 3. Both changed the same bytes: the later write-back is the file, and
    // nothing else of the page moves.
    maps.push(mem.map(1, 0x80000, PAGE, h, 2 * PAGE));
    mem.poke(0, 0x10000 + 2 * PAGE + 200, b"first");
    mem.poke(1, 0x80000 + 200, b"LATER");
    assert!(sync(&maps, 0, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    assert_eq!(&all(h)[2 * PAGE as usize + 200..2 * PAGE as usize + 205], b"first");
    // (Linux has one page for both: the first write-back is the bytes there.)
    assert_eq!(mem.read(1, 0x80000 + 200, 5).as_deref(), Some(&b"first"[..]));
    mem.poke(1, 0x80000 + 200, b"LATER");
    assert!(sync(&maps, 1, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    let file = all(h);
    assert_eq!(&file[2 * PAGE as usize + 200..2 * PAGE as usize + 205], b"LATER");
    assert_eq!(&file[2 * PAGE as usize..2 * PAGE as usize + 5], b"CHILD");
    maps.pop();

    // 4. The file is cut and grows again: what was cut off stays cut off,
    // and a write-back never makes the file longer.
    fb::data::hresize(h, PAGE, 3).unwrap();
    cut(&maps, stat.inode, PAGE, &mut mem);
    fb::data::hresize(h, 2 * PAGE, 3).unwrap();
    mem.poke(0, 0x10000 + 2 * PAGE + 9, b"past the end");
    assert!(sync(&maps, 0, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    let file = all(h);
    assert_eq!(file.len(), 2 * PAGE as usize);
    assert!(file[PAGE as usize..].iter().all(|&b| b == 0), "bytes cut off came back from the mapping");
    assert_eq!(&file[5..8], b"MAP");

    // 5. The middle page is unmapped and something else is mapped there:
    // the mapping is two, and neither is that page.
    let mut mine: Vec<fb::mapsync::Map> = maps.iter().map(|(_, m)| *m).collect();
    unmap(&mut mine, 0x10000 + PAGE, 0x10000 + 2 * PAGE);
    assert_eq!(mine.len(), 2);
    assert_eq!((mine[0].start, mine[0].end, mine[0].offset), (0x10000, 0x10000 + PAGE, 0));
    assert_eq!((mine[1].start, mine[1].end, mine[1].offset), (0x10000 + 2 * PAGE, 0x10000 + 3 * PAGE, 2 * PAGE));
    let maps: Vec<_> = mine.into_iter().map(|m| (0, m)).collect();
    mem.poke(0, 0x10000 + PAGE, b"another mapping's bytes");
    mem.poke(0, 0x10000, b"kept");
    assert!(sync(&maps, 0, 0, u64::MAX, 56 << 10, &mut mem, &mut Stored));
    let file = all(h);
    assert_eq!(&file[..4], b"kept");
    assert!(file[PAGE as usize..].iter().all(|&b| b == 0), "memory that is no longer the file's was written to it");
    fb::data::hclose(h);
}

/// What the emulator's abi64 app does to one file (targets/qemu64/test-apps/
/// abi64/main.rs `file_progress`), at the bridge: a write that crosses the
/// old 16 MiB bound is taken whole.
#[test]
fn a_write_across_the_old_16_mib_bound_is_taken_whole() {
    let (rt, _b) = fb::phone_with(16 * 2048, vec![notes()]);
    let me = rt.who(0, "/data/notes");
    let rw = proto::OPEN_READ | proto::OPEN_WRITE | proto::OPEN_MAKE | proto::OPEN_EMPTY;
    let Ok(fb::data::Opened::Stored(h, _)) = fb::data::open(&me, "/data/notes.progress", rw, 1) else { panic!("open") };
    assert_eq!(fb::data::hwrite(h, 0, false, &vec![3; 80 * 1024], 1).map(|w| w.count), Ok(80 * 1024));
    assert!(fb::data::sync(&mut { rt }.fs));
    let (limit, window) = (16u64 << 20, 56usize * 1024);
    let start = limit - window as u64;
    let payload = vec![7; window + 1];
    let w = fb::data::hwrite(h, start, false, &payload, 2).unwrap();
    assert_eq!((w.count, w.end), (window + 1, limit + 1));
    assert_eq!(fb::data::hstat(h).map(|s| s.size), Some(limit + 1));
    assert_eq!(fb::data::hread(h, limit - 1, 2).as_deref(), Ok(&[7, 7][..]));
    assert_eq!(fb::data::hresize(h, 80 * 1024, 3), Ok(()));
    assert_eq!(fb::data::hstat(h).map(|s| s.size), Some(80 * 1024));
    fb::data::hclose(h);
}

/// A download written as an app writes it (write() calls larger than one
/// request on an open file, each handed to Storage a piece at a time while
/// the loop serves on: Wait::File) with another app's read going on beside
/// it. The bridge holds none of it. (The emulator's volume is 2 MiB; a
/// file past the old 16 MiB bound is Storage's test,
/// services/storage/tests/vfs_tests.rs.)
#[test]
fn a_large_download_goes_to_the_volume_a_piece_a_pass_while_other_calls_are_served() {
    use crate::storage::writeback::{proto::{Req, HELLO, QUOTA}, Port};
    const MIB: usize = 256 << 10;
    let (mut rt, b) = fb::phone_with(16 * 2048, vec![notes(), weather()]);
    let (me, other) = (rt.who(0, "/data/notes"), rt.who(1, "/data/weather"));
    // Room for it (a handset's quota is the whole volume; a test volume's is not).
    let mut port = crate::storage::Port;
    let epoch = port.call(&Req { op: HELLO, ..Req::default() }, b"", &[]).epoch;
    assert_eq!(port.call(&Req { op: QUOTA, epoch, offset: 400, mode: 64, ..Req::default() }, b"notes.bin", &[]).status, 0);
    assert!(rt.fs.replace("/data/weather.db", &vec![9; 100_000], 1));
    let open = |who: &Who, path: &str, bits: u32| match fb::data::open(who, path, bits, 1) {
        Ok(fb::data::Opened::Stored(h, _)) => h,
        _ => panic!("{path} opens on the volume"),
    };
    let h = open(&me, "/data/notes.bin", proto::OPEN_MAKE | proto::OPEN_READ | proto::OPEN_WRITE);
    let theirs = open(&other, "/data/weather.db", proto::OPEN_READ);
    let block = |k: usize| -> Vec<u8> { (0..MIB).map(|i| (i as u32).wrapping_mul(2654435761).wrapping_add(k as u32 * 40503) as u8 ^ (i >> 11) as u8).collect() };
    let alive = |_: u32| true;
    let run = |id: u32| -> (fb::data::Job, usize) {
        for passes in 1..10_000 {
            fb::data::files_tick(alive);
            fb::data::flush(&mut fb::Files::new(&[]));
            if let Some(done) = fb::data::finished(id) {
                return (done.expect("the job is done"), passes);
            }
        }
        panic!("the job never finished");
    };
    let total = 5 * MIB;
    let mut end = 0u64;
    for k in 0..total / MIB {
        let write = fb::data::submit(1, fb::data::Job::Write { h, at: end, append: false, data: block(k), done: 0, end, now: 2 });
        // The other app's read waits its turn among the pieces, and gets it.
        let read = fb::data::submit(2, fb::data::Job::Read { h: theirs, at: 0, len: 100_000, out: Vec::new() });
        assert!(fb::data::files_busy());
        fb::data::files_tick(alive);
        assert!(fb::data::finished(write).is_none(), "Storage works on the first piece while the loop goes on");
        let (fb::data::Job::Write { done, end: e, .. }, passes) = run(write) else { panic!() };
        assert_eq!((done, e), (MIB, end + MIB as u64));
        assert!(passes > MIB / proto::DATA_MAX, "a piece a pass, not the whole write in one call: {passes}");
        let (fb::data::Job::Read { out, .. }, _) = run(read) else { panic!() };
        assert_eq!(out, vec![9; 100_000]);
        end = e;
    }
    assert!(!fb::data::files_busy());
    assert_eq!(fb::data::hstat(h).map(|s| s.size), Some(total as u64));
    assert!(b.borrow().server.fs.list("/data").is_empty(), "none of it is in the bridge");
    // A job of a process that is gone is dropped; one nobody asked is EIO.
    let orphan = fb::data::submit(7, fb::data::Job::Read { h, at: 0, len: 10, out: Vec::new() });
    fb::data::files_tick(|pid| pid != 7);
    assert!(!fb::data::files_busy());
    assert!(matches!(fb::data::finished(orphan), Some(Err(proto::EIO))));
    // Past the quota: the count that fitted, then the error.
    assert_eq!(port.call(&Req { op: QUOTA, epoch, offset: (total / 4096 + 40) as u64, mode: 64, ..Req::default() }, b"notes.bin", &[]).status, 0);
    let over = fb::data::submit(1, fb::data::Job::Write { h, at: end, append: true, data: block(0), done: 0, end, now: 3 });
    let (fb::data::Job::Write { done, .. }, _) = run(over) else { panic!() };
    assert!(done > 0 && done < MIB && done % 4096 == 0, "{done}");
    let over = fb::data::submit(1, fb::data::Job::Write { h, at: 0, append: true, data: block(0), done: 0, end: 0, now: 3 });
    assert!((0..100).find_map(|_| { fb::data::files_tick(alive); fb::data::finished(over) }).is_some_and(|r| matches!(r, Err(-122))));
    // It is all there after a power cut that follows an fsync, read back
    // by another megabyte-sized read.
    fb::data::hclose(h);
    fb::data::hclose(theirs);
    assert!(fb::data::sync(&mut rt.fs));
    fb::power_cut(&b, &mut rt);
    let h = open(&me, "/data/notes.bin", proto::OPEN_READ);
    for k in [0, 2, 4] {
        let read = fb::data::submit(1, fb::data::Job::Read { h, at: (k * MIB) as u64, len: MIB, out: Vec::new() });
        let (fb::data::Job::Read { out, .. }, _) = run(read) else { panic!() };
        assert!(out == block(k), "piece {k}");
    }
    fb::data::hclose(h);
}

/// fsync's answer is Storage's commit, not the bridge's memory of one: a
/// bridge that faulted and started again cannot say 0 for a write nothing
/// committed. What fsync answered 0 for is there after a power cut; what
/// no fsync covered is not.
#[test]
fn fsync_is_true_after_the_bridge_started_again_and_a_power_cut_shows_it() {
    let (mut rt, b) = fb::phone(vec![notes()]);
    let me = rt.who(0, "/data/notes");
    let fsync = |rt: &mut fb::Runtime, path: &str| match fb::data::fsync(&mut rt.fs, &me, Some(path), 0, 1) {
        fb::data::Sync::Now(r) => r,
        fb::data::Sync::Later(id) => (0..1000).find_map(|_| {
            fb::data::flush(&mut rt.fs);
            fb::data::answer(id, 0)
        }).expect("answered"),
    };
    assert!(rt.fs.create_as(&me, "/data/notes.a", true, true, 1) && rt.fs.write_as(&me, "/data/notes.a", 0, false, b"sent", 1).is_ok());
    // The bridge faults with the write on the volume and no commit made.
    b.borrow_mut().fault_next = true;
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.a", 0, 64), None, "the call in flight fails");
    assert_eq!(fb::data::restarts(), 1);
    assert_eq!(fsync(&mut rt, "/data/notes.a"), 0);
    // (What is written after an fsync and covered by none may be lost or
    // not: Storage commits when it needs the room. Storage's own tests cut
    // the power between the two, services/storage/tests/vfs_tests.rs.)
    fb::power_cut(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.a", 0, 64).as_deref(), Some(&b"sent"[..]));
    // The background pass commits without being asked, within its passes.
    assert!(rt.fs.create_as(&me, "/data/notes.c", true, true, 3) && rt.fs.write_as(&me, "/data/notes.c", 0, false, b"bg", 3).is_ok());
    assert!(fb::data::busy(), "the loop comes round for the commit");
    for _ in 0..200 {
        fb::data::flush(&mut rt.fs);
    }
    assert!(!fb::data::busy());
    fb::power_cut(&b, &mut rt);
    assert_eq!(rt.fs.read_at_as(&me, "/data/notes.c", 0, 64).as_deref(), Some(&b"bg"[..]));
}

#[test]
fn open_files_follow_a_rename_of_their_file_or_its_directory() {
    use crate::open::fs::Fs;
    assert_eq!(Fs::renamed_path("/data/a.tmp", "/data/a.tmp", "/data/a").as_deref(), Some("/data/a"));
    assert_eq!(Fs::renamed_path("/data/d/x/y", "/data/d", "/data/e").as_deref(), Some("/data/e/x/y"));
    assert_eq!(Fs::renamed_path("/data/dd/x", "/data/d", "/data/e"), None, "a sibling with a longer name");
    assert_eq!(Fs::renamed_path("/data/b", "/data/a", "/data/b"), None, "the old file at the new name is not this one");
}

#[test]
fn twin_storage_boundary_tracks_home_layout_and_settings() {
    let (mut rt, _b) = fb::phone(vec![Some(fb::App {
        owner: String::from("home"),
        origin: 1,
        manifest: String::from("read /data\nwrite /data\n"),
    })]);
    let home = rt.who(0, "/data/home.layout");
    let _ = rt.fs.take_twin_dirty();
    let _ = rt.fs.take_settings_dirty();

    // Staging write to /data/home.layout.tmp must NOT mark twin dirty.
    assert!(rt.fs.create_as(&home, "/data/home.layout.tmp", true, true, 1));
    assert!(rt.fs.write_as(&home, "/data/home.layout.tmp", 0, false, b"{\"order\":[\"store\"]}", 1).is_ok());
    assert!(!rt.fs.take_twin_dirty(), "temp staging write must not bump generation");

    // Atomic rename to /data/home.layout (how Home saves tile edits/removals) MUST mark twin dirty.
    assert_eq!(rt.fs.rename_as(&home, "/data/home.layout.tmp", "/data/home.layout"), Ok(()));
    assert!(rt.fs.take_twin_dirty(), "rename onto /data/home.layout must mark twin dirty");
    assert!(!rt.fs.take_twin_dirty(), "take_twin_dirty must clear the flag");

    // Deleting /data/home.layout MUST also mark twin dirty.
    assert_eq!(rt.fs.unlink_as(&home, "/data/home.layout", false), Ok(()));
    assert!(rt.fs.take_twin_dirty(), "unlink of /data/home.layout must mark twin dirty");

    // Replacing /data/.settings marks settings_dirty (not twin_dirty directly).
    assert!(rt.fs.replace("/data/.settings", b"fp.theme=dark\n", 2));
    assert!(!rt.fs.take_twin_dirty());
    assert!(rt.fs.take_settings_dirty());

    // Writing /data/.twin-gen itself must NEVER mark dirty (prevents recursion).
    assert!(rt.fs.replace("/data/.twin-gen", b"42\n", 3));
    assert!(!rt.fs.take_twin_dirty());
    assert!(!rt.fs.take_settings_dirty());
}
