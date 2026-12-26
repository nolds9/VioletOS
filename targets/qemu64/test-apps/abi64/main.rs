//! An AArch64 program's signals and processes under the Open Runtime
//! (targets/qemu/test_system.py --arch aarch64): a handler through signal(3)
//! and raise, an SA_SIGINFO handler's siginfo (the 64-bit layout), a SIGSEGV
//! handler that makes the faulting page writable and returns so the write runs
//! again with the SIMD registers intact, and std::process::Command (musl's
//! posix_spawn: clone with CLONE_VM|CLONE_VFORK, execve, pipes, wait4).
//! It also tries the supervisor's timer (the EL0 physical timer, which the
//! AArch64 kernel gives only to the timekeeper: kernel/sel4/aarch64
//! ellis-timer.patch): a read and two writes must each trap (SIGILL, skipped
//! by its handler), and a sleep afterwards must still end on time.
//! On more than one core: a thread spinning in user code takes a signal sent
//! to it, fork copies while another thread writes as from one instant, and
//! another app's fsync does not hold this app's calls.
use std::os::unix::thread::{JoinHandleExt, RawPthread};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// musl's struct sigaction on AArch64.
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u64; 16],
    flags: i32,
    restorer: usize,
}
const SA_SIGINFO: i32 = 4;
extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn raise(sig: i32) -> i32;
    fn sigaction(sig: i32, act: *const SigAction, old: *mut SigAction) -> i32;
    fn mmap(addr: usize, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> usize;
    fn mprotect(addr: usize, len: usize, prot: i32) -> i32;
    fn pthread_kill(t: RawPthread, sig: i32) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(code: i32) -> !;
}
static HITS: AtomicU64 = AtomicU64::new(0);
static INFO: AtomicU64 = AtomicU64::new(0);
static FAULT: AtomicU64 = AtomicU64::new(0);
static PAGE: AtomicU64 = AtomicU64::new(0);
static ILL: AtomicU64 = AtomicU64::new(0);

extern "C" fn on_usr1(_: i32) {
    HITS.fetch_add(1, Ordering::SeqCst);
}
extern "C" fn on_usr2(sig: i32, info: *const u8, _uc: *const u8) {
    // siginfo_t: si_signo at 0, si_code at 8.
    let code = unsafe { *(info.add(8) as *const i32) };
    INFO.store((sig as u64) << 32 | code as u32 as u64, Ordering::SeqCst);
}
extern "C" fn on_segv(_: i32, info: *const u8, _uc: *const u8) {
    // si_addr: a 64-bit pointer at 16.
    FAULT.store(unsafe { *(info.add(16) as *const u64) }, Ordering::SeqCst);
    unsafe { mprotect(PAGE.load(Ordering::SeqCst) as usize, 4096, 3) };
}
extern "C" fn on_ill(_: i32, _info: *const u8, uc: *mut u8) {
    ILL.fetch_add(1, Ordering::SeqCst);
    // ucontext_t: uc_mcontext (struct sigcontext) at 176: fault_address, regs[31], sp, then pc.
    unsafe { *(uc.add(176 + 8 + 31 * 8 + 8) as *mut u64) += 4 };
}
fn handler(f: usize) -> SigAction {
    SigAction { handler: f, mask: [0; 16], flags: SA_SIGINFO, restorer: 0 }
}

/// seL4's own calls: `svc #1`, dispatched on x7 (kernel/sel4/aarch64 linux-svc.patch; `svc #0` is Linux's). NBRecv and Send.
const SYS_NB_RECV: isize = -8;
const SYS_SEND: isize = -3;
unsafe fn sel4(call: isize, cptr: usize, info: usize) -> usize {
    let badge: usize;
    core::arch::asm!("svc #1", inout("x0") cptr => badge, inout("x1") info => _, inout("x2") 0usize => _,
        inout("x3") 0usize => _, inout("x4") 0usize => _, inout("x5") 0usize => _, inout("x6") 0usize => _,
        inout("x7") call => _, options(nostack));
    badge
}

/// statfs() or fstatfs(): the blocks in all and those the app may use.
fn room(path: &std::ffi::CStr, fd: Option<i32>) -> (u64, u64) {
    extern "C" {
        fn statfs(path: *const core::ffi::c_char, buf: *mut u64) -> i32;
        fn fstatfs(fd: i32, buf: *mut u64) -> i32;
    }
    // struct statfs, 120 bytes: f_type, f_bsize, f_blocks, f_bfree, f_bavail.
    let mut s = [0u64; 16];
    let r = match fd {
        Some(fd) => unsafe { fstatfs(fd, s.as_mut_ptr()) },
        None => unsafe { statfs(path.as_ptr(), s.as_mut_ptr()) },
    };
    assert_eq!((r, s[1]), (0, 4096));
    (s[2], s[4])
}

