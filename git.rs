// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Converting between the objects of a store and the files in `.git/objects`.
//!
//! Git compresses all objects, and starts them with a header. A store has trees and commits in the
//! same format, but only the content of blobs.

use crate::{
    ffi::{
        self,
        Fs, //
    },
    hash::Hash,
    store::{
        to_errno,
        Scratch,
        Store, //
    },
    stream::{
        parse,
        Reader, //
    },
    vfs::{
        OwnedFile,
        Path, //
    },
};
use core::{
    fmt::Write,
    mem::ManuallyDrop, //
};
use kernel::{
    bindings,
    page::PAGE_SIZE,
    prelude::*,
    str::Formatter,
    zlib::Deflate, //
};

/// Writes a blob to `out` as Git stores it. Returns the size of that.
fn export(blob: &Path, out: &OwnedFile) -> Result<i64> {
    let blob = blob.open()?;
    // Git reads the file right away, so compressing it would only take time.
    let mut deflate = Deflate::new(0)?;
    let mut buf = KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?;
    let mut compressed = KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?;
    let mut read_pos = 0;
    let mut write_pos = 0;

    let mut header = Formatter::new(&mut buf);
    write!(header, "blob {}\0", blob.size())?;
    let mut len = header.bytes_written();
    // At the end of the file, this goes on until all of the output is written.
    loop {
        let mut data = &buf[..len];
        loop {
            let progress = deflate.run(data, &mut compressed, len == 0)?;
            out.write_all(&compressed[..progress.produced], &mut write_pos)?;
            data = &data[progress.consumed..];
            if progress.done {
                return Ok(write_pos);
            }
            if len != 0 && data.is_empty() {
                break;
            }
        }
        len = blob.read(&mut buf, &mut read_pos)?;
    }
}

/// Puts a file that Git wrote into the store. `hash` is what Git named it.
fn import(fs: *mut Fs, path: &Path, hash: &Hash) -> Result {
    let mut reader = Reader::open(path, true)?;
    let mut start = [0; 2];
    reader.read_exact(&mut start)?;

    // SAFETY: `fs` is valid.
    let (blobs, objects) = unsafe {
        (
            &*ffi::casfs_helper_blob_store(fs),
            &*ffi::casfs_helper_object_store(fs),
        )
    };
    let kind = match &start {
        b"bl" => {
            import_blob(blobs, &mut reader, hash)?;
            ffi::REQUEST_BLOB
        }
        b"tr" => {
            import_as_is(objects, path, hash)?;
            ffi::REQUEST_TREE
        }
        // "commit" and "tag"
        b"co" | b"ta" => {
            import_as_is(objects, path, hash)?;
            ffi::REQUEST_OBJECT
        }
        _ => return Err(EINVAL),
    };

    // SAFETY: The arguments are valid.
    unsafe { ffi::cas_provider_queue_new_object(ffi::casfs_helper_provider(fs), hash, kind) };
    Ok(())
}

/// Stores the content of a blob. `reader` is after the first two letters.
fn import_blob(store: &Store, reader: &mut Reader, hash: &Hash) -> Result {
    let mut header = [0; 32];
    let size = reader
        .read_until(b'\0', &mut header)?
        .strip_prefix(b"ob ")
        .ok_or(EINVAL)?;
    let mut left = parse(size, 10)?;

    let file = store.create()?;
    let scratch = Scratch::new(store, file.dentry());
    let mut buf = KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?;
    let mut pos = 0;
    while left > 0 {
        let n = left.min(PAGE_SIZE as u64) as usize;
        reader.read_exact(&mut buf[..n])?;
        file.write_all(&buf[..n], &mut pos)?;
        left -= n as u64;
    }
    file.close()?;
    scratch.commit(hash)
}

/// Stores a copy of a file.
fn import_as_is(store: &Store, path: &Path, hash: &Hash) -> Result {
    let from = path.open()?;
    let to = store.create()?;
    let scratch = Scratch::new(store, to.dentry());
    let mut buf = KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?;
    let mut read_pos = 0;
    let mut write_pos = 0;
    loop {
        match from.read(&mut buf, &mut read_pos)? {
            0 => break,
            n => to.write_all(&buf[..n], &mut write_pos)?,
        }
    }
    to.close()?;
    scratch.commit(hash)
}

// The rest is what the C code uses; `ctrl/git/ctrl.h` declares it.

/// # Safety
///
/// `blob` must be the path of a file, and `out` must be a file that is open for writing.
#[no_mangle]
unsafe extern "C" fn cas_git_export(blob: *const Path, out: *mut bindings::file) -> i64 {
    // SAFETY: The caller promises that this is an open file, and it is not closed here.
    let out = ManuallyDrop::new(unsafe { OwnedFile::from_raw(out) });
    // SAFETY: The caller promises that this is the path of a file.
    match export(unsafe { &*blob }, &out) {
        Ok(size) => size,
        Err(e) => {
            pr_err!("failed to make a git object: {e:?}\n");
            i64::from(e.to_errno())
        }
    }
}

/// # Safety
///
/// `fs` and `hash` must be valid, and `path` must be the path of a file.
#[no_mangle]
unsafe extern "C" fn cas_git_import(fs: *mut Fs, path: *const Path, hash: *const Hash) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(
        unsafe { import(fs, &*path, &*hash) }
            .inspect_err(|e| pr_err!("failed to store a git object: {e:?}\n")),
    )
}
