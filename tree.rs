// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Git trees, which describe one directory.
//!
//! Next to a tree, the store has a file with the sizes of its entries, which Git does not record.

use crate::{
    ffi::{
        self,
        DirIndexEntry,
        Fs,
        Node,
        Store, //
    },
    hash::Hash,
    object::ObjectType,
    stream::{
        parse,
        Path,
        Reader,
        Writer, //
    },
};
use core::{
    fmt::Write,
    mem::MaybeUninit,
    ptr::NonNull, //
};
use kernel::{
    bindings,
    error::to_result,
    prelude::*,
    str::Formatter, //
};

/// `struct cas_dir_entry`
#[repr(C)]
struct DirEntry {
    name: [u8; bindings::NAME_MAX as usize + 1],
    kind: ObjectType,
    hash: Hash,
    size: i64,
}

/// `struct cas_tree`, a tree that is being read.
struct Tree {
    git: Reader,
    sizes: Reader,
    len: u64,
}

impl Tree {
    fn open(fs: &Fs, hash: &Hash) -> Result<Self> {
        // SAFETY: `fs` is valid.
        let provider = unsafe { ffi::casfs_helper_provider(core::ptr::from_ref(fs).cast_mut()) };
        // SAFETY: The arguments are valid.
        to_result(unsafe { ffi::cas_provider_query_tree(provider, hash) })?;

        let mut path = MaybeUninit::uninit();
        let mut sizes_path = MaybeUninit::uninit();
        // SAFETY: The arguments are valid.
        to_result(unsafe {
            ffi::cas_provider_tree_paths(provider, hash, path.as_mut_ptr(), sizes_path.as_mut_ptr())
        })?;
        // SAFETY: On success, the function sets both paths and passes on references to them.
        let (path, sizes_path) = unsafe {
            (
                Path::from_raw(path.assume_init()),
                Path::from_raw(sizes_path.assume_init()),
            )
        };

        let mut git = Reader::open(&path, true)?;
        let sizes = Reader::open(&sizes_path, false)?;
        let len = git.read_header(b"tree")?;
        Ok(Self { git, sizes, len })
    }

    fn entry_count(&self) -> usize {
        self.sizes.file_size() as usize / size_of::<u64>()
    }

    fn next_entry(&mut self, entry: &mut DirEntry) -> Result {
        let mut mode = [0; 8];
        let mode = parse(self.git.read_until(b' ', &mut mode)?, 8)?;
        entry.kind = ObjectType::from_mode(mode)?;
        self.git.read_until(b'\0', &mut entry.name)?;
        entry.hash = Hash::read(&mut self.git)?;

        let mut size = [0; size_of::<u64>()];
        self.sizes.read_exact(&mut size)?;
        entry.size = i64::from_le_bytes(size);
        Ok(())
    }
}

/// The entries of a directory, in the order that Git wants.
///
/// # Invariants
///
/// `next` is null or an entry of a directory that does not change while this exists.
struct Entries {
    next: *mut DirIndexEntry,
}

impl Entries {
    /// # Safety
    ///
    /// `dir` must be a directory, and the caller must keep it locked while it uses the result.
    unsafe fn new(dir: *mut Node) -> Self {
        // INVARIANT: The caller promises that `dir` stays locked.
        Self {
            // SAFETY: The caller promises that `dir` is a directory.
            next: unsafe { ffi::casfs_helper_first_entry(dir) },
        }
    }
}

impl Iterator for Entries {
    type Item = NonNull<DirIndexEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = NonNull::new(self.next)?;
        // SAFETY: By the type invariant this is an entry.
        self.next = unsafe { ffi::casfs_helper_next_entry(entry.as_ptr()) };
        Some(entry)
    }
}

/// Formats `args` in `buf`, which must be large enough.
fn format<'a>(buf: &'a mut [u8], args: kernel::fmt::Arguments<'_>) -> Result<&'a [u8]> {
    let mut f = Formatter::new(buf);
    f.write_fmt(args)?;
    let len = f.bytes_written();
    Ok(&buf[..len])
}

