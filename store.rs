// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Directories of files that are named by their hash.

use crate::{
    hash::Hash,
    vfs::{
        Dentry,
        FileType,
        OwnedFile,
        Path, //
    },
};
use core::fmt::Write;
use kernel::{
    bindings,
    prelude::*,
    str::{
        BStr,
        Formatter, //
    },
    sync::{
        atomic::{
            Atomic,
            Relaxed, //
        },
        Arc, //
    },
};

/// A directory for files that are not complete yet.
///
/// Each mount has its own, which is removed when it is dropped.
pub(crate) struct ScratchDir {
    /// The directory that has those of all mounts.
    parent: Path,
    dir: Path,
    /// Directories for the files that belong to an inode, chosen by its number.
    inodes: KVec<Path>,
    next_id: Atomic<u64>,
}

/// The number of [`ScratchDir::inodes`].
const INODE_DIRS: u64 = 256;

impl ScratchDir {
    pub(crate) fn new(root: &Path, name: &[u8]) -> Result<Self> {
        let log = |e: &Error| pr_err!("cannot access the scratch directory: {e:?}\n");

        let parent = root.child_dir(b"scratch").inspect_err(log)?;
        let dir = parent.child_dir(name).inspect_err(log)?;
        let mut this = Self {
            parent,
            dir,
            inodes: KVec::with_capacity(INODE_DIRS as usize, GFP_KERNEL)?,
            next_id: Atomic::new(1),
        };
        // If this fails, `drop()` removes what is there.
        for i in 0..INODE_DIRS {
            let dir = this
                .dir
                .child_dir(format(&mut [0; 32], fmt!("{i}")))
                .inspect_err(log)?;
            this.inodes.push(dir, GFP_KERNEL)?;
        }
        Ok(this)
    }

    /// Creates a file.
    fn create(&self) -> Result<OwnedFile> {
        let id = self.next_id.fetch_add(1, Relaxed);
        self.create_in(&self.dir, format(&mut [0; 32], fmt!("tmp_{id}")))
    }

    /// Creates the file that belongs to an inode, or removes everything that is in it.
    fn create_for_inode(&self, inode: u64) -> Result<OwnedFile> {
        let dir = &self.inodes[(inode % INODE_DIRS) as usize];
        self.create_in(dir, format(&mut [0; 32], fmt!("{inode}")))
    }

    fn create_in(&self, dir: &Path, name: &[u8]) -> Result<OwnedFile> {
        let path = dir.child_file(name)?;
        path.open_empty()
            .inspect_err(|_| self.remove(path.dentry()))
    }

    /// Removes a file that is in this directory.
    fn remove(&self, file: &Dentry) {
        if let Err(e) = self.dir.remove_file(file) {
            pr_err!("cannot remove a scratch file: {e:?}\n");
        }
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // There can be files left after a crash, so this can fail.
        for dir in &self.inodes {
            let _ = self.dir.remove_dir(dir);
        }
        let _ = self.parent.remove_dir(&self.dir);
    }
}

/// Formats `args` in `buf`, which must be large enough.
fn format<'a>(buf: &'a mut [u8], args: kernel::fmt::Arguments<'_>) -> &'a [u8] {
    let mut f = Formatter::new(buf);
    let _ = f.write_fmt(args);
    let len = f.bytes_written();
    &buf[..len]
}

/// `struct cas_store`, a directory of files named by their hash.
pub(crate) struct Store {
    /// The directories for each value of the first three digits.
    dirs: KVVec<Path>,
    /// Where files are written before they are complete.
    scratch: Arc<ScratchDir>,
}

/// The number of digits that are the name of the directory.
const DIR_DIGITS: usize = 3;

impl Store {
    pub(crate) fn new(root: &Path, name: &[u8], scratch: Arc<ScratchDir>) -> Result<Self> {
        let log = |e: &Error| pr_err!("cannot access '{}': {e:?}\n", BStr::from_bytes(name));

        let store = root.child_dir(name).inspect_err(log)?;
        let count = 1 << (4 * DIR_DIGITS);
        let mut dirs = KVVec::with_capacity(count, GFP_KERNEL)?;
        for i in 0..count {
            let dir = store
                .child_dir(format(&mut [0; 32], fmt!("{i:03x}")))
                .inspect_err(log)?;
            dirs.push(dir, GFP_KERNEL)?;
        }
        Ok(Self { dirs, scratch })
    }

    /// Calls `f` with the directory and the name of a file.
    fn locate<T>(&self, hash: &Hash, suffix: &str, f: impl FnOnce(&Path, &[u8]) -> T) -> T {
        let bytes = hash.as_bytes();
        let dir = usize::from(bytes[0]) << 4 | usize::from(bytes[1]) >> 4;

        let mut name = [0; 64];
        let name = format(&mut name, fmt!("{hash}{suffix}"));
        f(&self.dirs[dir], &name[DIR_DIGITS..])
    }

    /// Returns the path of an object.
    pub(crate) fn path(&self, hash: &Hash) -> Result<Path> {
        self.locate(hash, "", |dir, name| dir.child(name, FileType::Regular))
    }

