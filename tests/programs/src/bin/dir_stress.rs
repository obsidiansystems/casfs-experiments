// SPDX-License-Identifier: GPL-2.0

//! Changes a tree of directories from several threads while others list and
//! hash it.
//!
//! usage: `dir_stress DIRECTORY SECONDS`, in a CASFS mount

use casfs_tests::{getxattr, run_threads};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

static CHANGES: AtomicU64 = AtomicU64::new(0);
static HASHES: AtomicU64 = AtomicU64::new(0);
static FAILURES: AtomicU64 = AtomicU64::new(0);
static THREADS: AtomicU64 = AtomicU64::new(1);

/// Random numbers (xorshift64*), different for every thread and run.
struct Random(u64);

impl Random {
    fn new() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |time| time.as_nanos() as u64);
        let thread = THREADS.fetch_add(1, Relaxed);
        Self((now ^ thread.wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % limit
    }

    /// A path with up to three levels, so that the threads often use the same.
    fn path(&mut self) -> String {
        let mut path = String::new();
        for level in 0..1 + self.below(3) {
            if level > 0 {
                path.push('/');
            }
            path.push((b'a' + self.below(5) as u8) as char);
        }
        path
    }
}

fn change(stop: &AtomicBool) {
    let mut random = Random::new();
    while !stop.load(Relaxed) {
        let (a, b) = (random.path(), random.path());
        // Most of these can fail, depending on what the others do.
        let _ = match random.below(9) {
            0 | 1 => fs::create_dir(&a),
            2 | 3 => File::create(&a).map(|mut file| {
                let mut text = [0; 64];
                text[..b.len()].copy_from_slice(b.as_bytes());
                if !matches!(file.write(&text), Ok(64)) {
                    FAILURES.fetch_add(1, Relaxed);
                }
            }),
            4 => fs::remove_file(&a),
            5 => fs::remove_dir(&a),
            // Not into a deeper level, so that there are only three.
            6 if b.len() <= a.len() => fs::rename(&a, &b),
            6 => Ok(()),
            7 => fs::hard_link(&a, &b),
            _ => symlink(&a, &b),
        };
        CHANGES.fetch_add(1, Relaxed);
    }
}

fn look(stop: &AtomicBool) {
    let mut random = Random::new();
    while !stop.load(Relaxed) {
        let path = random.path();
        if let Ok(entries) = fs::read_dir(&path) {
            entries.for_each(drop);
        }
        let path = if random.below(4) == 0 { "." } else { &path };
        match getxattr(path, "casfs.hash", &mut [0; 64]) {
            Ok(_) => {
                HASHES.fetch_add(1, Relaxed);
            }
            Err(error) => match error.raw_os_error() {
                // A file that is being written to can not be hashed.
                Some(
                    libc::ENOENT | libc::ENOTDIR | libc::EBUSY | libc::EOPNOTSUPP | libc::ELOOP,
                ) => {}
                _ => {
                    eprintln!("hash: {error}");
                    FAILURES.fetch_add(1, Relaxed);
                }
            },
        }
    }
}

fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    let [_, directory, seconds] = &args[..] else {
        panic!("usage: dir_stress DIRECTORY SECONDS");
    };
    std::env::set_current_dir(directory)?;
    run_threads(
        seconds.parse().expect("a number of seconds"),
        &[
            &change, &change, &change, &change, &change, &change, &change, &look, &look, &look,
        ],
    );
    let failures = FAILURES.load(Relaxed);
    println!(
        "{} changes, {} hashes, {failures} failures",
        CHANGES.load(Relaxed),
        HASHES.load(Relaxed),
    );
    Ok(ExitCode::from(u8::from(failures != 0)))
}
