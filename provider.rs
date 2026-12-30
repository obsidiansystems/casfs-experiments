// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Getting objects from the cache, or from the daemon if they are not there.

use crate::{
    cache::Cache,
    hash::Hash,
    remote::{
        message,
        Remote, //
    },
    sysfs::Status,
    vfs::Path, //
};
use kernel::{
    prelude::*,
    str::BStr,
    sync::Arc, //
};

/// The objects that a mount can use.
pub(crate) struct Provider {
    /// `None` if the mount only uses its cache.
    remote: Option<Remote>,
    cache: Cache,
    status: Arc<Status>,
}

/// The kinds of objects that the daemon can be told about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestType {
    Blob,
    Tree,
    /// Anything that is stored as Git does, such as a commit.
    Object,
}

/// The longest identifier of a file that does not have a hash.
pub(crate) const MAX_ARI_LEN: usize = 4096;

/// What is known about an object without getting it.
pub(crate) struct StatInfo {
    pub(crate) size: u64,
    pub(crate) kind: RequestType,
}

/// Replaces errors that would be confusing for whoever uses a file.
fn hide_details(e: Error) -> Error {
    const KNOWN: [Error; 9] = [
        ERESTARTSYS,
        EINTR,
        ENOMEM,
        ENOENT,
        ETIMEDOUT,
        ENOKEY,
        ENOTCONN,
        ENETDOWN,
        EINVAL,
    ];
    if KNOWN.contains(&e) {
        e
    } else {
        EIO
    }
}

impl Provider {
    pub(crate) fn new(cache: Cache, remote: Option<Remote>, status: Arc<Status>) -> Self {
        Self {
            remote,
            cache,
            status,
        }
    }

    pub(crate) fn cache(&self) -> &Cache {
        &self.cache
    }

    /// Returns the last error that the daemon reported, or the one from losing the connection.
    pub(crate) fn status(&self) -> Result {
        self.status.get()
    }

    /// Calls `lookup`, and if there is no such object, gets it with a request and tries again.
    fn get<T>(&self, kind: u8, hash: &Hash, lookup: impl Fn(&Cache) -> Result<T>) -> Result<T> {
        self.get_with(kind, hash.as_bytes(), hash, lookup)
    }

    fn get_with<T>(
        &self,
        kind: u8,
        data: &[u8],
        target: &dyn kernel::fmt::Display,
        lookup: impl Fn(&Cache) -> Result<T>,
    ) -> Result<T> {
        let result = match (lookup(self.cache()), &self.remote) {
            (Err(e), Some(remote)) if e == ENOENT => self
                .status()
                .and_then(|()| remote.request(kind, data, target))
                .and_then(|_| lookup(self.cache())),
            (result, _) => result,
        };
        result.map_err(hide_details)
    }

    pub(crate) fn blob(&self, hash: &Hash) -> Result<Path> {
        self.get(message::FETCH_BLOB, hash, |cache| cache.blobs().path(hash))
    }

    pub(crate) fn blob_bytes(&self, hash: &Hash) -> Result<KVec<u8>> {
        self.blob(hash)
            .and_then(|path| path.open()?.read_all())
            .map_err(hide_details)
    }

    /// Stores a blob, and tells the daemon about it.
    pub(crate) fn put_blob(&self, hash: &Hash, data: &[u8]) -> Result {
        self.cache().blobs().put_bytes(hash, data)?;
        self.report_new(hash, RequestType::Blob);
        Ok(())
    }

    /// Returns the path of a commit or tree.
    pub(crate) fn object(&self, hash: &Hash) -> Result<Path> {
        self.get(message::FETCH_OBJECT, hash, |cache| {
            cache.objects().path(hash)
        })
    }

    /// Returns the paths of a tree and the sizes of its entries.
    pub(crate) fn tree(&self, hash: &Hash) -> Result<(Path, Path)> {
        self.get(message::FETCH_TREE, hash, |cache| {
            let objects = cache.objects();
            Ok((objects.path(hash)?, objects.sizes_path(hash)?))
        })
    }

    /// Returns the path of an object, and whether it is a blob.
    fn object_or_blob_in(cache: &Cache, hash: &Hash) -> Result<(Path, bool)> {
        match cache.objects().path(hash) {
            Err(e) if e == ENOENT => Ok((cache.blobs().path(hash)?, true)),
            result => Ok((result?, false)),
        }
    }

    /// Returns the path of something that is an object or a blob.
    pub(crate) fn object_or_blob(&self, hash: &Hash) -> Result<Path> {
        self.get(message::FETCH_OBJECT, hash, |cache| {
            Self::object_or_blob_in(cache, hash).map(|(path, _)| path)
        })
    }

    /// Returns the path of a file that is named by an identifier instead of its hash.
    pub(crate) fn ari(&self, ari: &[u8]) -> Result<Path> {
        if ari.is_empty() || ari.len() > MAX_ARI_LEN {
            return Err(EINVAL);
        }
        let hash = Hash::of_bytes(ari);
        let mut data = KVec::with_capacity(2 + ari.len(), GFP_KERNEL)?;
        data.extend_from_slice(&(ari.len() as u16).to_le_bytes(), GFP_KERNEL)?;
        data.extend_from_slice(ari, GFP_KERNEL)?;
        self.get_with(message::FETCH_ARI, &data, &BStr::from_bytes(ari), |cache| {
            cache.aris().path(&hash)
        })
    }

    /// Returns what is known about an object, without getting it.
    pub(crate) fn stat(&self, hash: &Hash) -> Result<StatInfo> {
        let info = |size, is_blob| StatInfo {
            size,
            kind: if is_blob {
                RequestType::Blob
            } else {
                RequestType::Object
            },
        };
        match (Self::object_or_blob_in(self.cache(), hash), &self.remote) {
            (Err(e), Some(remote)) if e == ENOENT => self
                .status()
                .and_then(|()| remote.request(message::FETCH_STAT, hash.as_bytes(), hash))
                .map(|answer| info(answer.size, answer.is_blob)),
            (result, _) => result.map(|(path, is_blob)| info(path.size(), is_blob)),
        }
        .map_err(hide_details)
    }

    /// Tells the daemon about a new object.
    pub(crate) fn report_new(&self, hash: &Hash, kind: RequestType) {
        let Some(remote) = &self.remote else {
            return;
        };
        let kind = match kind {
            RequestType::Blob => message::NEW_BLOB,
            RequestType::Tree => message::NEW_TREE,
            RequestType::Object => message::NEW_OBJECT,
        };
        remote.report(kind, hash);
    }

    /// Tells the daemon that an object is used.
    pub(crate) fn report_use(&self, hash: &Hash) {
        if let Some(remote) = &self.remote {
            remote.report(message::NOTIFY_USE, hash);
        }
    }
}
