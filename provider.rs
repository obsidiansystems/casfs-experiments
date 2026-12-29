// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Getting objects from the cache, or from the daemon if they are not there.

use crate::{
    cache::Cache,
    ffi::{
        RequestType,
        Sysfs, //
    },
    hash::Hash,
    remote::{
        message,
        Remote, //
    },
    store::{
        to_errno,
        write_path,
        Store, //
    },
    vfs::Path, //
};
use kernel::{
    bindings,
    prelude::*,
    str::BStr, //
};

/// `struct cas_provider`
pub(crate) struct Provider {
    cache: *const Cache,
    /// `None` if the mount only uses its cache.
    remote: Option<Remote>,
}

/// The longest identifier of a file that does not have a hash.
const MAX_ARI_LEN: usize = 4096;

/// `struct cas_stat_info`
#[repr(C)]
struct StatInfo {
    size: u64,
    mode: u32,
    kind: RequestType,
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
    fn cache(&self) -> &Cache {
        // SAFETY: The C code destroys the cache after this.
        unsafe { &*self.cache }
    }

    fn status(&self) -> Result {
        self.remote.as_ref().map_or(Ok(()), Remote::status)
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
            (Err(e), Some(remote)) if e == ENOENT => remote
                .status()
                .and_then(|()| remote.request(kind, data, target))
                .and_then(|_| lookup(self.cache())),
            (result, _) => result,
        };
        result.map_err(hide_details)
    }

    fn blob(&self, hash: &Hash) -> Result<Path> {
        self.get(message::FETCH_BLOB, hash, |cache| cache.blobs().path(hash))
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
    fn ari(&self, ari: &[u8]) -> Result<Path> {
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
    fn stat(&self, hash: &Hash) -> Result<StatInfo> {
        let info = |size, mode, is_blob| StatInfo {
            size,
            mode,
            kind: if is_blob {
                RequestType::BLOB
            } else {
                RequestType::OBJECT
            },
        };
        match (Self::object_or_blob_in(self.cache(), hash), &self.remote) {
            (Err(e), Some(remote)) if e == ENOENT => remote
                .status()
                .and_then(|()| remote.request(message::FETCH_STAT, hash.as_bytes(), hash))
                .map(|answer| info(answer.size, answer.mode, answer.is_blob)),
            (result, _) => result.map(|(path, is_blob)| info(path.size(), path.mode(), is_blob)),
        }
        .map_err(hide_details)
    }

    /// Tells the daemon about a new object.
    pub(crate) fn report_new(&self, hash: &Hash, kind: RequestType) {
        let Some(remote) = &self.remote else {
            return;
        };
        let kind = match kind {
            RequestType::BLOB => message::NEW_BLOB,
            RequestType::TREE => message::NEW_TREE,
            _ => message::NEW_OBJECT,
        };
        remote.report(kind, hash);
    }

    fn store(&self, kind: RequestType) -> Result<(&Store, u8)> {
        match kind {
            RequestType::BLOB => Ok((self.cache().blobs(), message::FETCH_BLOB)),
            RequestType::TREE => Ok((self.cache().objects(), message::FETCH_TREE)),
            RequestType::OBJECT => Ok((self.cache().objects(), message::FETCH_OBJECT)),
            _ => Err(EINVAL),
        }
    }
}

// The rest is what the C code uses; `provider.h` declares it.

/// # Safety
///
/// `cache` and `sysfs` must be valid for as long as the result. `socket` must be a valid string, or
/// null to only use the cache. `debugfs` must be a directory or null.
#[no_mangle]
unsafe extern "C" fn cas_provider_create(
    cache: *const Cache,
    sysfs: *mut Sysfs,
    socket: *const c_char,
    timeout_ms: c_int,
    debugfs: *mut bindings::dentry,
) -> *mut Provider {
    let provider = || -> Result<_> {
        let remote = if socket.is_null() {
            None
        } else {
            let timeout_ms = u32::try_from(timeout_ms).unwrap_or(0);
            // SAFETY: The caller promises this.
            Some(unsafe { Remote::new(CStr::from_char_ptr(socket), timeout_ms, sysfs, debugfs) }?)
        };
        Ok(KBox::new(Provider { cache, remote }, GFP_KERNEL)?)
    };
    match provider() {
        Ok(provider) => KBox::into_raw(provider),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// `provider` must come from `cas_provider_create()`, and must not be used after this.
#[no_mangle]
unsafe extern "C" fn cas_provider_destroy(provider: *mut Provider) {
    // SAFETY: The caller promises that `provider` comes from `KBox::into_raw()`.
    drop(unsafe { KBox::from_raw(provider) });
}

/// # Safety
///
/// `provider` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_provider_check(provider: *const Provider) -> c_int {
    // SAFETY: The caller promises that `provider` is valid.
    to_errno(unsafe { (*provider).status() })
}

/// # Safety
///
/// `provider` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_provider_queue_new_object(
    provider: *const Provider,
    hash: *const Hash,
    kind: RequestType,
) {
    // SAFETY: The caller promises that these are valid.
    unsafe { (*provider).report_new(&*hash, kind) };
}

/// # Safety
///
/// `provider` and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_provider_queue_notify_use(provider: *const Provider, hash: *const Hash) {
    // SAFETY: The caller promises that these are valid.
    let (provider, hash) = unsafe { (&*provider, &*hash) };
    if let Some(remote) = &provider.remote {
        remote.report(message::NOTIFY_USE, hash);
    }
}

