// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The entries of directories, in the order that Git has them in trees.

use crate::{
    hash::Hash,
    node::{
        Locked,
        Node, //
    },
    object::ObjectType,
    store::to_errno, //
};
use core::cmp::Ordering;
use kernel::{
    crypto::sha1::Sha1,
    prelude::*,
    rbtree::RBTree, //
};

/// The name of an entry.
///
/// Git sorts directories as if there was a slash after their name.
#[derive(PartialEq, Eq)]
pub(crate) struct Name {
    name: KVec<u8>,
    is_dir: bool,
}

impl Name {
    fn new(name: &[u8], kind: ObjectType) -> Result<Self> {
        let mut vec = KVec::with_capacity(name.len(), GFP_KERNEL)?;
        vec.extend_from_slice(name, GFP_KERNEL)?;
        Ok(Self {
            name: vec,
            is_dir: kind == ObjectType::DIR,
        })
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.name
    }

    /// Returns a byte of the name, including the slash.
    fn byte(&self, i: usize) -> Option<u8> {
        match self.name.get(i) {
            None if self.is_dir && i == self.name.len() => Some(b'/'),
            byte => byte.copied(),
        }
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Self) -> Ordering {
        let common = self.name.len().min(other.name.len());
        // At most two more bytes are needed, because there is no slash in a name.
        self.name[..common]
            .cmp(&other.name[..common])
            .then_with(|| self.byte(common).cmp(&other.byte(common)))
            .then_with(|| self.byte(common + 1).cmp(&other.byte(common + 1)))
    }
}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// An entry of a directory.
///
/// # Invariants
///
/// `node` is valid. The dentry has a reference to it, and is removed after the entry.
pub(crate) struct Child {
    node: *mut Node,
    /// Whether the tree that is being written has this. It is set before anything is written, so
    /// that it cannot change in between.
    pub(crate) in_tree: bool,
}

impl Child {
    pub(crate) fn node(&self) -> &Node {
        // SAFETY: By the type invariant this is valid.
        unsafe { &*self.node }
    }
}

/// The entries of a directory.
///
/// C code has a `struct rb_root` in its place.
#[repr(transparent)]
pub(crate) struct Index(RBTree<Name, Child>);

const _: () = assert!(size_of::<Index>() == size_of::<kernel::bindings::rb_root>());

impl Index {
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Name, &Child)> {
        self.0.iter()
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (&Name, &mut Child)> {
        self.0.iter_mut()
    }

    /// # Safety
    ///
    /// `node` must be valid until the entry is removed.
    unsafe fn add(&mut self, name: &[u8], node: *mut Node) -> Result {
        // SAFETY: The caller promises that `node` is valid.
        let name = Name::new(name, unsafe { (*node).kind() })?;
        if self.0.get(&name).is_some() {
            return Err(ESTALE);
        }
        // INVARIANT: The caller promises that `node` is valid.
        let child = Child {
            node,
            in_tree: false,
        };
        self.0.try_create_and_insert(name, child, GFP_KERNEL)?;
        Ok(())
    }

    fn remove(&mut self, name: &[u8], node: &Node) -> Result {
        let name = Name::new(name, node.kind())?;
        let child = self.0.remove(&name).ok_or(ESTALE)?;
        if child.node != node.as_ptr() {
            pr_err!("the entry of a directory was for another inode\n");
        }
        Ok(())
    }

    /// Hashes the names, but not what they refer to.
    pub(crate) fn hash_names(&self) -> Hash {
        let mut sha1 = Sha1::new();
        for (name, _) in self.iter() {
            sha1.update(name.as_bytes());
            sha1.update(b"\0");
        }
        Hash::from_digest(sha1.finish())
    }
}

// The rest is what the C code uses; `dir_index.h` declares it.

/// # Safety
///
/// The caller must hold the lock of `dir`, or be the only one that knows of it. `name` must be
/// valid for reads of `len` bytes. `node` must be valid until the entry is removed.
#[no_mangle]
unsafe extern "C" fn cas_dir_index_add(
    dir: *mut Node,
    name: *const u8,
    len: c_int,
    node: *mut Node,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe {
        let name = core::slice::from_raw_parts(name, len as usize);
        to_errno(Locked::borrow(&*dir).index_mut().add(name, node))
    }
}

/// # Safety
///
/// The caller must hold the lock of `dir`. `name` must be valid for reads of `len` bytes, and
/// `node` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_dir_index_remove(
    dir: *mut Node,
    name: *const u8,
    len: c_int,
    node: *mut Node,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe {
        let name = core::slice::from_raw_parts(name, len as usize);
        to_errno(Locked::borrow(&*dir).index_mut().remove(name, &*node))
    }
}

/// # Safety
///
/// Nothing else must use `dir` anymore.
#[no_mangle]
unsafe extern "C" fn cas_dir_index_free(dir: *mut Node) {
    // SAFETY: The caller promises this.
    unsafe { Locked::borrow(&*dir).index_mut().0 = RBTree::new() };
}

/// # Safety
///
/// The caller must hold the lock of `dir`, and `hash` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_dir_names_hash(dir: *mut Node, hash: *mut Hash) {
    // SAFETY: The caller promises this.
    unsafe { hash.write(Locked::borrow(&*dir).names_hash()) };
}
