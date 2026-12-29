// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Creating and destroying inodes, and what those of all types have in common.

use crate::{
    dir,
    ffi,
    file::{
        self,
        Operations, //
    },
    hash::Hash,
    node::Node,
    object::ObjectType, //
};
use kernel::{
    bindings,
    prelude::*, //
};

/// An inode that is not in a directory yet.
///
/// # Invariants
///
/// This owns a reference to the inode, which has all that its type needs.
pub(crate) struct NewInode(*mut bindings::inode);

impl NewInode {
    /// Makes an inode. Without a mode, it gets the one that is usual for its type.
    ///
    /// # Safety
    ///
    /// `sb` must be the super block of a mount of this file system.
    pub(crate) unsafe fn new(
        sb: *mut bindings::super_block,
        kind: ObjectType,
        hash: &Hash,
        size: i64,
        permissions: Option<u32>,
    ) -> Result<Self> {
        let (file_type, default) = match kind {
            ObjectType::REG => (bindings::S_IFREG, 0o644),
            ObjectType::REG_EXEC => (bindings::S_IFREG, 0o755),
            ObjectType::DIR
            | ObjectType::COMMIT
            | ObjectType::GIT_OBJECTS_DIR
            | ObjectType::GIT_OBJECT_DIR => (bindings::S_IFDIR, 0o755),
            ObjectType::SYMLINK => (bindings::S_IFLNK, 0o777),
            ObjectType::FIFO => (bindings::S_IFIFO, 0o640),
            ObjectType::SOCKET => (bindings::S_IFSOCK, 0o750),
            _ => return Err(EINVAL),
        };
        let mode = (file_type | permissions.unwrap_or(default) & !bindings::S_IFMT) as u16;

        // SAFETY: The caller promises that `sb` is valid.
        let inode = unsafe { ffi::cas_new_inode_locked(sb) };
        if inode.is_null() {
            return Err(ENOMEM);
        }
        // SAFETY: This is a new inode of this file system that nothing else uses before it is
        // unlocked. The operations are never changed.
        unsafe {
            if kind == ObjectType::COMMIT {
                // FIXME: Commits (submodules) are only empty directories.
                Node::init(inode, kind, &Hash::EMPTY_DIR, 0);
                (*Node::from_inode(inode)).set_commit_hash(hash);
            } else {
                Node::init(inode, kind, hash, size);
            }
            bindings::set_nlink(inode, 1);
            (*inode).i_mode = mode;

            let (inode_ops, file_ops) = match kind {
                ObjectType::REG | ObjectType::REG_EXEC => (
                    file::INODE_OPERATIONS.as_ptr(),
                    file::FILE_OPERATIONS.as_ptr(),
                ),
                ObjectType::DIR | ObjectType::COMMIT => (
                    dir::INODE_OPERATIONS.as_ptr(),
                    dir::FILE_OPERATIONS.as_ptr(),
                ),
                ObjectType::GIT_OBJECTS_DIR => (
                    &raw const ffi::gitfs_objects_dir_inode_operations,
                    dir::FILE_OPERATIONS.as_ptr(),
                ),
                ObjectType::GIT_OBJECT_DIR => (
                    &raw const ffi::gitfs_object_dir_inode_operations,
                    dir::FILE_OPERATIONS.as_ptr(),
                ),
                ObjectType::SYMLINK => (
                    SYMLINK_INODE_OPERATIONS.as_ptr(),
                    (*inode).__bindgen_anon_3.i_fop,
                ),
                _ => {
                    bindings::init_special_inode(inode, mode, 0);
                    ((*inode).i_op, (*inode).__bindgen_anon_3.i_fop)
                }
            };
            (*inode).i_op = inode_ops;
            (*inode).__bindgen_anon_3.i_fop = file_ops;
            bindings::unlock_new_inode(inode);
        }
        // INVARIANT: This is the reference from above.
        Ok(Self(inode))
    }

    pub(crate) fn node(&self) -> &Node {
        // SAFETY: By the type invariant this is valid.
        unsafe { Node::from_inode(self.0) }
    }

    /// Passes on the reference to the caller.
    pub(crate) fn into_raw(self) -> *mut bindings::inode {
        core::mem::ManuallyDrop::new(self).0
    }

