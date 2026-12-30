// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Creating and destroying inodes, and what those of all types have in common.

use crate::{
    dir,
    file::{
        self,
        Operations, //
    },
    git_dir,
    hash::Hash,
    mount::Mount,
    node::Node,
    object::ObjectType,
    tap::Access, //
};
use kernel::{
    bindings,
    prelude::*,
    sync::SetOnce, //
};

/// Allocates an inode, which nothing else uses before it is unlocked.
///
/// # Safety
///
/// `sb` must be the super block of a mount of this file system.
unsafe fn new_locked(sb: *mut bindings::super_block) -> Result<*mut bindings::inode> {
    // SAFETY: The caller promises this. The number is not used yet, so the inode is new.
    unsafe {
        let mount = Mount::of(sb);
        let inode = bindings::iget_locked(sb, mount.next_inode());
        if inode.is_null() {
            return Err(ENOMEM);
        }
        let now = bindings::inode_set_ctime_current(inode);
        bindings::inode_set_mtime_to_ts(inode, now);
        bindings::inode_set_atime_to_ts(inode, now);
        ((*inode).i_uid, (*inode).i_gid) = mount.owner();
        Ok(inode)
    }
}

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
        let inode = unsafe { new_locked(sb) }?;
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
                    git_dir::OBJECTS_INODE_OPERATIONS.as_ptr(),
                    dir::FILE_OPERATIONS.as_ptr(),
                ),
                ObjectType::GIT_OBJECT_DIR => (
                    git_dir::OBJECT_INODE_OPERATIONS.as_ptr(),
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

    /// Makes an inode that is not part of any object, with operations of its own.
    ///
    /// # Safety
    ///
    /// `sb` must be the super block of a mount of this file system. The operations must be valid
    /// for such an inode, and never change.
    pub(crate) unsafe fn control(
        sb: *mut bindings::super_block,
        mode: bindings::umode_t,
        inode_operations: *const bindings::inode_operations,
        file_operations: *const bindings::file_operations,
    ) -> Result<Self> {
        // SAFETY: The caller promises this. Nothing else uses the inode before it is unlocked.
        unsafe {
            let inode = new_locked(sb)?;
            Node::init(inode, ObjectType::CTRL, &Hash::ZERO, 0);
            bindings::set_nlink(inode, 1);
            (*inode).i_mode = mode;
            (*inode).i_op = inode_operations;
            (*inode).__bindgen_anon_3.i_fop = file_operations;
            bindings::unlock_new_inode(inode);
            // INVARIANT: This is the reference from above.
            Ok(Self(inode))
        }
    }

    pub(crate) fn node(&self) -> &Node {
        // SAFETY: By the type invariant this is valid.
        unsafe { Node::from_inode(self.0) }
    }

    /// Passes on the reference to the caller.
    pub(crate) fn into_raw(self) -> *mut bindings::inode {
        core::mem::ManuallyDrop::new(self).0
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
        let node = node.lock();
        bindings::generic_fillattr(idmap, request_mask, inode, stat);
        // Directories do not have a hash that would be of use here.
        if node.kind() != ObjectType::DIR {
            node.mount()
                .tap()
                .record_locked(Access::Stat, &node, dentry);
        }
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
    unsafe {
        node.mount()
            .tap()
            .record_locked(Access::ReadLink, &node, dentry)
    };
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

/// The memory that inodes are allocated from.
pub(crate) struct Cache(*mut bindings::kmem_cache);

// SAFETY: A `struct kmem_cache` can be used by any thread.
unsafe impl Send for Cache {}

// SAFETY: As above.
unsafe impl Sync for Cache {}

/// The pointer in the only [`Cache`]. It is valid for as long as there can be mounts.
static CACHE: SetOnce<usize> = SetOnce::new();

/// Returns the pointer in the only [`Cache`].
fn cache() -> *mut bindings::kmem_cache {
    core::ptr::with_exposed_provenance_mut(CACHE.copy().unwrap_or(0))
}

/// # Safety
///
/// `inode` must be new memory from the [`Cache`].
unsafe extern "C" fn init_once(inode: *mut c_void) {
    // SAFETY: The caller promises this, and an inode comes first.
    unsafe { bindings::inode_init_once(inode.cast()) };
}

impl Cache {
    /// This must only be called once.
    pub(crate) fn new() -> Result<Self> {
        let mut args = bindings::kmem_cache_args {
            ctor: Some(init_once),
            ..Default::default()
        };
        // SAFETY: The arguments are valid.
        let cache = unsafe {
            bindings::__kmem_cache_create_args(
                c"casfs_inode".as_char_ptr(),
                Node::SIZE as u32,
                &mut args,
                bindings::SLAB_RECLAIM_ACCOUNT | bindings::SLAB_ACCOUNT,
            )
        };
        if cache.is_null() {
            return Err(ENOMEM);
        }
        CACHE.populate(cache.expose_provenance());
        Ok(Self(cache))
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        // SAFETY: There are no mounts anymore. The VFS may still wait before it frees some inodes.
        unsafe {
            bindings::rcu_barrier();
            bindings::kmem_cache_destroy(self.0);
        }
    }
}

/// # Safety
///
/// This and the functions below must only be called by the VFS, for a super block or an inode of
/// this file system.
pub(crate) unsafe extern "C" fn alloc(sb: *mut bindings::super_block) -> *mut bindings::inode {
    // SAFETY: The VFS passes a valid super block, and the cache is valid.
    unsafe {
        let lru = &raw mut (*sb).s_inode_lru;
        let inode: *mut bindings::inode =
            bindings::kmem_cache_alloc_lru_noprof(cache(), lru, bindings::GFP_KERNEL).cast();
        if !inode.is_null() {
            // The VFS can still fail to initialize this.
            Node::set_unused(inode);
            Mount::of(sb).count_inodes(1);
        }
        inode
    }
}

/// # Safety
///
/// See [`alloc`].
pub(crate) unsafe extern "C" fn destroy(inode: *mut bindings::inode) {
    // SAFETY: The VFS passes an inode of this file system that nothing else uses anymore.
    let node = unsafe { Node::from_inode(inode) };
    let kind = node.kind();
    if kind != ObjectType::UNUSED {
        let mut node = node.lock();
        if kind.is_file() {
            file::free(&mut node);
        }
        node.free();
    }
    node.mount().count_inodes(-1);
}

/// # Safety
///
/// See [`alloc`]. The file system may not be mounted anymore.
pub(crate) unsafe extern "C" fn free(inode: *mut bindings::inode) {
    // SAFETY: The VFS passes memory from `alloc()` that nothing uses anymore.
    unsafe { bindings::kmem_cache_free(cache(), inode.cast()) };
}