/// # Safety
///
/// `provider` and `hash` must be valid, and `path` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_provider_get_blob_path(
    provider: *const Provider,
    hash: *const Hash,
    path: *mut bindings::path,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { write_path((*provider).blob(&*hash), path) }
}

/// # Safety
///
/// `provider` and `hash` must be valid, and `buf` and `size` must be valid for writes. The caller
/// has to free the buffer with `kfree()`.
#[no_mangle]
unsafe extern "C" fn cas_provider_get_blob_bytes(
    provider: *const Provider,
    hash: *const Hash,
    buf: *mut *mut u8,
    size: *mut isize,
) -> c_int {
    // SAFETY: The caller promises that these are valid.
    let data = unsafe { (*provider).blob(&*hash) }
        .and_then(|path| path.open())
        .and_then(|file| file.read_all())
        .map_err(hide_details);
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
/// `provider` and `hash` must be valid, and `size` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_provider_get_blob_size(
    provider: *const Provider,
    hash: *const Hash,
    size: *mut isize,
) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(unsafe {
        (*provider)
            .blob(&*hash)
            .map(|path| size.write(path.size() as isize))
    })
}

/// # Safety
///
/// `provider` and `hash` must be valid, and `path` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_provider_path(
    provider: *const Provider,
    kind: RequestType,
    hash: *const Hash,
    path: *mut bindings::path,
) -> c_int {
    // SAFETY: The caller promises that these are valid.
    let (provider, hash) = unsafe { (&*provider, &*hash) };
    let found = provider
        .store(kind)
        .and_then(|(store, message)| provider.get(message, hash, |_| store.path(hash)));
    // SAFETY: The caller promises that `path` is valid for writes.
    unsafe { write_path(found, path) }
}

/// # Safety
///
/// `provider` must be valid, `ari` must be a valid string or null, and `path` must be valid for
/// writes.
#[no_mangle]
unsafe extern "C" fn cas_provider_ari_path(
    provider: *const Provider,
    ari: *const c_char,
    path: *mut bindings::path,
) -> c_int {
    if ari.is_null() {
        return ENOENT.to_errno();
    }
    // SAFETY: The caller promises this.
    unsafe { write_path((*provider).ari(CStr::from_char_ptr(ari).to_bytes()), path) }
}

/// # Safety
///
/// `provider` and `hash` must be valid, and `stat` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_provider_query_stat(
    provider: *const Provider,
    hash: *const Hash,
    stat: *mut StatInfo,
) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(unsafe { (*provider).stat(&*hash).map(|info| stat.write(info)) })
}