/// Stores the tree of the directory `dir`, unless its hash is `old_hash`. Returns the hash and
/// the size of a tree that was stored.
///
/// # Safety
///
/// `dir` must be a directory of `fs`, and the caller must have locked it.
unsafe fn store(fs: &Fs, dir: *mut Node, old_hash: &Hash) -> Result<Option<(Hash, u64)>> {
    let fs = core::ptr::from_ref(fs).cast_mut();
    // SAFETY: `fs` is valid, and so is its store for as long.
    let store = unsafe { &*ffi::casfs_helper_object_store(fs) };
    let mut buf = [0; 32];

    // The size comes first in a tree, so find it out before writing anything.
    let mut size = 0;
    // SAFETY: The caller promises that `dir` is locked.
    for entry in unsafe { Entries::new(dir) } {
        // SAFETY: The directory is locked, so nothing else uses the entry, and its node is valid.
        let entry = unsafe { &mut *entry.as_ptr() };
        // This can change at any time, but the tree has to agree with the size.
        // SAFETY: The node is valid.
        entry.inc_in_tree = !unsafe { ffi::casfs_helper_node_is_excluded(entry.node) };
        if !entry.inc_in_tree {
            continue;
        }
        // SAFETY: The node is valid.
        let mode = unsafe { ffi::casfs_helper_node_type(entry.node) }.tree_mode()?;
        size += format(&mut buf, fmt!("{mode:o} "))?.len()
            + entry.name_len as usize
            + 1
            + size_of::<Hash>();
    }

    let mut git = Writer::new(store, true)?;
    let mut sizes = Writer::new(store, false)?;
    git.write(format(&mut buf, fmt!("tree {size}\0"))?)?;

    // SAFETY: As above.
    for entry in unsafe { Entries::new(dir) } {
        // SAFETY: As above.
        let entry = unsafe { &*entry.as_ptr() };
        if !entry.inc_in_tree {
            continue;
        }
        // SAFETY: The node is valid.
        let mode = unsafe { ffi::casfs_helper_node_type(entry.node) }.tree_mode()?;
        git.write(format(&mut buf, fmt!("{mode:o} "))?)?;
        // SAFETY: The key starts with the name.
        git.write(unsafe { core::slice::from_raw_parts(entry.key, entry.name_len as usize) })?;
        git.write(b"\0")?;

        let mut hash = Hash::ZERO;
        let mut size = 0;
        // SAFETY: The arguments are valid.
        to_result(unsafe { ffi::cas_snapshot_node(entry.node, &mut hash, &mut size) })?;
        git.write(hash.as_bytes())?;
        sizes.write(&size.to_le_bytes())?;
    }

    let git = git.finish()?;
    let sizes = sizes.finish()?;
    let (hash, len) = (git.hash, git.len);
    if hash == *old_hash {
        return Ok(None);
    }

    // The sizes go first, so that there is never a tree without them.
    sizes.commit_sizes_of(&hash)?;
    git.commit()?;

    // SAFETY: The arguments are valid.
    unsafe {
        ffi::cas_provider_queue_new_object(
            ffi::casfs_helper_provider(fs),
            &hash,
            ffi::REQUEST_OBJECT,
        )
    };
    Ok(Some((hash, len)))
}

/// Stores the tree without entries.
fn store_empty(store: &Store) -> Result {
    let mut git = Writer::new(store, true)?;
    git.write(b"tree 0\0")?;
    let git = git.finish()?;
    Writer::new(store, false)?
        .finish()?
        .commit_sizes_of(&git.hash)?;
    git.commit()
}

// The rest is what the C code uses; `tree.h` declares it.

/// # Safety
///
/// `fs` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_tree_open(fs: *mut Fs, hash: *const Hash) -> *mut Tree {
    // SAFETY: The caller promises that the pointers are valid.
    let tree = unsafe { Tree::open(&*fs, &*hash) };
    match tree.and_then(|tree| Ok(KBox::new(tree, GFP_KERNEL)?)) {
        Ok(tree) => KBox::into_raw(tree),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// `tree` must come from `cas_tree_open()`, and must not be used after this.
#[no_mangle]
unsafe extern "C" fn cas_tree_destroy(tree: *mut Tree) {
    // SAFETY: The caller promises that `tree` comes from `KBox::into_raw()`.
    drop(unsafe { KBox::from_raw(tree) });
}

/// # Safety
///
/// `tree` must come from `cas_tree_open()`.
#[no_mangle]
unsafe extern "C" fn cas_tree_len(tree: *const Tree) -> u64 {
    // SAFETY: The caller promises that `tree` is valid.
    unsafe { (*tree).len }
}

/// # Safety
///
/// `tree` must come from `cas_tree_open()`.
#[no_mangle]
unsafe extern "C" fn cas_tree_entry_count(tree: *const Tree) -> usize {
    // SAFETY: The caller promises that `tree` is valid.
    unsafe { (*tree).entry_count() }
}

/// # Safety
///
/// `tree` must come from `cas_tree_open()`, and nothing else may use it at the same time.
/// `entry` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_tree_next_entry(
    tree: *mut Tree,
    entry: *mut MaybeUninit<DirEntry>,
) -> c_int {
    // SAFETY: The caller promises that `entry` is valid for writes, and zero is valid for every
    // field.
    let entry = unsafe {
        entry.write_bytes(0, 1);
        (*entry).assume_init_mut()
    };
    // SAFETY: The caller promises that `tree` is valid.
    match unsafe { (*tree).next_entry(entry) } {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

/// # Safety
///
/// `dir` must be a directory of `fs`, and the caller must have locked it. `old_hash` must be
/// valid, and `hash` and `len` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_tree_store(
    fs: *mut Fs,
    dir: *mut Node,
    old_hash: *const Hash,
    hash: *mut Hash,
    len: *mut u64,
) -> c_int {
    // SAFETY: The caller promises all of this.
    match unsafe { store(&*fs, dir, &*old_hash) } {
        Ok(None) => 0,
        Ok(Some((new_hash, new_len))) => {
            // SAFETY: The caller promises that these are valid for writes.
            unsafe {
                hash.write(new_hash);
                len.write(new_len);
            }
            1
        }
        Err(e) => e.to_errno(),
    }
}

/// # Safety
///
/// `store` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_tree_store_empty(store: *mut Store) -> c_int {
    // SAFETY: The caller promises that `store` is valid.
    match store_empty(unsafe { &*store }) {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}
