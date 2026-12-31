// SPDX-License-Identifier: GPL-2.0

//! Shows what recording the use of files ("tap") reports, for comparing
//! versions.
//!
//! usage: `tap_test MOUNTPOINT`
//!
//! The mount needs a control directory with the name `.ctrl`.

use casfs_tests::{error_name, getxattr, lsetxattr, result};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const FINISHED: libc::Ioctl = libc::_IO(b'C' as u32, 1);
const FINISHED_OLD: libc::Ioctl = libc::_IO(b'T' as u32, 1);
const UNKNOWN: libc::Ioctl = libc::_IO(b'C' as u32, 77);
const LIMIT: &str = "/sys/kernel/debug/casfs/max_tap_entries_override";

const NAMES: [&str; 11] = [
    "mkdir", "symlink", "link", "unlink", "rename", "readdir", "readlink", "stat", "read", "write",
    "attr",
];

static FAILED: AtomicBool = AtomicBool::new(false);

fn check(what: &str, ok: bool) {
    println!("{what:<52}: {}", if ok { "OK" } else { "FAILED" });
    FAILED.fetch_or(!ok, Relaxed);
}

/// Takes `len` bytes from the front of `data`.
fn take<'a>(data: &mut &'a [u8], len: usize) -> &'a [u8] {
    let (front, rest) = data.split_at(len);
    *data = rest;
    front
}

/// Takes a string that ends with NUL from the front of `data`.
fn take_string(data: &mut &[u8]) -> String {
    let len = data.iter().position(|&byte| byte == 0);
    let text = take(data, len.expect("a string ends with NUL"));
    take(data, 1);
    String::from_utf8_lossy(text).into_owned()
}

/// Prints records, and returns how many there are. It panics if they do not end
/// where the data does.
fn show(mut data: &[u8], quiet: bool) -> usize {
    let mut count = 0;
    while !data.is_empty() {
        let head = take(&mut data, 3);
        let id = if head[2] != 0 {
            format!("ari:{}", take_string(&mut data))
        } else {
            let hash = take(&mut data, 20);
            hash.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        let size = i64::from_ne_bytes(take(&mut data, 8).try_into().unwrap());
        let mode = u32::from_ne_bytes(take(&mut data, 4).try_into().unwrap());
        let path = take_string(&mut data);
        let aux = take_string(&mut data);
        count += 1;
        if !quiet {
            println!(
                "  {:<8} dirty={} {id} size={size} mode={mode:o} {path:.60}({}) {aux:.60}",
                NAMES.get(usize::from(head[0])).unwrap_or(&"???"),
                head[1],
                path.len(),
            );
        }
    }
    count
}

/// What a system call about a session says.
fn ioctl(file: &File, command: libc::Ioctl) -> io::Result<usize> {
    // SAFETY: None of the commands that are used here has an argument.
    result(unsafe { libc::ioctl(file.as_raw_fd(), command) })
}

fn poll(file: &File, events: i16, timeout: i32) -> (i32, i16) {
    let mut poll = libc::pollfd {
        fd: file.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: It is one valid entry.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
    (ready, poll.revents)
}

/// A session that records what this process group does.
struct Session {
    file: File,
    /// Whether nothing was read yet. The first byte is the version.
    first: bool,
}

impl Session {
    fn start() -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_TMPFILE)
            .mode(0o600)
            .open(".ctrl/tap")
            .expect("starting a session");
        Self { file, first: true }
    }

    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.file).read(buf)
    }

    fn set_flags(&self, flags: i32) {
        // SAFETY: It only takes numbers.
        result(unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_SETFL, flags) })
            .expect("changing the flags");
    }

    /// Reads all there is without waiting, up to `size` bytes at once.
    fn drain(&mut self, size: usize, quiet: bool) -> usize {
        let mut buf = vec![0; size];
        let mut count = 0;
        self.set_flags(libc::O_NONBLOCK);
        let end = loop {
            match self.read(&mut buf) {
                Ok(len) if len > 0 => {
                    let mut data = &buf[..len];
                    if self.first && take(&mut data, 1) != [3] {
                        check("the first byte is the version", false);
                    }
                    self.first = false;
                    count += show(data, quiet);
                }
                end => break end,
            }
        };
        if !quiet {
            println!("  end: {}, {count} records", error_name(&end));
        }
        self.set_flags(0);
        count
    }

    fn poll_now(&self) -> i16 {
        poll(&self.file, libc::POLLIN | libc::POLLOUT, 0).1
    }
}

