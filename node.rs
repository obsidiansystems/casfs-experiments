// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Inodes.

use crate::{
    cache::Cache,
    hash::Hash,
    index::Index,
    mount::Mount,
    object::ObjectType,
    provider::Provider,
    store::Store,
    vfs::Path, //
};
use core::{
    mem::offset_of,
    ops::Deref, //
};
use kernel::{
    bindings,
    prelude::*,
    static_lock_class,
    types::Opaque, //
};

/// An inode with what this file system needs to know about it.
#[repr(C)]
struct Data {
    inode: bindings::inode,
    kind: ObjectType,
    lock: bindings::mutex,

    /// Protects both hashes, and the size with them.
    hash_lock: bindings::spinlock_t,
    hash: Hash,
    commit_hash: Hash,
    debug: bool,
    /// Not part of the hash of the directory.
    is_excluded: bool,
    is_loaded: bool,
    backend: u8,
    /// The number of changes in a directory or below since its hash was computed. The hash is
    /// valid if this is 0.
    dirtiness: bindings::atomic_t,

    /// The entries of a directory.
    index: Index,
    names_hash_valid: bool,
    names_hash: Hash,

    /// The file in the cache with the content of this one, or null if it was not needed yet. If
    /// this is dirty, it is in the scratch directory.
    backing: bindings::path,
    /// Changes with `backing`.
    generation: u32,
    /// The identifier of a file that does not have a hash, or null.
    ari: *const c_char,

    link: *mut c_char,
}

/// An inode.
///
/// Whoever has a reference to this has one to the inode, so it stays valid. Most members can only
/// be used with the lock, see [`Locked`]. Others change them behind this reference, so all of them
/// are only used with pointers.
#[repr(transparent)]
pub(crate) struct Node(Opaque<Data>);

/// Where the content comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    /// The blob with the hash.
    Blob,
    /// The object with the hash, as it is stored. This is for commits and trees in `.git/objects`.
    Object,
    /// There is only an identifier.
    Ari,
}

// The numbers of [`Backend`] that user space knows. There is one more for trees, which only
// directories have.
const BACKEND_BLOB: u8 = 0;
const BACKEND_TREE: u8 = 1;
const BACKEND_OBJECT: u8 = 2;
const BACKEND_ARI: u8 = 3;

