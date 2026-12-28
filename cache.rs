// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The local cache, a directory with a store for each kind of object.

use crate::{
    hash::Hash,
    store::{
        to_errno,
        write_path,
        ScratchDir,
        Store, //
    },
    tree,
    vfs::Path, //
};
use kernel::{
    bindings,
    prelude::*,
    str::CString,
    sync::Arc, //
};

/// `struct cas_cache`
struct Cache {
    /// The content of files.
    blobs: Store,
    /// Trees and commits, compressed as Git does.
    objects: Store,
    /// Files that are named by the hash of the identifier that they were requested with.
    aris: Store,
    root: Path,
    scratch_name: CString,
}

impl Cache {
    fn new(dir: &CStr, scratch_name: &CStr) -> Result<Self> {
        let root =
            Path::open_dir(dir).inspect_err(|e| pr_err!("failed to resolve '{dir}': {e:?}\n"))?;
        let scratch = Arc::new(ScratchDir::new(&root, scratch_name.to_bytes())?, GFP_KERNEL)?;
        let this = Self {
            blobs: Store::new(&root, b"blobs", scratch.clone())?,
            objects: Store::new(&root, b"objects", scratch.clone())?,
            aris: Store::new(&root, b"aris", scratch)?,
            root,
            scratch_name: scratch_name.try_into()?,
        };
        this.blobs.put_bytes(&Hash::EMPTY_FILE, &[])?;
        tree::store_empty(&this.objects)?;
        Ok(this)
    }

    /// Checks whether there is a tree with the sizes of its entries.
    fn query_tree(&self, hash: &Hash) -> Result {
        self.objects.path(hash)?;
        self.objects.sizes_path(hash)?;
        Ok(())
    }
}

// The rest is what the C code uses; `cache.h` declares it.

/// # Safety
///
/// The arguments must be valid strings.
#[no_mangle]
unsafe extern "C" fn cas_cache_create(
    dir: *const c_char,
    scratch_name: *const c_char,
) -> *mut Cache {
    // SAFETY: The caller promises that these are valid strings.
    let cache = unsafe { Cache::new(CStr::from_char_ptr(dir), CStr::from_char_ptr(scratch_name)) };
    match cache.and_then(|cache| Ok(KBox::new(cache, GFP_KERNEL)?)) {
        Ok(cache) => KBox::into_raw(cache),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// `cache` must come from `cas_cache_create()`, and must not be used after this.
#[no_mangle]
unsafe extern "C" fn cas_cache_destroy(cache: *mut Cache) {
    // SAFETY: The caller promises that `cache` comes from `KBox::into_raw()`.
    drop(unsafe { KBox::from_raw(cache) });
}

/// # Safety
///
/// `cache` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_blobs(cache: *const Cache) -> *const Store {
    // SAFETY: The caller promises that `cache` is valid.
    unsafe { &(*cache).blobs }
}

/// # Safety
///
/// `cache` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_objects(cache: *const Cache) -> *const Store {
    // SAFETY: The caller promises that `cache` is valid.
    unsafe { &(*cache).objects }
}

/// # Safety
///
/// `cache` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_aris(cache: *const Cache) -> *const Store {
    // SAFETY: The caller promises that `cache` is valid.
    unsafe { &(*cache).aris }
}

/// # Safety
///
/// `cache` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_root(cache: *const Cache) -> *const bindings::path {
    // SAFETY: The caller promises that `cache` is valid.
    unsafe { (*cache).root.as_ptr() }
}

/// # Safety
///
/// `cache` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_scratch_name(cache: *const Cache) -> *const c_char {
    // SAFETY: The caller promises that `cache` is valid.
    unsafe { (*cache).scratch_name.as_char_ptr() }
}

/// # Safety
///
/// `cache` and `hash` must be valid, and `buf` and `size` must be valid for writes. The caller has
/// to free the buffer with `kfree()`.
#[no_mangle]
unsafe extern "C" fn cas_cache_get_blob_bytes(
    cache: *const Cache,
    hash: *const Hash,
    buf: *mut *mut u8,
    size: *mut isize,
) -> c_int {
    // SAFETY: The caller promises that `cache` and `hash` are valid.
    let data = unsafe { (*cache).blobs.path(&*hash) }
        .and_then(|path| path.open())
        .and_then(|file| file.read_all());
    to_errno(data.map(|data| {
        let (ptr, len, _) = data.into_raw_parts();
        // SAFETY: The caller promises that these are valid for writes.
        unsafe {
            // There is no memory to free for an empty vector.
            buf.write(if len == 0 { core::ptr::null_mut() } else { ptr });
            size.write(len as isize);
        }
    }))
}

/// # Safety
///
/// `cache` and `hash` must be valid, and `size` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_cache_blob_size(
    cache: *const Cache,
    hash: *const Hash,
    size: *mut isize,
) -> c_int {
    // SAFETY: The caller promises that these are valid.
    to_errno(unsafe {
        (*cache)
            .blobs
            .path(&*hash)
            .map(|path| size.write(path.size() as isize))
    })
}

/// # Safety
///
/// `cache` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_query_object(cache: *const Cache, hash: *const Hash) -> c_int {
    // SAFETY: The caller promises that these are valid.
    to_errno(unsafe { (*cache).objects.path(&*hash).map(drop) })
}

/// # Safety
///
/// `cache` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_query_blob(cache: *const Cache, hash: *const Hash) -> c_int {
    // SAFETY: The caller promises that these are valid.
    to_errno(unsafe { (*cache).blobs.path(&*hash).map(drop) })
}

/// # Safety
///
/// `cache` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_cache_query_tree(cache: *const Cache, hash: *const Hash) -> c_int {
    // SAFETY: The caller promises that these are valid.
    to_errno(unsafe { (*cache).query_tree(&*hash) })
}

/// # Safety
///
/// `cache` and `hash` must be valid, and `path` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_cache_get_meta_tree_path(
    cache: *const Cache,
    hash: *const Hash,
    path: *mut bindings::path,
) -> c_int {
    // SAFETY: The caller promises that these are valid.
    unsafe { write_path((*cache).objects.sizes_path(&*hash), path) }
}
