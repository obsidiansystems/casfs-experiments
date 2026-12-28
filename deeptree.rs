// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Deep trees, which describe several levels of directories in one object.

use crate::{
    ffi::{
        self,
        Provider, //
    },
    hash::Hash,
    object::ObjectType,
    stream::{
        Path,
        Reader, //
    },
};
use core::mem::MaybeUninit;
use kernel::{
    bindings,
    error::to_result,
    prelude::*, //
};

/// `struct cas_deep_entry`
#[repr(C)]
struct DeepEntry {
    hash: Hash,
    kind: ObjectType,
    size: u64,
    name: [u8; bindings::PATH_MAX as usize],
}

/// `struct cas_deeptree`, a deep tree that is being read.
struct DeepTree(Reader);

impl DeepTree {
    fn open(provider: &Provider, hash: &Hash) -> Result<Self> {
        let provider = core::ptr::from_ref(provider).cast_mut();
        let mut kind = 0;
        // SAFETY: The arguments are valid.
        to_result(unsafe { ffi::cas_provider_query(provider, hash, &mut kind) })?;

        let mut path = MaybeUninit::uninit();
        // SAFETY: The arguments are valid.
        to_result(unsafe { ffi::cas_provider_path(provider, kind, hash, path.as_mut_ptr()) })?;
        // SAFETY: On success, the function sets the path and passes on a reference to it.
        let path = unsafe { Path::from_raw(path.assume_init()) };

        let mut reader = Reader::open(&path, true)?;
        reader.read_header(b"deeptree")?;
        Ok(Self(reader))
    }

    fn next_entry(&mut self, entry: &mut DeepEntry) -> Result {
        entry.hash = Hash::read(&mut self.0)?;
        entry.size = self.0.read_varint()?;
        entry.kind = ObjectType::from_mode(self.0.read_varint()?)?;
        self.0.read_until(b'\0', &mut entry.name)?;
        Ok(())
    }
}

// The rest is what the C code uses; `deeptree.h` declares it.

/// # Safety
///
/// `provider` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_deeptree_open(
    provider: *mut Provider,
    hash: *const Hash,
) -> *mut DeepTree {
    // SAFETY: The caller promises that the pointers are valid.
    let tree = unsafe { DeepTree::open(&*provider, &*hash) };
    match tree.and_then(|tree| Ok(KBox::new(tree, GFP_KERNEL)?)) {
        Ok(tree) => KBox::into_raw(tree),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// `tree` must come from `cas_deeptree_open()`, and nothing else may use it at the same time.
/// `entry` must be valid for writes and initialized.
#[no_mangle]
unsafe extern "C" fn cas_deeptree_next_entry(tree: *mut DeepTree, entry: *mut DeepEntry) -> c_int {
    // SAFETY: The caller promises that the pointers are valid.
    match unsafe { (*tree).next_entry(&mut *entry) } {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

/// # Safety
///
/// `tree` must come from `cas_deeptree_open()`, and must not be used after this.
#[no_mangle]
unsafe extern "C" fn cas_deeptree_destroy(tree: *mut DeepTree) {
    // SAFETY: The caller promises that `tree` comes from `KBox::into_raw()`.
    drop(unsafe { KBox::from_raw(tree) });
}