impl Node {
    /// # Safety
    ///
    /// `inode` must be an inode of this file system, and there must be a reference to it for `'a`.
    pub(crate) unsafe fn from_inode<'a>(inode: *const bindings::inode) -> &'a Self {
        const { assert!(offset_of!(Data, inode) == 0) };
        // SAFETY: The caller promises that this is the first member of a `Data`.
        unsafe { &*inode.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut Self {
        core::ptr::from_ref(self).cast_mut()
    }

    fn data(&self) -> *mut Data {
        self.0.get()
    }

    pub(crate) fn inode(&self) -> *mut bindings::inode {
        // SAFETY: This only computes a pointer.
        unsafe { &raw mut (*self.data()).inode }
    }

    pub(crate) fn mount(&self) -> &Mount {
        // SAFETY: The file system stays mounted for as long as there are inodes.
        unsafe { Mount::of((*self.inode()).i_sb) }
    }

    pub(crate) fn provider(&self) -> &Provider {
        self.mount().provider()
    }

    pub(crate) fn blobs(&self) -> &Store {
        let cache: &Cache = self.provider().cache();
        cache.blobs()
    }

    pub(crate) fn kind(&self) -> ObjectType {
        // SAFETY: This is valid. It only changes between types of files, which makes no
        // difference for whoever does not have the lock.
        unsafe { (&raw const (*self.data()).kind).read_volatile() }
    }

    pub(crate) fn is_excluded(&self) -> bool {
        // SAFETY: This is valid, and can change at any time.
        unsafe { (&raw const (*self.data()).is_excluded).read_volatile() }
    }

    pub(crate) fn is_debug(&self) -> bool {
        // SAFETY: This is valid, and can change at any time.
        unsafe { (&raw const (*self.data()).debug).read_volatile() }
    }

    pub(crate) fn set_excluded(&self, excluded: bool) {
        // SAFETY: This is valid, and is read at any time.
        unsafe { (&raw mut (*self.data()).is_excluded).write_volatile(excluded) };
    }

    pub(crate) fn set_debug(&self, debug: bool) {
        // SAFETY: This is valid, and is read at any time.
        unsafe { (&raw mut (*self.data()).debug).write_volatile(debug) };
    }

    pub(crate) fn mode(&self) -> bindings::umode_t {
        // SAFETY: The inode is valid, and this can change at any time.
        unsafe { (&raw const (*self.inode()).i_mode).read_volatile() }
    }

    pub(crate) fn is_loaded(&self) -> bool {
        // SAFETY: This is valid, and can change at any time.
        unsafe { (&raw const (*self.data()).is_loaded).read_volatile() }
    }

    pub(crate) fn backend(&self) -> Backend {
        match self.raw_backend() {
            BACKEND_BLOB => Backend::Blob,
            BACKEND_ARI => Backend::Ari,
            _ => Backend::Object,
        }
    }

    /// Returns `backend` as it is, for user space.
    pub(crate) fn raw_backend(&self) -> u8 {
        // SAFETY: This is valid, and can change at any time.
        unsafe { (&raw const (*self.data()).backend).read_volatile() }
    }

    pub(crate) fn dirtiness(&self) -> i32 {
        // SAFETY: The counter is valid.
        unsafe { bindings::atomic_read(&raw const (*self.data()).dirtiness) }
    }

    pub(crate) fn add_dirtiness(&self, n: i32) {
        // SAFETY: The counter is valid.
        unsafe { bindings::atomic_add(n, &raw mut (*self.data()).dirtiness) };
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirtiness() != 0
    }

    pub(crate) fn size(&self) -> i64 {
        // SAFETY: The inode is valid.
        unsafe { bindings::i_size_read(self.inode()) }
    }

    pub(crate) fn set_size(&self, size: i64) {
        // SAFETY: The inode is valid.
        unsafe { bindings::i_size_write(self.inode(), size) };
    }

    /// Returns the hash, the hash of the commit if this is one, and the size.
    pub(crate) fn hashes(&self) -> (Hash, Hash, i64) {
        // SAFETY: The lock is valid, and it protects what is read.
        unsafe {
            let lock = &raw mut (*self.data()).hash_lock;
            bindings::spin_lock(lock);
            let result = (
                (&raw const (*self.data()).hash).read(),
                (&raw const (*self.data()).commit_hash).read(),
                self.size(),
            );
            bindings::spin_unlock(lock);
            result
        }
    }

    pub(crate) fn hash(&self) -> Hash {
        self.hashes().0
    }

    /// Marks memory for an inode as not initialized.
    ///
    /// # Safety
    ///
    /// `inode` must be memory for an inode of this file system that nothing else uses.
    pub(crate) unsafe fn set_unused(inode: *mut bindings::inode) {
        // SAFETY: The caller promises this.
        unsafe { (&raw mut (*inode.cast::<Data>()).kind).write(ObjectType::UNUSED) };
    }

    /// The size of the memory for an inode, which starts with a `struct inode`.
    pub(crate) const SIZE: usize = size_of::<Data>();

    /// Initializes everything but the inode itself.
    ///
    /// # Safety
    ///
    /// `inode` must be a new inode of this file system that nothing else uses.
    pub(crate) unsafe fn init(
        inode: *mut bindings::inode,
        kind: ObjectType,
        hash: &Hash,
        size: i64,
    ) {
        let is_internal = matches!(
            kind,
            ObjectType::GIT_OBJECTS_DIR | ObjectType::GIT_OBJECT_DIR | ObjectType::CTRL
        );
        let is_special = kind == ObjectType::FIFO || kind == ObjectType::SOCKET;
        let backend = match kind {
            ObjectType::COMMIT => BACKEND_OBJECT,
            kind if kind.is_dir() => BACKEND_TREE,
            _ => BACKEND_BLOB,
        };
        // SAFETY: The caller promises that nothing else uses this. What was there before was
        // freed, or is not initialized.
        unsafe {
            let data: *mut Data = inode.cast();
            (&raw mut (*data).kind).write(kind);
            (&raw mut (*data).hash).write(*hash);
            (&raw mut (*data).commit_hash).write(Hash::ZERO);
            (&raw mut (*data).debug).write(false);
            (&raw mut (*data).is_excluded).write(is_internal || is_special);
            (&raw mut (*data).is_loaded).write(is_internal);
            (&raw mut (*data).backend).write(backend);
            (&raw mut (*data).dirtiness).write(bindings::atomic_t { counter: 0 });
            (&raw mut (*data).index).write(Index::new());
            (&raw mut (*data).names_hash_valid).write(false);
            (&raw mut (*data).names_hash).write(Hash::ZERO);
            (&raw mut (*data).backing).write(bindings::path::default());
            (&raw mut (*data).generation).write(0);
            (&raw mut (*data).ari).write(core::ptr::null());
            (&raw mut (*data).link).write(core::ptr::null_mut());
            bindings::__spin_lock_init(
                &raw mut (*data).hash_lock,
                c"casfs_hash".as_char_ptr(),
                static_lock_class!().as_ptr(),
            );
            // The locks of files are taken while that of a directory is held.
            let (name, class) = if kind.is_dir() {
                (c"casfs_dir", static_lock_class!())
            } else {
                (c"casfs_file", static_lock_class!())
            };
            bindings::__mutex_init(&raw mut (*data).lock, name.as_char_ptr(), class.as_ptr());
            bindings::i_size_write(inode, size);
        }
    }

    pub(crate) fn set_commit_hash(&self, hash: &Hash) {
        // SAFETY: The lock is valid, and it protects what is written.
        unsafe {
            let lock = &raw mut (*self.data()).hash_lock;
            bindings::spin_lock(lock);
            (&raw mut (*self.data()).commit_hash).write(*hash);
            bindings::spin_unlock(lock);
        }
    }

    /// Changes the hash and the size.
    pub(crate) fn set_hash(&self, hash: &Hash, size: i64) {
        // SAFETY: The lock is valid, and it protects what is written.
        unsafe {
            let lock = &raw mut (*self.data()).hash_lock;
            bindings::spin_lock(lock);
            (&raw mut (*self.data()).hash).write(*hash);
            self.set_size(size);
            bindings::spin_unlock(lock);
        }
    }

    /// Sets the times of the last change to now.
    pub(crate) fn touch(&self) {
        // SAFETY: The inode is valid.
        unsafe {
            let now = bindings::current_time(self.inode());
            bindings::inode_set_mtime_to_ts(self.inode(), now);
            bindings::inode_set_ctime_to_ts(self.inode(), now);
            bindings::mark_inode_dirty(self.inode());
        }
    }

    pub(crate) fn lock(&self) -> Locked<'_> {
        // SAFETY: The lock is valid.
        unsafe { bindings::mutex_lock(&raw mut (*self.data()).lock) };
        // INVARIANT: The lock was just taken.
        Locked(self)
    }

    /// Takes the lock while that of another directory is held. The caller has to make sure that
    /// nothing takes both in the other order.
    pub(crate) fn lock_second(&self) -> Locked<'_> {
        // SAFETY: The lock is valid.
        unsafe {
            bindings::mutex_lock_nested(
                &raw mut (*self.data()).lock,
                bindings::SINGLE_DEPTH_NESTING,
            )
        };
        // INVARIANT: The lock was just taken.
        Locked(self)
    }
}

