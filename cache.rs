// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The local cache, a directory with a store for each kind of object.

use crate::{
    hash::Hash,
    store::{
        ScratchDir,
        Store, //
    },
    tree,
    vfs::Path, //
};
use kernel::{
    prelude::*,
    str::CString,
    sync::Arc, //
};

pub(crate) struct Cache {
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
    pub(crate) fn new(dir: &CStr, scratch_name: &CStr) -> Result<Self> {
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

    pub(crate) fn blobs(&self) -> &Store {
        &self.blobs
    }

    pub(crate) fn objects(&self) -> &Store {
        &self.objects
    }

    /// Returns the directory that the stores are in.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the name of the directory for files that are not finished yet.
    pub(crate) fn scratch_name(&self) -> &CStr {
        &self.scratch_name
    }

    pub(crate) fn aris(&self) -> &Store {
        &self.aris
    }
}