    /// Returns the path of the sizes of the entries of a tree.
    pub(crate) fn sizes_path(&self, tree: &Hash) -> Result<Path> {
        self.locate(tree, ".tree", |dir, name| {
            dir.child(name, FileType::Regular)
        })
    }

    /// Creates a file that can become an object.
    pub(crate) fn create(&self) -> Result<OwnedFile> {
        self.scratch.create()
    }

    /// Creates the file with the changed content of an inode.
    fn create_for_inode(&self, inode: u64) -> Result<OwnedFile> {
        self.scratch.create_for_inode(inode)
    }

    /// Removes a file that did not become an object.
    fn remove(&self, file: &Dentry) {
        self.scratch.remove(file);
    }

    /// Makes `file` an object. If this fails, the file is still there.
    fn put(&self, hash: &Hash, suffix: &str, file: &Dentry) -> Result {
        match self.locate(hash, suffix, |dir, name| dir.move_here(file, name)) {
            // The hash is the same, so the content is, too.
            Err(e) if e == EEXIST => {
                self.remove(file);
                Ok(())
            }
            result => result,
        }
    }

    pub(crate) fn put_bytes(&self, hash: &Hash, data: &[u8]) -> Result {
        let file = self.create()?;
        let scratch = Scratch::new(self, file.dentry());
        file.write_all(data, &mut 0)?;
        file.close()?;
        scratch.commit(hash)
    }
}

/// A file that is removed, unless it becomes an object.
pub(crate) struct Scratch<'a> {
    store: &'a Store,
    /// `None` if the file became an object.
    file: Option<Dentry>,
}

impl<'a> Scratch<'a> {
    /// `file` has to come from [`Store::create`] of the same store.
    pub(crate) fn new(store: &'a Store, file: Dentry) -> Self {
        Self {
            store,
            file: Some(file),
        }
    }

    fn commit_as(mut self, hash: &Hash, suffix: &str) -> Result {
        if let Some(file) = &self.file {
            self.store.put(hash, suffix, file)?;
        }
        self.file = None;
        Ok(())
    }

    /// Makes the file an object with this hash.
    pub(crate) fn commit(self, hash: &Hash) -> Result {
        self.commit_as(hash, "")
    }

    /// Makes the file the sizes of the entries of `tree`.
    pub(crate) fn commit_sizes_of(self, tree: &Hash) -> Result {
        self.commit_as(tree, ".tree")
    }
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            self.store.remove(file);
        }
    }
}

// The rest is what the C code uses; `cache.h` declares it.

fn file_or_err_ptr(file: Result<OwnedFile>) -> *mut bindings::file {
    match file {
        Ok(file) => file.into_raw(),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// `store` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_store_create_scratch_file(store: *const Store) -> *mut bindings::file {
    // SAFETY: The caller promises that `store` is valid.
    file_or_err_ptr(unsafe { (*store).create() })
}

/// # Safety
///
/// `store` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_store_create_scratch_file_inum(
    store: *const Store,
    inode: c_ulong,
) -> *mut bindings::file {
    // SAFETY: The caller promises that `store` is valid.
    file_or_err_ptr(unsafe { (*store).create_for_inode(inode as u64) })
}

/// # Safety
///
/// `store` must be valid, and `file` must be a file from its scratch directory.
#[no_mangle]
unsafe extern "C" fn cas_store_remove_scratch(store: *const Store, file: *mut bindings::dentry) {
    // SAFETY: The caller promises this.
    unsafe { (*store).remove(&Dentry::get(file)) };
}

/// # Safety
///
/// `store` and `hash` must be valid, and `file` must be a file from its scratch directory.
#[no_mangle]
unsafe extern "C" fn cas_store_put_file(
    store: *const Store,
    hash: *const Hash,
    file: *mut bindings::dentry,
) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(unsafe { (*store).put(&*hash, "", &Dentry::get(file)) })
}

/// # Safety
///
/// `store` and `hash` must be valid, and `buf` must be valid for reads of `len` bytes.
#[no_mangle]
unsafe extern "C" fn cas_store_put_bytes(
    store: *const Store,
    hash: *const Hash,
    buf: *const u8,
    len: usize,
) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(unsafe { (*store).put_bytes(&*hash, core::slice::from_raw_parts(buf, len)) })
}

/// # Safety
///
/// `store` and `hash` must be valid, and `path` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_store_get_path(
    store: *const Store,
    hash: *const Hash,
    path: *mut bindings::path,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { write_path((*store).path(&*hash), path) }
}

pub(crate) fn to_errno(result: Result) -> c_int {
    match result {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

/// Passes on a path to C code.
///
/// # Safety
///
/// `out` must be valid for writes.
pub(crate) unsafe fn write_path(path: Result<Path>, out: *mut bindings::path) -> c_int {
    to_errno(path.map(|path| {
        // SAFETY: The caller promises that `out` is valid for writes.
        unsafe { out.write(path.into_raw()) }
    }))
}
