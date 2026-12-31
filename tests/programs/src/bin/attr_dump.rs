// SPDX-License-Identifier: GPL-2.0

//! Prints what the extended attributes of each type of file do, to compare two
//! versions of CASFS.
//!
//! usage: `attr_dump DIRECTORY`, in a CASFS mount

use casfs_tests::{c_string, lgetxattr, lsetxattr, message, result};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener;

const PATHS: [&str; 8] = [
    "reg", "exec", "dir", "empty", "link", "fifo", "socket", "ari",
];
const ATTRS: [&str; 16] = [
    "hash",
    "bin_hash",
    "hash_size",
    "hash_stat",
    "dir_list_hash",
    "deeptree",
    "loaded",
    "debug",
    "dirty",
    "type",
    "exclude",
    "fs_status",
    "ari_size",
    "backend_stat",
    "nonsense",
    "ctrl",
];
const SIZES: [usize; 10] = [0, 1, 2, 19, 20, 21, 40, 41, 42, 300];
const VALUES: [&str; 19] = [
    "",
    "0",
    "1",
    "2",
    "10",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
    "zz9de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:0",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:x",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:-1",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:0x10",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:010",
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391:99999999999999999999999",
    ":5",
    "a:b:7",
    "ari:",
    "ari:+3",
];

fn get(path: &str, attr: &str, size: usize) {
    let mut buf = [0x55; 300];
    print!("get {path} {attr} {size}: ");
    match lgetxattr(path, &format!("casfs.{attr}"), &mut buf[..size]) {
        Err(error) => println!("{}", message(&error)),
        Ok(len) => {
            print!("{len} ");
            // With a size of 0, it is only the length.
            for &byte in buf[..size].iter().take(len) {
                if byte.is_ascii_graphic() {
                    print!("{}", byte as char);
                } else {
                    print!("\\{byte:02x}");
                }
            }
            println!();
        }
    }
}

fn set(path: &str, attr: &str, value: &str) -> bool {
    let done = lsetxattr(path, &format!("casfs.{attr}"), value);
    let text = done.as_ref().map_or_else(message, |()| "ok".into());
    println!("set {path} {attr} '{value}': {text}");
    done.is_ok()
}

fn put(path: &str, text: &str, mode: u32) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    // Also if it is empty, which `write_all()` would skip.
    let len = file.write(text.as_bytes())?;
    assert_eq!(len, text.len(), "{path}");
    file.set_permissions(Permissions::from_mode(mode))
}

fn main() -> io::Result<()> {
    let directory = std::env::args().nth(1).expect("usage: attr_dump DIRECTORY");
    std::env::set_current_dir(directory)?;
    // SAFETY: It has no requirements.
    unsafe { libc::umask(0) };

    put("reg", "some text\n", 0o644)?;
    put("exec", "#!/bin/sh\n", 0o755)?;
    put("ari", "", 0o644)?;
    fs::create_dir("dir")?;
    fs::set_permissions("dir", Permissions::from_mode(0o755))?;
    fs::create_dir("empty")?;
    fs::set_permissions("empty", Permissions::from_mode(0o755))?;
    symlink("reg", "link")?;
    let fifo = c_string("fifo");
    // SAFETY: The path ends with NUL.
    result(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) })?;
    let _socket = UnixListener::bind("socket")?;
    put("dir/a", "a", 0o644)?;
    put("dir/b", "b", 0o644)?;
    // Its content can only be replaced once it has a hash.
    get("ari", "hash", 300);
    lsetxattr("ari", "casfs.ari_size", "some:idé:12")?;

    for path in PATHS {
        for attr in ATTRS {
            for size in SIZES {
                get(path, attr, size);
            }
        }
    }

    for path in PATHS {
        for attr in ATTRS {
            for value in VALUES {
                // This would need the tree to exist.
                if attr == "deeptree" && value.len() == 40 {
                    continue;
                }
                // See below.
                if attr == "ctrl" && value.is_empty() {
                    continue;
                }
                if set(path, attr, value) {
                    get(path, attr, 300);
                    get(path, "backend_stat", 300);
                }
            }
        }
    }

    // This crashed the kernel.
    set("dir", "ctrl", "");
    Ok(())
}