/// Runs `child` in a new process, and exits with what it returns.
fn fork(child: impl FnOnce() -> i32) {
    // SAFETY: This process has no other threads whenever this is used, so the
    // child can do everything that the parent can.
    match unsafe { libc::fork() } {
        0 => {
            let status = child();
            // SAFETY: It has no requirements.
            unsafe { libc::_exit(status) }
        }
        pid => assert!(pid > 0, "fork"),
    }
}

/// Waits for a child, and returns its status, if there is any.
fn wait() -> Option<i32> {
    let mut status = 0;
    // SAFETY: `status` is valid.
    (unsafe { libc::wait(&mut status) } > 0).then_some(status)
}

fn new_group() {
    // SAFETY: It only takes numbers.
    unsafe { libc::setpgid(0, 0) };
}

fn mkdir(path: &str) {
    // It is recorded also if it fails.
    let _ = fs::create_dir(path);
}

fn stat(path: &str) {
    let _ = fs::metadata(path);
}

/// Writes with one call, also if there is nothing to write. That still changes
/// the file, unlike what `fs::write()` does.
fn write_file(path: &str, text: &str) {
    let done = File::create(path).and_then(|mut file| file.write(text.as_bytes()));
    assert_eq!(done.ok(), Some(text.len()), "{path}");
}

fn make_files() -> io::Result<()> {
    fs::create_dir("d")?;
    write_file("d/f", "hello\n");
    symlink("f", "d/l")?;
    fs::read_link("d/l")?;
    fs::hard_link("d/f", "d/hard")?;
    stat("d/f");
    stat("d");
    fs::symlink_metadata("d/l")?;
    stat("d/l");
    getxattr("d", "casfs.hash", &mut [0; 100])?;
    stat("d/f");
    File::open("d/f")?;
    OpenOptions::new().read(true).write(true).open("d/f")?;
    fs::set_permissions("d/f", Permissions::from_mode(0o755))?;
    // SAFETY: The path ends with NUL, and no times means now.
    unsafe {
        result(libc::truncate(c"d/f".as_ptr(), 3))?;
        result(libc::utimensat(
            libc::AT_FDCWD,
            c"d/f".as_ptr(),
            std::ptr::null(),
            0,
        ))?;
    }
    fs::read_dir("d")?.for_each(drop);
    write_file("d/g", "g");
    fs::rename("d/g", "d/f")?;
    DirBuilder::new().mode(0o700).create("e")?;
    fs::rename("e", "d/e")?;
    fs::remove_dir("d/e")?;
    fs::remove_file("d/hard")?;
    stat("missing");
    mkdir("d");
    let _ = fs::remove_dir("d");
    Ok(())
}