/// Exercise the real Linux dispatch, including the bridge's 56 KiB windows.
fn file_progress() -> std::io::Result<()> {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;
    extern "C" {
        fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    }
    let path = "/data/abi64.progress";
    let next = "/data/abi64.next";
    let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
    f.seek(SeekFrom::Start(1234))?;
    assert_eq!(unsafe { write(f.as_raw_fd(), b"x".as_ptr(), 0) }, 0);
    assert_eq!(f.metadata()?.len(), 0);
    assert_eq!(f.stream_position()?, 1234);

    // A write that crosses 16 MiB, the bound of a file kept in memory, is
    // taken whole: /data's files are Storage's. The offset is sparse, so
    // no large disk is needed.
    f.rewind()?;
    f.write_all(&vec![3; 80 * 1024])?;
    f.sync_all()?;
    let limit = 16 << 20;
    let window = 56 * 1024;
    let start = limit - window as u64;
    let payload = vec![7; window + 1];
    f.seek(SeekFrom::Start(start))?;
    assert_eq!(f.write(&payload)?, window + 1);
    assert_eq!(f.stream_position()?, limit + 1);
    assert_eq!(f.metadata()?.len(), limit + 1);
    f.rewind()?;
    assert_eq!(f.write_at(&payload, start)?, window + 1);
    assert_eq!(f.stream_position()?, 0);
    let mut last = [0];
    assert_eq!(f.read_at(&mut last, limit)?, 1);
    // statfs says what the app may still store, by a path and by a file.
    let (total, before) = room(c"/data", None);
    assert!(before > 0 && before < total, "{before} of {total} blocks");
    assert_eq!(room(c"", Some(f.as_raw_fd())), (total, before));
    assert_eq!(last, [7]);
    f.set_len(80 * 1024)?;
    f.write_at(b"old", 0)?;
    let mut reader = File::open(path)?;
    fs::write(next, b"new")?;
    let mut source = File::open(next)?;
    fs::rename(next, path)?;
    let mut first = [0; 2];
    reader.read_exact(&mut first)?;
    assert_eq!(&first, b"ol");
    f.write_at(b"D", 2)?;
    reader.read_exact(&mut last)?;
    assert_eq!(&last, b"D");
    assert_eq!(reader.metadata()?.len(), 80 * 1024);
    assert_eq!(fs::read(path)?, b"new");
    fs::remove_file(path)?;
    fs::write(path, b"again")?;
    let mut unlinked = [0; 3];
    source.read_exact(&mut unlinked)?;
    assert_eq!(&unlinked, b"new");
    assert_eq!(fs::read(path)?, b"again");
    fs::remove_file(path)?;
    Ok(())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        println!("from the child");
        std::process::exit(7);
    }
    // Another process with 192 KiB for /data (within its quota, a quarter
    // of the test volume): whether its fsync worked and how long it took, in µs.
    if std::env::args().nth(1).as_deref() == Some("syncer") {
        use std::io::Write;
        let mut f = std::fs::File::create("/data/abi64.sync").expect("create");
        f.write_all(&vec![0x5a; 192 * 1024]).expect("write");
        let start = Instant::now();
        let synced = f.sync_all();
        println!("{} {} {:?}", synced.is_ok(), start.elapsed().as_micros(), synced.err());
        std::process::exit(0);
    }
    // The fault endpoint (runtime/open/sender.rs): this process's only
    // capabilities, one per thread at CNode slot thread + 1. Receiving on
    // one must fault (it may only send), and a message of its own naming a
    // thread that waits in a call must close the app.
    if std::env::args().nth(1).as_deref() == Some("fault-recv") {
        let badge = unsafe { sel4(SYS_NB_RECV, 1, 0) };
        println!("received {:#x}", badge);
        std::process::exit(0);
    }
    if std::env::args().nth(1).as_deref() == Some("fault-forge") {
        let _sleeper = std::thread::spawn(|| std::thread::sleep(Duration::from_secs(20)));
        std::thread::sleep(Duration::from_millis(300));
        // The second thread's endpoint, an unknown-syscall label (2) and no words.
        unsafe { sel4(SYS_SEND, 2, 2 << 12) };
        std::thread::sleep(Duration::from_millis(300));
        println!("survived");
        std::process::exit(0);
    }
    unsafe {
        signal(10, on_usr1 as *const () as usize);
        raise(10);
        raise(10);
        println!("abi64: usr1 handler ran {}", HITS.load(Ordering::SeqCst));
        sigaction(12, &handler(on_usr2 as *const () as usize), std::ptr::null_mut());
        raise(12);
        let info = INFO.load(Ordering::SeqCst);
        println!("abi64: siginfo signo {} code {}", info >> 32, info as u32 as i32);
        // A read-only page; its handler makes it writable and the write runs again.
        let page = mmap(0, 4096, 1, 0x22, -1, 0);
        PAGE.store(page as u64, Ordering::SeqCst);
        sigaction(11, &handler(on_segv as *const () as usize), std::ptr::null_mut());
        let x: f64 = std::hint::black_box(1.5);
        std::ptr::write_volatile((page + 8) as *mut u64, 0x5eed);
        let y: f64 = std::hint::black_box(x * 2.0);
        let wrote = std::ptr::read_volatile((page + 8) as *const u64);
        println!("abi64: fault at page+{:#x}, then wrote {:#x}, fp {}", FAULT.load(Ordering::SeqCst).wrapping_sub(page as u64), wrote, y);
    }
    unsafe {
        // The supervisor's timer: each access traps unless the kernel lets this thread program it.
        sigaction(4, &handler(on_ill as *const () as usize), std::ptr::null_mut());
        let mut ctl: u64 = 0x5a;
        core::arch::asm!("mrs {0}, cntp_ctl_el0", inout(reg) ctl);
        core::arch::asm!("msr cntp_tval_el0, {0}", in(reg) 1u64);
        core::arch::asm!("msr cntp_ctl_el0, {0}", in(reg) 0u64);
        println!("abi64: physical timer refused {} of 3, read {:#x}", ILL.load(Ordering::SeqCst), ctl);
    }
    let start = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let slept = start.elapsed().as_millis();
    println!("abi64: a 100 ms sleep took 100 to 1000 ms {}", (100..1000).contains(&slept));
    let status = Command::new("/apps/abi64").arg("child").stdout(Stdio::null()).status();
    println!("abi64: child exit {:?}", status.ok().and_then(|s| s.code()));
    let out = Command::new("/apps/abi64").arg("child").output();
    println!("abi64: child said {:?}", out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default());
    println!("abi64: missing program refused {}", Command::new("/apps/no-such-program").status().is_err());
    // A file in its own /data, made durable: test_system.py then looks for
    // these bytes on the raw disk, where the encrypted volume must not show them.
    let marker = b"VIOLET-PLAINTEXT-MARKER-abi64-0123456789";
    let kept = std::fs::File::create("/data/abi64").and_then(|mut f| {
        use std::io::Write;
        f.write_all(marker)?;
        f.sync_all()
    });
    let back = std::fs::read("/data/abi64").ok();
    println!("abi64: /data marker kept {} read back {}", kept.is_ok(), back.as_deref() == Some(&marker[..]));
    file_progress().expect("file progress and open readers");
    println!("abi64: short writes and open readers passed");
    spinner();
    fork_while_writing();
    sync_beside();
    let refused = |mode: &str, alive: &str| {
        let out = Command::new("/apps/abi64").arg(mode).output();
        out.is_ok_and(|o| !o.status.success() && !String::from_utf8_lossy(&o.stdout).contains(alive))
    };
    println!("abi64: fault endpoint receive refused {}", refused("fault-recv", "received"));
    println!("abi64: a forged message for a waiting thread closed the app {}", refused("fault-forge", "survived"));
    // The network bridge (component 28, services/net): a name answered by
    // the phone's resolver there, and a TCP echo through the socket pages
    // it alone maps (the emulator's host relay serves them: test_system.py
    // maps the name to an echo server on the Mac).
    let echo = std::net::TcpStream::connect("bridge-echo.test:7").and_then(|mut s| {
        use std::io::{Read, Write};
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        s.write_all(b"through the bridge")?;
        let mut back = Vec::new();
        s.read_to_end(&mut back)?;
        // The server has finished sending; answer on the same connection.
        s.write_all(b"echo received")?;
        s.shutdown(std::net::Shutdown::Write)?;
        if !matches!(s.write(b"x"), Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe) {
            return Err(std::io::Error::other("write after local shutdown did not return EPIPE"));
        }
        Ok(back)
    });
    println!("abi64: a TCP echo through the network bridge {}", echo.as_ref().is_ok_and(|b| b == b"through the bridge"));
    if let Err(e) = &echo {
        println!("abi64: the echo failed: {e}");
    }
    println!("abi64 done");
}

