// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Converting between the objects of a store and the files in `.git/objects`.
//!
//! Git compresses all objects, and starts them with a header. A store has trees and commits in the
//! same format, but only the content of blobs.

use crate::{
    hash::Hash,
    provider::Provider,
    provider::RequestType,
    store::{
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
use core::fmt::Write;
use kernel::{
    page::PAGE_SIZE,
    prelude::*,
    str::Formatter,
    zlib::Deflate, //
};

/// Writes a blob to `out` as Git stores it. Returns the size of that.
pub(crate) fn export(blob: &Path, out: &OwnedFile) -> Result<i64> {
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

/// Returns the size of the file that [`export`] makes from a blob with `size` bytes.
pub(crate) fn exported_size(size: u64) -> u64 {
    /// The most that zlib puts into one block without compression.
    const BLOCK_SIZE: u64 = 65535;

    let digits = size.checked_ilog10().map_or(1, |n| u64::from(n) + 1);
    let len = size.saturating_add(b"blob \0".len() as u64 + digits);
    // Each block has a header, and there is one at the start and a checksum at the end.
    len.saturating_add(2 + len.div_ceil(BLOCK_SIZE) * 5 + 4)
}

/// Puts a file that Git wrote into the store. `hash` is what Git named it.
pub(crate) fn import(provider: &Provider, path: &Path, hash: &Hash) -> Result {
    let mut reader = Reader::open(path, true)?;
    let mut start = [0; 2];
    reader.read_exact(&mut start)?;

    let (blobs, objects) = (provider.cache().blobs(), provider.cache().objects());
    let kind = match &start {
        b"bl" => {
            import_blob(blobs, &mut reader, hash)?;
            RequestType::Blob
        }
        b"tr" => {
            import_as_is(objects, path, hash)?;
            RequestType::Tree
        }
        // "commit" and "tag"
        b"co" | b"ta" => {
            import_as_is(objects, path, hash)?;
            RequestType::Object
        }
        _ => return Err(EINVAL),
    };

    provider.report_new(hash, kind);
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