fn test_records() -> io::Result<()> {
    let mut buf = [0; 4096];
    let mut session = Session::start();

    let meta = session.file.metadata()?;
    println!(
        "session: mode={:o} size={} nlink={}",
        meta.mode(),
        meta.size(),
        meta.nlink()
    );
    println!("poll of an empty session: {:x}", session.poll_now());
    session.drain(buf.len(), false);
    make_files()?;
    println!("poll of a session with records: {:x}", session.poll_now());
    for (len, what) in [(0, "0 bytes"), (1, "1 byte"), (20, "20 bytes")] {
        let done = session.read(&mut buf[..len]);
        println!("read of {what}: {}", error_name(&done));
    }
    session.drain(150, false);

    // A path that is longer than most.
    let mut path = String::new();
    for i in 0..9 {
        if i > 0 {
            path.push('/');
        }
        path.push_str(&format!("{i:0200}"));
        fs::create_dir(&path)?;
    }
    stat(&path);
    write_file("x", "");
    fs::rename("x", path + "/x")?;
    session.drain(1 << 17, false);

    // The data is lost, but the session goes on.
    mkdir("lost");
    // SAFETY: The kernel does not write to an address that is not mapped.
    let done = result(unsafe { libc::read(session.file.as_raw_fd(), 8 as *mut _, 4096) as i64 });
    println!("read into bad memory: {}", error_name(&done));
    mkdir("after");
    session.drain(4096, false);

    let mut file = &session.file;
    println!("write: {}", error_name(&file.write(b"x")));
    println!("lseek: {}", error_name(&file.seek(SeekFrom::Start(0))));
    // SAFETY: This makes a new mapping, so it changes no other memory.
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    println!("mmap: {}", error_name(&result(mapping as i64)));
    println!("unknown ioctl: {}", error_name(&ioctl(file, UNKNOWN)));
    println!("finished: {}", error_name(&ioctl(file, FINISHED)));
    println!("poll of a finished session: {:x}", session.poll_now());
    println!("read of a finished session: {}", session.read(&mut buf)?);
    mkdir("late");
    session.drain(4096, false);
    let again = ioctl(&session.file, FINISHED_OLD);
    println!("finished again: {}", error_name(&again));

    // A session that ends before the version was read.
    let session = Session::start();
    ioctl(&session.file, FINISHED_OLD)?;
    println!("read of an unused session: {}", session.read(&mut buf)?);
    Ok(())
}

fn test_groups() {
    let mut outer = Session::start();

    fork(|| {
        mkdir("same-group");
        0
    });
    wait();
    fork(|| {
        new_group();
        mkdir("other-group");
        0
    });
    wait();
    let mut inner = Session::start();
    mkdir("inner");
    println!("inner session:");
    inner.drain(4096, false);
    drop(inner);
    mkdir("outer");
    println!("outer session:");
    outer.drain(4096, false);
}

extern "C" fn on_signal(_signal: i32) {}

fn test_waiting() -> io::Result<()> {
    let mut buf = [0; 4096];
    let session = Session::start();

    // Without `SA_RESTART`, so that it interrupts reading.
    // SAFETY: Zeros are valid for this struct, and the handler does nothing.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as extern "C" fn(i32) as usize;
        result(libc::sigaction(
            libc::SIGUSR1,
            &action,
            std::ptr::null_mut(),
        ))?;
    }
    // SAFETY: It has no requirements.
    let this_thread = unsafe { libc::pthread_self() };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let pause = || std::thread::sleep(Duration::from_millis(200));
            pause();
            mkdir("woken");
            pause();
            // SAFETY: That thread waits for this one before it ends.
            unsafe { libc::pthread_kill(this_thread, libc::SIGUSR1) };
            pause();
            let _ = ioctl(&session.file, FINISHED);
        });
        let (ready, events) = poll(&session.file, libc::POLLIN, 5000);
        println!("poll that waits: {ready} {events:x}");
        let len = session.read(&mut buf)?;
        show(&buf[1..len], false);
        let done = session.read(&mut buf);
        println!("read with a signal: {}", error_name(&done));
        println!("read that waits for the end: {}", session.read(&mut buf)?);
        Ok(())
    })
}

fn set_limit(limit: &str) {
    let done = OpenOptions::new()
        .write(true)
        .open(LIMIT)
        .and_then(|mut file| file.write(limit.as_bytes()));
    if done.is_err() {
        println!("limit {limit}: {}", error_name(&done));
    }
}

fn test_overflow() {
    let mut buf = [0; 4096];
    let session = Session::start();

    for limit in ["0", "-1", "x", "5\n"] {
        set_limit(limit);
    }
    stat("d2");
    mkdir("d2");
    write_file("d2/f", "");
    for _ in 0..3 {
        stat("d2/f");
    }
    let done = session.read(&mut buf[..1]);
    println!("records at the limit: {}", error_name(&done));
    for _ in 0..3 {
        stat("d2/f");
    }
    let done = session.read(&mut buf);
    println!("read after the limit: {}", error_name(&done));
    println!("poll after the limit: {:x}", session.poll_now());
    set_limit("100000");
    stat("d2/f");
    let done = session.read(&mut buf);
    println!("read after raising it: {}", error_name(&done));
    drop(session);
    let mut session = Session::start();
    stat("d2/f");
    session.drain(4096, false);
}