/// A thread that never makes a system call takes a signal sent to it: the
/// Open Runtime stops it on its core and runs the handler (syscall.rs
/// `preempt`), as Linux does, rather than waiting for its next call.
fn spinner() {
    let before = HITS.load(Ordering::SeqCst);
    let t = std::thread::spawn(move || {
        while HITS.load(Ordering::SeqCst) == before {
            std::hint::spin_loop();
        }
    });
    std::thread::sleep(Duration::from_millis(20));
    unsafe { pthread_kill(t.as_pthread_t(), 10) };
    let start = Instant::now();
    while !t.is_finished() && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let took = start.elapsed().as_millis();
    println!("abi64: a thread spinning in user code took its signal {} ({} ms)", t.is_finished(), took);
}

/// fork while another thread writes two words a megabyte apart, the first
/// then the second: in every child the second is the first or one behind.
/// A copy taken while the writer ran would show them from different moments.
fn fork_while_writing() {
    const SPAN: usize = 4 << 20;
    let region = unsafe { mmap(0, SPAN, 3, 0x22, -1, 0) };
    // Every page resident, so the copy takes a while between the two words.
    for at in (0..SPAN).step_by(4096) {
        unsafe { std::ptr::write_volatile((region + at) as *mut u8, 1) };
    }
    let (a, b) = (region as u64, (region + (SPAN - 4096)) as u64);
    static STOP: AtomicBool = AtomicBool::new(false);
    let writer = std::thread::spawn(move || {
        let (a, b) = (a as *mut u64, b as *mut u64);
        let mut n = 0u64;
        while !STOP.load(Ordering::Relaxed) {
            n += 1;
            unsafe {
                std::ptr::write_volatile(a, n);
                std::ptr::write_volatile(b, n);
            }
        }
    });
    std::thread::sleep(Duration::from_millis(20));
    let mut same = 0;
    for _ in 0..5 {
        let pid = unsafe { fork() };
        if pid == 0 {
            let (x, y) = unsafe { (std::ptr::read_volatile(a as *const u64), std::ptr::read_volatile(b as *const u64)) };
            unsafe { _exit(if x == y || x == y + 1 { 0 } else { 1 }) };
        }
        let mut status = -1;
        if pid > 0 && unsafe { waitpid(pid, &mut status, 0) } == pid && status == 0 {
            same += 1;
        }
    }
    STOP.store(true, Ordering::Relaxed);
    let _ = writer.join();
    println!("abi64: fork while another thread writes: {} of 5 children saw one instant", same);
}