/// An inode whose lock is held.
///
/// # Invariants
///
/// This owns the lock.
pub(crate) struct Locked<'a>(&'a Node);

impl Deref for Locked<'_> {
    type Target = Node;

    fn deref(&self) -> &Node {
        self.0
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns the lock.
        unsafe { bindings::mutex_unlock(&raw mut (*self.0.data()).lock) };
    }
}

impl<'a> Locked<'a> {
    /// Returns the inode, for longer than this holds its lock.
    pub(crate) fn node(&self) -> &'a Node {
        self.0
    }

    pub(crate) fn index(&self) -> &Index {
        // SAFETY: By the type invariant nothing else changes this.
        unsafe { &(*self.0.data()).index }
    }

    pub(crate) fn index_mut(&mut self) -> &mut Index {
        // SAFETY: By the type invariant nothing else uses this.
        unsafe { &mut (*self.0.data()).index }
    }

    /// Adds an entry to the index of a directory.
    ///
    /// # Safety
    ///
    /// `child` must stay valid until the entry is removed.
    pub(crate) unsafe fn add_entry(&mut self, name: &[u8], child: &Node) -> Result {
        // SAFETY: The caller promises this.
        unsafe { self.index_mut().add(name, child.as_ptr()) }?;
        self.invalidate_names();
        Ok(())
    }

    /// Removes an entry from the index of a directory.
    pub(crate) fn remove_entry(&mut self, name: &[u8], child: &Node) -> Result {
        self.index_mut().remove(name, child)?;
        self.invalidate_names();
        Ok(())
    }

    fn invalidate_names(&mut self) {
        // SAFETY: By the type invariant nothing else uses this.
        unsafe { (*self.0.data()).names_hash_valid = false };
    }

    /// Returns the target of a link, or null if it was not needed yet.
    pub(crate) fn link(&self) -> *const c_char {
        // SAFETY: By the type invariant nothing else changes this.
        unsafe { (*self.0.data()).link }
    }

    /// Sets the target of a link that does not have one. It must end with a zero.
    pub(crate) fn set_link(&mut self, link: KVec<u8>) {
        self.set_size(link.len() as i64 - 1);
        // SAFETY: By the type invariant nothing else uses this. `free()` frees it.
        unsafe { (*self.0.data()).link = link.into_raw_parts().0.cast() };
        self.set_loaded(true);
    }

    /// Frees what a directory or link has. Nothing may use it after this.
    pub(crate) fn free(&mut self) {
        *self.index_mut() = Index::new();
        // SAFETY: By the type invariant nothing else uses the target, which was allocated with
        // `kmalloc()`.
        unsafe {
            bindings::kfree((*self.0.data()).link.cast());
            (*self.0.data()).link = core::ptr::null_mut();
        }
    }

    /// Returns the hash of the names of the entries.
    pub(crate) fn names_hash(&mut self) -> Hash {
        let node = self.0.data();
        // SAFETY: By the type invariant nothing else uses these.
        unsafe {
            if !(*node).names_hash_valid {
                (*node).names_hash = self.index().hash_names();
                (*node).names_hash_valid = true;
            }
            (*node).names_hash
        }
    }

    pub(crate) fn ari(&self) -> Option<&CStr> {
        // SAFETY: By the type invariant nothing else changes this, and it is null or a string.
        unsafe {
            let ari = (*self.0.data()).ari;
            if ari.is_null() {
                None
            } else {
                Some(CStr::from_char_ptr(ari))
            }
        }
    }

    /// Replaces the hash, or an identifier, with a hash.
    pub(crate) fn set_content(&mut self, hash: &Hash, size: i64) {
        self.set_ari(None);
        self.0.set_hash(hash, size);
    }

    /// Sets or removes the identifier.
    pub(crate) fn set_ari(&mut self, ari: Option<KVec<u8>>) {
        let node = self.0.data();
        let (ari, backend) = match ari {
            // `kfree()` only needs the pointer.
            Some(ari) => (ari.into_raw_parts().0.cast(), BACKEND_ARI),
            None => (core::ptr::null_mut(), BACKEND_BLOB),
        };
        // SAFETY: By the type invariant nothing else uses the identifier, and it was allocated with
        // `kmalloc()`. The other one is read at any time.
        unsafe {
            bindings::kfree((*node).ari.cast());
            (*node).ari = ari;
            (&raw mut (*node).backend).write_volatile(backend);
        }
    }

    /// Makes the content the object with the hash, as it is stored.
    pub(crate) fn set_object(&mut self) {
        // SAFETY: This is valid, and is read at any time.
        unsafe { (&raw mut (*self.0.data()).backend).write_volatile(BACKEND_OBJECT) };
    }

    pub(crate) fn set_kind(&mut self, kind: ObjectType) {
        // SAFETY: This is valid. Whoever reads it at the same time gets one of both.
        unsafe { (&raw mut (*self.0.data()).kind).write_volatile(kind) };
    }

    pub(crate) fn set_loaded(&mut self, loaded: bool) {
        // SAFETY: As above.
        unsafe { (&raw mut (*self.0.data()).is_loaded).write_volatile(loaded) };
    }

    pub(crate) fn set_dirtiness(&mut self, dirtiness: i32) {
        // SAFETY: The counter is valid.
        unsafe { bindings::atomic_set(&raw mut (*self.0.data()).dirtiness, dirtiness) };
    }

    pub(crate) fn backing(&self) -> Option<&Path> {
        // SAFETY: By the type invariant nothing else changes this. If it is not null, it is a path that
        // this has a reference to, and `Path` has the same representation.
        unsafe {
            if (*self.0.data()).backing.dentry.is_null() {
                None
            } else {
                Some(&*(&raw const (*self.0.data()).backing).cast())
            }
        }
    }

    /// Replaces the file with the content.
    pub(crate) fn set_backing(&mut self, path: Option<Path>) {
        let node = self.0.data();
        let new = path.map_or_else(bindings::path::default, Path::into_raw);
        // SAFETY: By the type invariant nothing else uses this.
        let old = unsafe {
            (*node).generation = (*node).generation.wrapping_add(1);
            core::mem::replace(&mut (*node).backing, new)
        };
        if !old.dentry.is_null() {
            // SAFETY: This had a reference to it.
            drop(unsafe { Path::from_raw(old) });
        }
    }

    pub(crate) fn generation(&self) -> u32 {
        // SAFETY: By the type invariant nothing else changes this.
        unsafe { (*self.0.data()).generation }
    }
}