const GROUPS: usize = 8;
const COUNT: usize = 20000;

/// What each group of [`test_parallel`] does. Returns its exit status.
fn parallel_group(group: usize) -> i32 {
    new_group();
    let mut session = Session::start();
    let mut count = 0;
    fork(|| {
        for _ in 0..COUNT / 2 {
            stat("p");
        }
        0
    });
    for i in 0..COUNT / 2 {
        stat("p");
        if i % 50 == 0 {
            count += session.drain(1 << 16, true);
        }
        if i % 100 == 0 {
            // A short session in between.
            drop(Session::start());
        }
    }
    wait();
    count += session.drain(1 << 16, true);
    // Those of the child can go to a short session.
    if (COUNT / 2..=COUNT).contains(&count) {
        return 0;
    }
    println!("group {group}: {count} records");
    1
}

/// Every group gets what it did, and nothing from the others.
fn test_parallel() {
    write_file("p", "p");
    for group in 0..GROUPS {
        fork(|| parallel_group(group));
    }
    let mut ok = true;
    while let Some(status) = wait() {
        ok &= status == 0;
    }
    check("sessions of several groups at the same time", ok);
}

fn test_directory() -> io::Result<()> {
    for path in [".ctrl", ".ctrl/tap"] {
        let meta = fs::metadata(path)?;
        println!("{path}: mode={:o} nlink={}", meta.mode(), meta.nlink());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    let create = options.clone().create(true).open(".ctrl/tap/x");
    let tmpfile = options.custom_flags(libc::O_TMPFILE).open(".ctrl");
    println!("mkdir: {}", error_name(&fs::create_dir(".ctrl/x")));
    println!("create: {}", error_name(&create));
    println!("tmpfile: {}", error_name(&tmpfile));
    println!("rename: {}", error_name(&fs::rename("d2/f", ".ctrl/f")));
    println!("link: {}", error_name(&fs::hard_link("d2/f", ".ctrl/f")));
    println!("move away: {}", error_name(&fs::rename(".ctrl/tap", "tap")));
    let mut buf = [0; 100];
    let hash = getxattr(".ctrl", "casfs.hash", &mut buf);
    println!("hash: {}", error_name(&hash));
    match getxattr(".ctrl", "casfs.type", &mut buf) {
        Ok(len) => println!("type: {:.4}", String::from_utf8_lossy(&buf[..len])),
        Err(_) => println!("type: -"),
    }
    let chmod = fs::set_permissions(".ctrl", Permissions::from_mode(0o700));
    println!("chmod: {}", error_name(&chmod));
    let add = |path, value| lsetxattr(path, "casfs.ctrl", value);
    println!("again: {}", error_name(&add(".", "ctrl:.ctrl")));
    println!("below: {}", error_name(&add(".ctrl", "ctrl:x")));
    println!("rmdir: {}", error_name(&fs::remove_dir(".ctrl")));
    println!("rmdir tap: {}", error_name(&fs::remove_dir(".ctrl/tap")));
    println!("rmdir: {}", error_name(&fs::remove_dir(".ctrl")));
    println!("again: {}", error_name(&add(".", "ctrl:.ctrl")));
    println!("tap: {}", error_name(&fs::metadata(".ctrl/tap")));
    Ok(())
}

fn main() -> io::Result<ExitCode> {
    let mount = std::env::args().nth(1).expect("usage: tap_test MOUNTPOINT");
    std::env::set_current_dir(mount)?;
    new_group();
    // SAFETY: It has no requirements.
    unsafe { libc::umask(0o022) };
    test_records()?;
    test_groups();
    test_waiting()?;
    test_overflow();
    test_directory()?;
    test_parallel();
    Ok(ExitCode::from(u8::from(FAILED.load(Relaxed))))
}
