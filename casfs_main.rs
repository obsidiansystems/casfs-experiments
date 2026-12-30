// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! CASFS, a file system whose content is addressed by its hash.

use kernel::{
    debugfs,
    prelude::*,
    ThisModule, //
};

mod cache;
mod ctrl;
mod deeptree;
mod dir;
mod dir_ioctl;
mod file;
mod git;
mod git_dir;
mod hash;
mod index;
mod inode;
mod mount;
mod node;
mod object;
mod params;
mod provider;
mod remote;
mod signal;
mod socket;
mod store;
mod stream;
mod sysfs;
mod tap;
mod tree;
mod vfs;
mod xattr;

module! {
    type: Casfs,
    name: "casfs",
    authors: ["Google LLC"],
    description: "Content Addressable Filesystem",
    license: "GPL",
}

/// What exists for as long as the module.
///
/// The type of the file system is removed first, because mounts use the others.
#[pin_data]
struct Casfs {
    #[pin]
    _registration: mount::Registration,
    _inodes: inode::Cache,
    _sysfs: sysfs::Root,
    #[pin]
    _max_records: debugfs::File<()>,
    _debugfs: debugfs::Dir,
}

impl kernel::InPlaceModule for Casfs {
    fn init(module: &'static ThisModule) -> impl PinInit<Self, Error> {
        params::check();
        mount::init();
        let debugfs = debugfs::Dir::new(c"casfs");
        try_pin_init!(Self {
            _max_records <- debugfs.write_callback_file(
                c"max_tap_entries_override",
                Ok::<_, Error>(()),
                &params::write_max_records,
            ),
            _debugfs: debugfs,
            _sysfs: sysfs::Root::new()?,
            _inodes: inode::Cache::new()?,
            _registration <- mount::Registration::new(module),
        })
    }
}
