// SPDX-License-Identifier: GPL-2.0

//! Uses one file from many threads in different ways, and checks that a reader
//! never sees half of a write.
//!
//! usage: `file_stress FILE SECONDS`

use casfs_tests::{getxattr, run_threads};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

const SIZE: usize = 65536;

/// How often something was done, and how often it went wrong.
#[derive(Default)]
struct Count {
    done: AtomicU64,
    bad: AtomicU64,
}

impl Count {
    /// Does `step` until it is time to stop. It returns whether it went well.
    fn repeat(&self, stop: &AtomicBool, mut step: impl FnMut() -> bool) {
        while !stop.load(Relaxed) {
            if !step() {
                self.bad.fetch_add(1, Relaxed);
            }
            self.done.fetch_add(1, Relaxed);
        }
    }
}

/// Maps the file and reads from the mapping.
fn map(file: &File) -> bool {
    // SAFETY: This makes a new mapping, so it changes no other memory.
    let start = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            SIZE,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if start == libc::MAP_FAILED {
        return false;
    }
    // SAFETY: The file always has `SIZE` bytes, and nothing else uses the
    // mapping. It is volatile because the file changes.
    unsafe {
        start.cast::<u8>().add(100).read_volatile();
        libc::munmap(start, SIZE) == 0
    }
}

fn advise(mut file: &File) -> bool {
    let fd = file.as_raw_fd();
    // SAFETY: These only take numbers.
    let ok = unsafe {
        let ok = libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_WILLNEED) == 0;
        // Whether this works depends on the file system of the cache.
        libc::posix_fallocate(fd, 0, SIZE as libc::off_t);
        ok
    };
    let _ = file.seek(SeekFrom::End(0));
    ok
}

fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    let [_, path, seconds] = &args[..] else {
        panic!("usage: file_stress FILE SECONDS");
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.write_all_at(&[b'a'; SIZE], 0)?;

    let counts: [Count; 7] = Default::default();
    let [read, write, sync, hash, mmap, open, advice] = &counts;

    let reader = |stop: &AtomicBool| {
        let mut buf = vec![0; SIZE];
        read.repeat(stop, || match file.read_at(&mut buf, 0) {
            Ok(len) => buf[..len].iter().all(|&byte| byte == buf[0]),
            Err(_) => false,
        });
    };
    let writer = |stop: &AtomicBool| {
        let mut letters = (b'a'..=b'z').cycle();
        let mut buf = vec![0; SIZE];
        write.repeat(stop, || {
            buf.fill(letters.next().unwrap_or(b'a'));
            matches!(file.write_at(&buf, 0), Ok(SIZE))
        });
    };
    let syncer = |stop: &AtomicBool| sync.repeat(stop, || file.sync_all().is_ok());
    let hasher = |stop: &AtomicBool| {
        hash.repeat(stop, || {
            // This fails while the file is being written to.
            let _ = getxattr(path, "casfs.hash", &mut [0; 64]);
            std::thread::sleep(Duration::from_micros(200));
            true
        });
    };
    let mapper = |stop: &AtomicBool| mmap.repeat(stop, || map(&file));
    let opener = |stop: &AtomicBool| {
        open.repeat(stop, || {
            let len = File::open(path).and_then(|mut file| file.read(&mut [0; 10]));
            matches!(len, Ok(10))
        });
    };
    let adviser = |stop: &AtomicBool| advice.repeat(stop, || advise(&file));

    run_threads(
        seconds.parse().expect("a number of seconds"),
        &[
            &reader, &reader, &reader, &writer, &syncer, &hasher, &mapper, &opener, &adviser,
        ],
    );

    let names = ["read", "write", "fsync", "hash", "mmap", "open", "advise"];
    let done: Vec<String> = names
        .iter()
        .zip(&counts)
        .map(|(name, count)| format!("{name} {}", count.done.load(Relaxed)))
        .collect();
    let bad: u64 = counts.iter().map(|count| count.bad.load(Relaxed)).sum();
    println!("{}", done.join(" "));
    println!(
        "stress   : {} ({bad})",
        if bad == 0 { "OK" } else { "FAILED" }
    );
    Ok(ExitCode::from(u8::from(bad != 0)))
}