/// Another app's fsync is with Storage: this app's calls are answered
/// meanwhile, not after it (data.rs `fsync`, Wait::Sync).
fn sync_beside() {
    let _ = std::fs::write("/tmp/abi64-probe", b"x");
    let child = Command::new("/apps/abi64").arg("syncer").stdout(Stdio::piped()).spawn();
    let start = Instant::now();
    let mut slowest = Duration::ZERO;
    // Calls one after the other from before its fsync until it has ended.
    let out = match child {
        Ok(mut c) => {
            loop {
                // Both calls of a round are timed: either may be the one held.
                let t = Instant::now();
                let ended = c.try_wait().ok().flatten().is_some();
                let _ = std::fs::metadata("/tmp/abi64-probe");
                slowest = slowest.max(t.elapsed());
                if ended || start.elapsed() > Duration::from_secs(20) {
                    break;
                }
            }
            c.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
        }
        Err(_) => String::new(),
    };
    let mut words = out.split_whitespace();
    let synced = words.next() == Some("true");
    let took_us: u128 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    let slowest_us = slowest.as_micros();
    // Its fsync took long enough to tell, and no call of this app waited half of it.
    let ok = synced && took_us >= 20_000 && slowest_us * 2 < took_us;
    println!("abi64: another app's fsync took {} ms, this app's slowest call {} ms meanwhile: answered beside it {}", took_us / 1000, slowest_us / 1000, ok);
    if !synced {
        println!("abi64: the other app's fsync said {:?}", out);
    }
}
