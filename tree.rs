// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Git trees, which describe one directory.
//!
//! Next to a tree, the store has a file with the sizes of its entries, which Git does not record.

use crate::{
    file,
    hash::Hash,
    node::Locked,
    object::ObjectType,
    provider::Provider,
    provider::RequestType,
    store::Store,
    stream::{
        parse,
        Reader,
        Writer, //
    }, //
};
use core::fmt::Write;
use kernel::{
    prelude::*,
    str::Formatter, //
};

/// An entry of a tree.
pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) kind: ObjectType,
    pub(crate) hash: Hash,
    pub(crate) size: i64,
}

/// A tree that is being read.
pub(crate) struct Tree {
    git: Reader,
    sizes: Reader,
    len: u64,
}

impl Tree {
    pub(crate) fn open(provider: &Provider, hash: &Hash) -> Result<Self> {
        let (path, sizes_path) = provider.tree(hash)?;

        let mut git = Reader::open(&path, true)?;
        let sizes = Reader::open(&sizes_path, false)?;
        let len = git.read_header(b"tree")?;
        Ok(Self { git, sizes, len })
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn entry_count(&self) -> usize {
        self.sizes.file_size() as usize / size_of::<u64>()
    }

    /// Reads the next entry. Its name has to fit in `name` with a zero after it.
    pub(crate) fn next_entry<'a>(&mut self, name: &'a mut [u8]) -> Result<Entry<'a>> {
        let mut mode = [0; 8];
        let mode = parse(self.git.read_until(b' ', &mut mode)?, 8)?;
        let kind = ObjectType::from_mode(mode)?;
        let name = self.git.read_until(b'\0', name)?;
        let hash = Hash::read(&mut self.git)?;

        let mut size = [0; size_of::<u64>()];
        self.sizes.read_exact(&mut size)?;
        Ok(Entry {
            name,
            kind,
            hash,
            size: i64::from_le_bytes(size),
        })
    }
}

/// Formats `args` in `buf`, which must be large enough.
fn format<'a>(buf: &'a mut [u8], args: kernel::fmt::Arguments<'_>) -> Result<&'a [u8]> {
    let mut f = Formatter::new(buf);
    f.write_fmt(args)?;
    let len = f.bytes_written();
    Ok(&buf[..len])
}

/// Stores the tree of the directory `dir`, unless its hash is `old_hash`. Returns the hash of a
/// tree that was stored.
pub(crate) fn store(dir: &mut Locked<'_>, old_hash: &Hash) -> Result<Option<Hash>> {
    let node = dir.node();
    let store = node.provider().cache().objects();
    let mut buf = [0; 32];

    // The size comes first in a tree, so find it out before writing anything.
    let mut size = 0;
    for (name, child) in dir.index_mut().iter_mut() {
        // This can change at any time, but the tree has to agree with the size.
        child.in_tree = !child.node().is_excluded();
        if child.in_tree {
            let mode = child.node().kind().tree_mode()?;
            size += format(&mut buf, fmt!("{mode:o} "))?.len()
                + name.as_bytes().len()
                + 1
                + size_of::<Hash>();
        }
    }

    let mut git = Writer::new(store, true)?;
    let mut sizes = Writer::new(store, false)?;
    git.write(format(&mut buf, fmt!("tree {size}\0"))?)?;

    for (name, child) in dir.index().iter().filter(|(_, child)| child.in_tree) {
        let mode = child.node().kind().tree_mode()?;
        git.write(format(&mut buf, fmt!("{mode:o} "))?)?;
        git.write(name.as_bytes())?;
        git.write(b"\0")?;

        let child = child.node();
        if child.kind().is_file() && child.is_loaded() {
            file::snapshot(child)?;
        }
        let (hash, _, size) = child.hashes();
        git.write(hash.as_bytes())?;
        sizes.write(&size.to_le_bytes())?;
    }

    let git = git.finish()?;
    let sizes = sizes.finish()?;
    let hash = git.hash;
    if hash == *old_hash {
        return Ok(None);
    }

    // The sizes go first, so that there is never a tree without them.
    sizes.commit_sizes_of(&hash)?;
    git.commit()?;

    node.provider().report_new(&hash, RequestType::Object);
    Ok(Some(hash))
}

/// Stores the tree without entries.
pub(crate) fn store_empty(store: &Store) -> Result {
    let mut git = Writer::new(store, true)?;
    git.write(b"tree 0\0")?;
    let git = git.finish()?;
    Writer::new(store, false)?
        .finish()?
        .commit_sizes_of(&git.hash)?;
    git.commit()
}