    /// # Safety
    ///
    /// The caller must own a reference to `inode`, which it passes on.
    pub(crate) unsafe fn from_raw(inode: *mut bindings::inode) -> Self {
        // INVARIANT: The caller promises this.
        Self(inode)
    }
}

impl Drop for NewInode {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::iput(self.0) };
    }
}

/// # Safety
///
/// This must only be called by the VFS.
pub(crate) unsafe extern "C" fn getattr(
    idmap: *const bindings::mnt_idmap,
    path: *const bindings::path,
    stat: *mut bindings::kstat,
    request_mask: u32,
    _: c_uint,
) -> c_int {
    // SAFETY: The VFS passes valid pointers, with an inode of this file system.
    unsafe {
        let dentry = (*path).dentry;
        let inode = (*dentry).d_inode;
        let node = Node::from_inode(inode);
        // This keeps the size from changing before the access is recorded.
        let _lock = node.lock();
        bindings::generic_fillattr(idmap, request_mask, inode, stat);
        ffi::cas_tap_getattr(dentry);
        (*stat).blksize = (*(*inode).i_sb).s_blocksize as u32;
        (*stat).blocks = ((*stat).size as u64).div_ceil(512);
    }
    0
}

/// Returns the target of a link as the VFS needs it, which ends with a zero.
pub(crate) fn link_target(target: &[u8]) -> Result<KVec<u8>> {
    let target = target.split(|c| *c == 0).next().unwrap_or(target);
    if target.len() >= bindings::PATH_MAX as usize {
        return Err(ENAMETOOLONG);
    }
    let mut link = KVec::with_capacity(target.len() + 1, GFP_KERNEL)?;
    link.extend_from_slice(target, GFP_KERNEL)?;
    link.push(0, GFP_KERNEL)?;
    Ok(link)
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn get_link(
    dentry: *mut bindings::dentry,
    inode: *mut bindings::inode,
    _: *mut bindings::delayed_call,
) -> *const c_char {
    // Recording this needs the dentry, so it cannot be done while walking a path without
    // references. The VFS tries again with them.
    if dentry.is_null() {
        return ECHILD.to_ptr();
    }
    // SAFETY: The VFS passes a link of this file system, with its dentry.
    let node = unsafe { Node::from_inode(inode) };
    let mut node = node.lock();
    let result = if node.link().is_null() {
        node.provider()
            .blob_bytes(&node.hash())
            .and_then(|target| link_target(&target))
            .map(|link| node.set_link(link))
    } else {
        Ok(())
    };
    // SAFETY: The dentry is that of the link, which is locked.
    unsafe { ffi::cas_tap_symlink_read(dentry) };
    match result {
        // This stays until the inode is destroyed.
        Ok(()) => node.link(),
        Err(e) => e.to_ptr(),
    }
}

static SYMLINK_INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        get_link: Some(get_link),
        getattr: Some(getattr),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

// The rest is what the C code uses; `node.h` declares it.

/// # Safety
///
/// `sb` must be the super block of a mount of this file system, and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_new_node(
    sb: *mut bindings::super_block,
    kind: ObjectType,
    hash: *const Hash,
    size: u64,
    mode: bindings::umode_t,
) -> *mut bindings::inode {
    let mode = (mode != 0).then_some(u32::from(mode));
    // SAFETY: The caller promises this.
    match unsafe { NewInode::new(sb, kind, &*hash, size as i64, mode) } {
        Ok(inode) => inode.into_raw(),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// This must only be called by the VFS.
#[no_mangle]
unsafe extern "C" fn cas_destroy_inode(inode: *mut bindings::inode) {
    // SAFETY: The VFS passes an inode of this file system that nothing else uses anymore.
    let node = unsafe { Node::from_inode(inode) };
    let kind = node.kind();
    // The others do not have this memory initialized.
    if kind == ObjectType::CTRL {
        return;
    }
    let mut node = node.lock();
    if kind.is_file() {
        file::free(&mut node);
    }
    node.free();
}

/// # Safety
///
/// This must only be called by the VFS.
#[no_mangle]
unsafe extern "C" fn cas_getattr(
    idmap: *const bindings::mnt_idmap,
    path: *const bindings::path,
    stat: *mut bindings::kstat,
    request_mask: u32,
    flags: c_uint,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { getattr(idmap, path, stat, request_mask, flags) }
}
