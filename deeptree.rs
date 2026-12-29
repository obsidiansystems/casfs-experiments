// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Deep trees, which describe several levels of directories in one object.

use crate::{
    hash::Hash,
    object::ObjectType,
    provider::Provider,
    stream::Reader, //
};
use kernel::prelude::*;

/// An entry of a deep tree.
pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) kind: ObjectType,
    pub(crate) hash: Hash,
    /// For a directory, how many entries describe it.
    pub(crate) size: u64,
}

/// A deep tree that is being read.
pub(crate) struct DeepTree(Reader);

impl DeepTree {
    pub(crate) fn open(provider: &Provider, hash: &Hash) -> Result<Self> {
        let mut reader = Reader::open(&provider.object_or_blob(hash)?, true)?;
        reader.read_header(b"deeptree")?;
        Ok(Self(reader))
    }

    /// Reads the next entry. Its name has to fit in `name` with a zero after it.
    pub(crate) fn next_entry<'a>(&mut self, name: &'a mut [u8]) -> Result<Entry<'a>> {
        let hash = Hash::read(&mut self.0)?;
        let size = self.0.read_varint()?;
        let kind = ObjectType::from_mode(self.0.read_varint()?)?;
        let name = self.0.read_until(b'\0', name)?;
        Ok(Entry {
            name,
            kind,
            hash,
            size,
        })
    }
}
