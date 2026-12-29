// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Directories.
//!
//! The entries of a directory are all in the dentry cache once it is loaded, which happens when
//! something looks into it. The index of the directory has them as well, in the order of Git.
//!
//! A change only counts up the dirtiness of the directory and those above it. The hashes are
//! computed when something asks for one, see [`snapshot`].

use crate::{
    deeptree::DeepTree,
    ffi,
    file::{
        InodeLock,
        Operations, //
    },
    hash::Hash,
    inode::{
        self,
        link_target,
        NewInode, //
    },
    node::{
        Locked,
        Node, //
    },
    object::ObjectType,
    store::to_errno,
    tree::{
        self,
        Tree, //
    },
    vfs::Dentry, //
};
use core::{
    mem::offset_of,
    ptr::null_mut, //
};
use kernel::{
    bindings,
    error::to_result,
    prelude::*,
    sync::rcu,
    task::Task, //
};

/// How often [`snapshot`] starts over because something changed in the meantime.
const MAX_PASSES: usize = 5000;

/// The size of a tree without entries.
const EMPTY_SIZE: i64 = b"tree 0\0".len() as i64;

/// Returns the inode of `dentry`.
///
/// # Safety
///
/// `dentry` must be a positive dentry of this file system, with a reference to it for `'a`.
unsafe fn node_of<'a>(dentry: *mut bindings::dentry) -> &'a Node {
    // SAFETY: The caller promises this.
    unsafe { Node::from_inode((*dentry).d_inode) }
}

/// Returns the name of `dentry`.
///
/// # Safety
///
/// `dentry` must be valid, and its name must not change for `'a`.
unsafe fn name_of<'a>(dentry: *mut bindings::dentry) -> &'a [u8] {
    // SAFETY: The caller promises this.
    unsafe {
        let name = &(*dentry).__bindgen_anon_1.d_name;
        let len = name.__bindgen_anon_1.__bindgen_anon_1.len;
        core::slice::from_raw_parts(name.name, len as usize)
    }
}

/// # Safety
///
/// `dentry` must be valid.
unsafe fn is_positive(dentry: *mut bindings::dentry) -> bool {
    // SAFETY: The caller promises this.
    unsafe { !(*dentry).d_inode.is_null() }
}

/// Returns whether an object can have an entry with this name.
fn is_valid_name(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..")
        && name.len() <= bindings::NAME_MAX as usize
        && !name.contains(&b'/')
}

/// Adds an entry that an object describes.
///
/// Fails with `ESTALE` if there is one with this name.
///
/// # Safety
///
/// `dentry` must be the dentry of `dir`.
unsafe fn add_entry(
    dir: &mut Locked<'_>,
    dentry: *mut bindings::dentry,
    name: &[u8],
    kind: ObjectType,
    hash: &Hash,
    size: i64,
) -> Result<Dentry> {
    if !is_valid_name(name) {
        pr_err!("invalid name in a tree\n");
        return Err(EINVAL);
    }
    // SAFETY: The caller promises that the dentry is valid. The entry is in the index for as long
    // as it is in the directory, which has a reference to the inode.
    unsafe {
        let child = NewInode::new((*dentry).d_sb, kind, hash, size, None)?;
        dir.add_entry(name, child.node())?;
        let new = bindings::d_alloc(dentry, &crate::vfs::qstr_in(dentry, name));
        if new.is_null() {
            dir.remove_entry(name, child.node())?;
            return Err(ENOMEM);
        }
        bindings::d_make_persistent(new, child.into_raw());
        // The directory has a reference of its own.
        Ok(Dentry::from_raw(new))
    }
}

/// Adds the entries of a directory, if this did not happen yet.
///
/// # Safety
///
/// `dentry` must be the dentry of `dir`.
pub(crate) unsafe fn load(dir: &mut Locked<'_>, dentry: *mut bindings::dentry) -> Result {
    if dir.is_loaded() {
        return Ok(());
    }

    let hash = dir.hash();
    let mut add_all = || {
        let mut tree = Tree::open(dir.provider(), &hash)?;
        let mut name = [0; bindings::NAME_MAX as usize + 1];
        for _ in 0..tree.entry_count() {
            let entry = tree.next_entry(&mut name)?;
            // SAFETY: The caller promises this.
            match unsafe { add_entry(dir, dentry, entry.name, entry.kind, &entry.hash, entry.size) }
            {
                Err(e) if e == ESTALE => {}
                result => drop(result?),
            }
        }
        dir.set_size(tree.len() as i64);
        dir.set_loaded(true);
        Ok(())
    };
    add_all().inspect_err(|e| {
        if *e != ERESTARTSYS && *e != EINTR {
            pr_err!("failed to load the directory {hash}: {e:?}\n");
        }
    })
}

/// Records that the directory of `dentry` changed.
///
/// # Safety
///
/// `dentry` must be a directory of this file system.
pub(crate) unsafe fn changed(mut dentry: *mut bindings::dentry) {
    // A directory can be moved at the same time, but what this gets to stays valid until the end.
    let _rcu = rcu::read_lock();
    loop {
        // SAFETY: The dentry is valid as explained above. Its inode is null if it is being freed.
        unsafe {
            let inode = (&raw const (*dentry).d_inode).read_volatile();
            if inode.is_null() {
                break;
            }
            let node = Node::from_inode(inode);
            node.add_dirtiness(1);
            let parent = (&raw const (*dentry).d_parent).read_volatile();
            if parent == dentry || node.is_excluded() {
                break;
            }
            dentry = parent;
        }
    }
}

/// Records that a file changed, in all of the directories that it is in.
pub(crate) fn file_changed(node: &Node) {
    if node.is_excluded() {
        return;
    }
    let inode = node.inode();
    // SAFETY: The inode is valid, and its lock protects the list of its dentries. They have
    // references to their parents.
    unsafe {
        let lock = &raw mut (*inode).i_lock;
        bindings::spin_lock(lock);
        let mut alias = (*inode).__bindgen_anon_2.i_dentry.first;
        while !alias.is_null() {
            let dentry: *mut bindings::dentry = alias
                .byte_sub(offset_of!(bindings::dentry, __bindgen_anon_2))
                .cast();
            changed((*dentry).d_parent);
            alias = (*alias).next;
        }
        bindings::spin_unlock(lock);
    }
}

fn is_dirty_dir(node: &Node) -> bool {
    node.kind().is_dir() && !node.is_excluded() && node.is_dirty()
}

/// Computes the hash of one directory. If one in it still has to be hashed, this does nothing.
fn hash_one(dentry: &Dentry) -> Result {
    // SAFETY: The dentry is that of a directory of this file system.
    let node = unsafe { node_of(dentry.as_ptr()) };
    // Files are hashed with this lock, see `file::snapshot()`.
    let _inode_lock = InodeLock::shared(node);
    // What changes after this makes it dirty again.
    let dirtiness = node.dirtiness();
    let mut dir = node.lock();
    // SAFETY: This is its dentry.
    unsafe { load(&mut dir, dentry.as_ptr()) }?;
    if dir
        .index()
        .iter()
        .any(|(_, child)| is_dirty_dir(child.node()))
    {
        return Ok(());
    }

    let old = dir.hash();
    let new = tree::store(&mut dir, &old)
        .inspect_err(|e| pr_err!("failed to store a directory: {e:?}\n"))?;
    if let Some(hash) = new {
        dir.set_hash(&hash, 0);
    }
    dir.add_dirtiness(-dirtiness);
    Ok(())
}

/// Computes the hashes of a directory and those below it, if they changed.
///
/// # Safety
///
/// `dentry` must be a directory of this file system. The caller must not hold its inode lock.
pub(crate) unsafe fn snapshot(dentry: *mut bindings::dentry) -> Result {
    // SAFETY: The caller promises this.
    let node = unsafe { node_of(dentry) };
    // The directories to hash, and whether those in them were added already.
    let mut stack = KVec::new();

    for _ in 0..MAX_PASSES {
        if !node.is_dirty() {
            return Ok(());
        }
        // SAFETY: The caller promises that this is valid and positive.
        stack.push((unsafe { Dentry::get(dentry) }, false), GFP_KERNEL)?;
        while let Some((dentry, visited)) = stack.pop() {
            // SAFETY: The current task is valid.
            if unsafe { bindings::fatal_signal_pending(Task::current_raw()) } != 0 {
                return Err(EINTR);
            }
            // SAFETY: Only directories of this file system are added.
            let node = unsafe { node_of(dentry.as_ptr()) };
            if !node.is_dirty() {
                continue;
            }
            if visited {
                hash_one(&dentry)?;
                continue;
            }
            stack.push((dentry, true), GFP_KERNEL)?;
            let dir = node.lock();
            for (_, child) in dir.index().iter() {
                if is_dirty_dir(child.node()) {
                    // SAFETY: The inode is valid. A directory has only one dentry.
                    let alias = unsafe { bindings::d_find_any_alias(child.node().inode()) };
                    if !alias.is_null() {
                        // SAFETY: The function took a reference, and the dentry has this inode.
                        stack.push((unsafe { Dentry::from_raw(alias) }, false), GFP_KERNEL)?;
                    }
                }
            }
        }
    }
    Err(EBUSY)
}

/// Makes a directory the one with this hash. It has to be empty, or not loaded.
///
/// # Safety
///
/// `dentry` must be a directory of this file system.
pub(crate) unsafe fn force_hash(dentry: *mut bindings::dentry, hash: &Hash) -> Result {
    // SAFETY: The caller promises this.
    let mut dir = unsafe { node_of(dentry) }.lock();
    if dir.is_dirty() {
        pr_warn_ratelimited!("cannot replace the content of a directory that was changed\n");
        return Err(EINVAL);
    }
    let old = dir.hash();
    if old == *hash {
        return Ok(());
    }
    if dir.is_loaded() && old != Hash::EMPTY_DIR {
        return Err(ENOTEMPTY);
    }
    dir.set_hash(hash, 0);
    dir.set_loaded(false);
    dir.touch();
    drop(dir);

    // SAFETY: The dentry is valid. The parent of the root is itself.
    unsafe {
        let parent = (*dentry).d_parent;
        if parent != dentry {
            changed(parent);
        }
    }
    Ok(())
}

/// Returns the directory `name` in `dir`.
fn find_dir(dir: &Dentry, name: &[u8]) -> Result<Dentry> {
    // SAFETY: The arguments are valid. If the function finds a dentry, it takes a reference.
    unsafe {
        let found = bindings::d_lookup(dir.as_ptr(), &crate::vfs::qstr_in(dir.as_ptr(), name));
        if found.is_null() {
            return Err(ESTALE);
        }
        if !is_positive(found) || !node_of(found).kind().is_dir() {
            bindings::dput(found);
            return Err(ENOTDIR);
        }
        Ok(Dentry::from_raw(found))
    }
}

/// Adds everything that a deep tree describes to a directory.
///
/// # Safety
///
/// `dentry` must be a directory of this file system.
pub(crate) unsafe fn set_deep_tree(dentry: *mut bindings::dentry, hash: &Hash) -> Result {
    // SAFETY: The caller promises this.
    let top = unsafe { node_of(dentry) };
    // Deep trees can refer to others.
    let mut trees = KVec::new();
    // SAFETY: The caller promises that this is valid and positive.
    trees.push((unsafe { Dentry::get(dentry) }, *hash), GFP_KERNEL)?;
    let mut name = KVec::from_elem(0, bindings::PATH_MAX as usize, GFP_KERNEL)?;

    while let Some((dentry, hash)) = trees.pop() {
        let mut tree = DeepTree::open(top.provider(), &hash)?;
        let entry = tree.next_entry(&mut name)?;
        // SAFETY: These are directories of this file system.
        unsafe { node_of(dentry.as_ptr()) }
            .lock()
            .set_hash(&entry.hash, 0);

        // The directories that are not complete, with how many entries there are to come. The
        // count of a directory includes itself, and what is in the directories in it.
        let mut stack = KVec::new();
        stack.push((dentry, entry.size.saturating_sub(1)), GFP_KERNEL)?;
        while let Some((dentry, left)) = stack.last_mut() {
            // SAFETY: These are directories of this file system.
            let node = unsafe { node_of(dentry.as_ptr()) };
            if *left == 0 {
                node.lock().set_loaded(true);
                stack.pop();
                continue;
            }

            let entry = tree.next_entry(&mut name)?;
            *left -= 1;
            let is_deep = entry.kind == ObjectType::DEEPTREE;
            let is_dir = is_deep || entry.kind == ObjectType::DIR;
            let (kind, hash, size) = match entry.kind {
                ObjectType::DEEPTREE => (ObjectType::DIR, Hash::EMPTY_DIR, 0),
                ObjectType::DIR => (ObjectType::DIR, entry.hash, 0),
                kind => (kind, entry.hash, entry.size as i64),
            };
            let mut dir = node.lock();
            // SAFETY: This is the dentry of the directory.
            let added =
                unsafe { add_entry(&mut dir, dentry.as_ptr(), entry.name, kind, &hash, size) };
            drop(dir);
            let child = match added {
                Err(e) if e == ESTALE && is_dir => find_dir(dentry, entry.name)?,
                Err(e) if e == ESTALE => continue,
                result => result?,
            };

            if is_deep {
                trees.push((child, entry.hash), GFP_KERNEL)?;
            } else if is_dir {
                let inside = entry.size.saturating_sub(1);
                *left = left.checked_sub(inside).ok_or(EINVAL)?;
                // SAFETY: This is a directory of this file system.
                unsafe { node_of(child.as_ptr()) }
                    .lock()
                    .set_hash(&entry.hash, 0);
                stack.push((child, inside), GFP_KERNEL)?;
            }
        }
    }
    top.touch();
    Ok(())
}

/// Puts a new inode in a directory. `record` runs while the directory is locked.
///
/// # Safety
///
/// `dentry` must be negative, and the caller must hold the inode lock of its parent, which must be
/// a directory of this file system.
unsafe fn create(dentry: *mut bindings::dentry, new: NewInode, record: impl FnOnce()) -> Result {
    // SAFETY: The caller promises this. The entry is in the index for as long as it is in the
    // directory, which has a reference to the inode.
    unsafe {
        let parent = (*dentry).d_parent;
        let mut dir = node_of(parent).lock();
        load(&mut dir, parent)?;
        dir.add_entry(name_of(dentry), new.node())?;
        bindings::d_make_persistent(dentry, new.into_raw());
        dir.touch();
        record();
    }
    Ok(())
}

/// Finishes an operation that makes something in a directory.
///
/// # Safety
///
/// As for [`create`], but `dentry` is positive if this worked.
unsafe fn created(dentry: *mut bindings::dentry, result: Result) -> Result {
    // SAFETY: The caller promises this.
    unsafe {
        match result {
            Ok(()) => changed((*dentry).d_parent),
            Err(_) => bindings::d_drop(dentry),
        }
    }
    result
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn create_file(
    _: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
) -> c_int {
    let kind = if mode & 0o100 != 0 {
        ObjectType::REG_EXEC
    } else {
        ObjectType::REG
    };
    // SAFETY: The VFS passes a negative dentry in a directory of this file system that is locked.
    unsafe {
        if let Err(e) = to_result(ffi::casfs_helper_check(Node::from_inode(dir).fs())) {
            return e.to_errno();
        }
        let mode = Some(u32::from(mode));
        let result = NewInode::new((*dir).i_sb, kind, &Hash::EMPTY_FILE, 0, mode).and_then(|new| {
            new.node().lock().set_loaded(true);
            create(dentry, new, || {})
        });
        to_errno(created(dentry, result))
    }
}

/// Makes a directory of any type.
///
/// # Safety
///
/// As for [`create`].
unsafe fn make_dir(dentry: *mut bindings::dentry, kind: ObjectType, mode: Option<u32>) -> Result {
    // SAFETY: The caller promises this.
    unsafe {
        let new = NewInode::new((*dentry).d_sb, kind, &Hash::EMPTY_DIR, EMPTY_SIZE, mode);
        let result = new.and_then(|new| {
            new.node().lock().set_loaded(true);
            create(dentry, new, || ffi::cas_tap_mkdir(dentry))
        });
        created(dentry, result)
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn mkdir(
    _: *const bindings::mnt_idmap,
    _: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
) -> *mut bindings::dentry {
    // SAFETY: The VFS passes a negative dentry in a directory of this file system that is locked.
    match unsafe { make_dir(dentry, ObjectType::DIR, Some(u32::from(mode))) } {
        Ok(()) => null_mut(),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn mknod(
    _: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
    device: bindings::dev_t,
) -> c_int {
    let kind = match u32::from(mode) & bindings::S_IFMT {
        bindings::S_IFIFO => Ok(ObjectType::FIFO),
        bindings::S_IFSOCK => Ok(ObjectType::SOCKET),
        _ => Err(EOPNOTSUPP),
    };
    // SAFETY: The VFS passes a negative dentry in a directory of this file system that is locked.
    unsafe {
        if let Err(e) = to_result(ffi::casfs_helper_check(Node::from_inode(dir).fs())) {
            return e.to_errno();
        }
        let result = kind
            .and_then(|kind| {
                if device == 0 {
                    Ok(kind)
                } else {
                    Err(EOPNOTSUPP)
                }
            })
            .and_then(|kind| {
                let mode = Some(u32::from(mode));
                NewInode::new((*dir).i_sb, kind, &Hash::ZERO, 0, mode)
            })
            .and_then(|new| create(dentry, new, || {}));
        if result.is_err() {
            bindings::d_drop(dentry);
        }
        // This is not part of the hash of the directory, so that did not change.
        to_errno(result)
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn symlink(
    _: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    target: *const c_char,
) -> c_int {
    // SAFETY: The VFS passes a negative dentry in a directory of this file system that is locked,
    // and a string.
    unsafe {
        let fs = Node::from_inode(dir);
        if let Err(e) = to_result(ffi::casfs_helper_check(fs.fs())) {
            return e.to_errno();
        }
        let make = || {
            let bytes = CStr::from_char_ptr(target).to_bytes();
            let hash = Hash::of_blob(bytes);
            fs.provider().put_blob(&hash, bytes)?;
            let size = bytes.len() as i64;
            let new = NewInode::new((*dir).i_sb, ObjectType::SYMLINK, &hash, size, None)?;
            new.node().lock().set_link(link_target(bytes)?);
            create(dentry, new, || ffi::cas_tap_symlink(dentry, target))
        };
        to_errno(created(dentry, make()))
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn link(
    source: *mut bindings::dentry,
    dir_inode: *mut bindings::inode,
    dentry: *mut bindings::dentry,
) -> c_int {
    // SAFETY: The VFS passes a file and a negative dentry in a directory of this file system. All
    // of them are locked.
    unsafe {
        let node = node_of(source);
        let parent = (*dentry).d_parent;
        let make = || {
            to_result(ffi::casfs_helper_check(node.fs()))?;
            // These are not part of any object.
            if node.kind() == ObjectType::CTRL {
                return Err(EPERM);
            }
            let mut dir = Node::from_inode(dir_inode).lock();
            load(&mut dir, parent)?;
            let name = name_of(dentry);
            dir.add_entry(name, node)?;
            if let Err(e) = to_result(bindings::simple_link(source, dir_inode, dentry)) {
                dir.remove_entry(name, node)?;
                return Err(e);
            }
            dir.touch();
            bindings::mark_inode_dirty(node.inode());
            ffi::cas_tap_link(source, dentry);
            drop(dir);
            changed(parent);
            Ok(())
        };
        to_errno(make())
    }
}

/// # Safety
///
/// `dentry` must be positive, and the caller must hold its inode lock and that of its parent.
unsafe fn remove(dentry: *mut bindings::dentry) -> Result {
    // SAFETY: The caller promises this.
    unsafe {
        let node = node_of(dentry);
        let parent = (*dentry).d_parent;
        if node.kind() == ObjectType::CTRL {
            return to_result(bindings::simple_rmdir((*parent).d_inode, dentry));
        }

        let mut dir = node_of(parent).lock();
        load(&mut dir, parent)?;
        dir.remove_entry(name_of(dentry), node)
            .inspect_err(|_| pr_err!("a file is not in the index of its directory\n"))?;
        unlinked(node);
        dir.touch();
        ffi::cas_tap_unlink(dentry);
        bindings::d_make_discardable(dentry);
        drop(dir);
        changed(parent);
        Ok(())
    }
}

/// Updates an inode that lost a name.
fn unlinked(node: &Node) {
    // SAFETY: The inode is valid, and had a link.
    unsafe {
        bindings::inode_set_ctime_current(node.inode());
        bindings::drop_nlink(node.inode());
        bindings::mark_inode_dirty(node.inode());
    }
}

/// Returns whether nothing would be lost if a file or directory was removed.
///
/// # Safety
///
/// `dentry` must be valid, and the caller must hold the inode lock if it is positive.
unsafe fn is_empty(dentry: *mut bindings::dentry) -> bool {
    // SAFETY: The caller promises this.
    unsafe {
        if is_positive(dentry) {
            let node = node_of(dentry);
            // There are no dentries for the entries of a directory that is not loaded.
            if matches!(node.kind(), ObjectType::DIR | ObjectType::COMMIT) && !node.is_loaded() {
                return node.hash() == Hash::EMPTY_DIR;
            }
        }
        bindings::simple_empty(dentry) != 0
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn unlink(_: *mut bindings::inode, dentry: *mut bindings::dentry) -> c_int {
    // SAFETY: The VFS passes a file of this file system, and holds the locks.
    to_errno(unsafe { remove(dentry) })
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn rmdir(_: *mut bindings::inode, dentry: *mut bindings::dentry) -> c_int {
    // SAFETY: The VFS passes a directory of this file system, and holds the locks.
    to_errno(unsafe {
        if is_empty(dentry) {
            remove(dentry)
        } else {
            Err(ENOTEMPTY)
        }
    })
}

/// The locks of the one or two directories that a file is moved between.
struct Both<'a> {
    first: Locked<'a>,
    second: Option<Locked<'a>>,
    is_old_second: bool,
}

impl<'a> Both<'a> {
    /// The order of the addresses keeps two of these from waiting for each other.
    fn lock(old: &'a Node, new: &'a Node) -> Self {
        let is_old_second = old.as_ptr() > new.as_ptr();
        let (first, second) = if is_old_second {
            (new, old)
        } else {
            (old, new)
        };
        Self {
            first: first.lock(),
            second: (first.as_ptr() != second.as_ptr()).then(|| second.lock_second()),
            is_old_second,
        }
    }

    fn get(&mut self, second: bool) -> &mut Locked<'a> {
        match &mut self.second {
            Some(node) if second => node,
            _ => &mut self.first,
        }
    }

    fn old_dir(&mut self) -> &mut Locked<'a> {
        self.get(self.is_old_second)
    }

    fn new_dir(&mut self) -> &mut Locked<'a> {
        self.get(!self.is_old_second)
    }
}

/// # Safety
///
/// `old` must be positive. Both must be in directories of this file system, and the caller must
/// hold all of the inode locks.
unsafe fn rename_locked(old: *mut bindings::dentry, new: *mut bindings::dentry) -> Result {
    // SAFETY: The caller promises this.
    unsafe {
        let (old_parent, new_parent) = ((*old).d_parent, (*new).d_parent);
        let mut dirs = Both::lock(node_of(old_parent), node_of(new_parent));
        load(dirs.old_dir(), old_parent)?;
        load(dirs.new_dir(), new_parent)?;
        ffi::cas_tap_rename(old, new);

        let node = node_of(old);
        let replaced = is_positive(new).then(|| node_of(new));
        dirs.old_dir().remove_entry(name_of(old), node)?;
        let add = |dir: &mut Locked<'_>| {
            if let Some(replaced) = replaced {
                dir.remove_entry(name_of(new), replaced)?;
            }
            dir.add_entry(name_of(new), node).inspect_err(|_| {
                if let Some(replaced) = replaced {
                    if dir.add_entry(name_of(new), replaced).is_err() {
                        pr_err!("lost an entry of a directory\n");
                    }
                }
            })
        };
        if let Err(e) = add(dirs.new_dir()) {
            if dirs.old_dir().add_entry(name_of(old), node).is_err() {
                pr_err!("lost an entry of a directory\n");
            }
            return Err(e);
        }

        dirs.old_dir().touch();
        dirs.new_dir().touch();
        bindings::inode_set_ctime_current(node.inode());
        bindings::mark_inode_dirty(node.inode());
        if let Some(replaced) = replaced {
            unlinked(replaced);
            bindings::d_make_discardable(new);
        }
        drop(dirs);

        changed(old_parent);
        if new_parent != old_parent {
            changed(new_parent);
        }
    }
    Ok(())
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn rename(
    _: *const bindings::mnt_idmap,
    _: *mut bindings::inode,
    old: *mut bindings::dentry,
    _: *mut bindings::inode,
    new: *mut bindings::dentry,
    flags: c_uint,
) -> c_int {
    if flags != 0 {
        return EINVAL.to_errno();
    }
    // SAFETY: The VFS passes a file and maybe one to replace, which are in directories of this
    // file system, and holds the locks.
    to_errno(unsafe {
        if is_empty(new) {
            rename_locked(old, new)
        } else {
            Err(ENOTEMPTY)
        }
    })
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn lookup(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    _: c_uint,
) -> *mut bindings::dentry {
    // SAFETY: The VFS passes a new dentry in a directory of this file system.
    unsafe {
        let name = &raw const (*dentry).__bindgen_anon_1.d_name;
        if name_of(dentry).len() > bindings::NAME_MAX as usize {
            return ENAMETOOLONG.to_ptr();
        }
        let parent = (*dentry).d_parent;
        let mut dir = Node::from_inode(dir).lock();
        if let Err(e) = load(&mut dir, parent) {
            return e.to_ptr();
        }
        // Loading the directory may have made one with this name.
        let found = bindings::d_lookup(parent, name);
        if found.is_null() {
            bindings::d_add(dentry, null_mut());
        }
        found
    }
}

pub(crate) static INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        lookup: Some(lookup),
        create: Some(create_file),
        link: Some(link),
        unlink: Some(unlink),
        symlink: Some(symlink),
        mkdir: Some(mkdir),
        rmdir: Some(rmdir),
        mknod: Some(mknod),
        rename: Some(rename),
        getattr: Some(inode::getattr),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// Loads the directory of an open file.
///
/// # Safety
///
/// `file` must be an open directory of this file system.
unsafe fn load_open<'a>(file: *mut bindings::file) -> Result<Locked<'a>> {
    // SAFETY: The caller promises this. The file has a reference to the dentry.
    unsafe {
        let dentry = bindings::file_dentry(file);
        let mut dir = node_of(dentry).lock();
        load(&mut dir, dentry)?;
        Ok(dir)
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn open(inode: *mut bindings::inode, file: *mut bindings::file) -> c_int {
    // SAFETY: The VFS passes a directory of this file system that is being opened.
    unsafe {
        match load_open(file) {
            Ok(dir) => drop(dir),
            Err(e) => return e.to_errno(),
        }
        bindings::dcache_dir_open(inode, file)
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn iterate(
    file: *mut bindings::file,
    context: *mut bindings::dir_context,
) -> c_int {
    // SAFETY: The VFS passes an open directory of this file system.
    unsafe {
        // It may have got another hash since it was opened.
        match load_open(file) {
            Ok(_dir) => ffi::cas_tap_readdir(file),
            Err(e) => return e.to_errno(),
        }
        let result = bindings::dcache_readdir(file, context);
        if result == 0 {
            bindings::file_accessed(file);
        }
        result
    }
}

pub(crate) static FILE_OPERATIONS: Operations<bindings::file_operations> =
    Operations::new(bindings::file_operations {
        read: Some(bindings::generic_read_dir),
        open: Some(open),
        iterate_shared: Some(iterate),
        llseek: Some(bindings::dcache_dir_lseek),
        fsync: Some(bindings::noop_fsync),
        release: Some(bindings::dcache_dir_close),
        unlocked_ioctl: Some(crate::dir_ioctl::ioctl),
        compat_ioctl: bindings::compat_ptr_ioctl,
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// Returns whether a file that did not exist in this directory may exist now.
fn can_appear_in(dir: &Node) -> bool {
    match dir.kind() {
        ObjectType::CTRL => false,
        ObjectType::GIT_OBJECT_DIR => true,
        _ => !dir.is_loaded(),
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn revalidate(
    _: *mut bindings::inode,
    _: *const bindings::qstr,
    dentry: *mut bindings::dentry,
    flags: c_uint,
) -> c_int {
    // SAFETY: The VFS passes a dentry of this file system. Without references, what this reads
    // stays valid because of RCU, but can change.
    unsafe {
        // What exists stays the same.
        if !(&raw const (*dentry).d_inode).read_volatile().is_null() {
            return 1;
        }
        if flags & ffi::casfs_helper_lookup_rcu != 0 {
            let parent = (&raw const (*dentry).d_parent).read_volatile();
            let dir = (&raw const (*parent).d_inode).read_volatile();
            if dir.is_null() || can_appear_in(Node::from_inode(dir)) {
                // Check again with a reference to the parent.
                return ECHILD.to_errno();
            }
            return 1;
        }
        let parent = Dentry::from_raw(bindings::dget_parent(dentry));
        c_int::from(!can_appear_in(node_of(parent.as_ptr())))
    }
}

#[no_mangle]
static casfs_dentry_operations: Operations<bindings::dentry_operations> =
    Operations::new(bindings::dentry_operations {
        d_revalidate: Some(revalidate),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

// The rest is what the C code uses for the directories with Git objects; `node.h` declares it. All
// of them have the requirements of the functions that they call.

/// # Safety
///
/// As for [`lookup`].
#[no_mangle]
unsafe extern "C" fn cas_lookup(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    flags: c_uint,
) -> *mut bindings::dentry {
    // SAFETY: The caller promises this.
    unsafe { lookup(dir, dentry, flags) }
}

/// # Safety
///
/// As for [`mkdir`].
#[no_mangle]
unsafe extern "C" fn cas_mkdir(
    idmap: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
) -> *mut bindings::dentry {
    // SAFETY: The caller promises this.
    unsafe { mkdir(idmap, dir, dentry, mode) }
}

/// # Safety
///
/// As for [`create`].
#[no_mangle]
unsafe extern "C" fn cas_mkdir_internal(
    _: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    kind: ObjectType,
    mode: bindings::umode_t,
) -> *mut bindings::dentry {
    let mode = (mode != 0).then_some(u32::from(mode));
    // SAFETY: The caller promises this.
    match unsafe { make_dir(dentry, kind, mode) } {
        Ok(()) => null_mut(),
        Err(e) => e.to_ptr(),
    }
}

/// # Safety
///
/// As for [`unlink`].
#[no_mangle]
unsafe extern "C" fn cas_unlink(dir: *mut bindings::inode, dentry: *mut bindings::dentry) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { unlink(dir, dentry) }
}

/// # Safety
///
/// As for [`rmdir`].
#[no_mangle]
unsafe extern "C" fn cas_rmdir(dir: *mut bindings::inode, dentry: *mut bindings::dentry) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { rmdir(dir, dentry) }
}

/// # Safety
///
/// As for [`rename`].
#[no_mangle]
unsafe extern "C" fn cas_rename(
    idmap: *const bindings::mnt_idmap,
    old_dir: *mut bindings::inode,
    old: *mut bindings::dentry,
    new_dir: *mut bindings::inode,
    new: *mut bindings::dentry,
    flags: c_uint,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { rename(idmap, old_dir, old, new_dir, new, flags) }
}

/// # Safety
///
/// As for [`create_file`].
#[no_mangle]
unsafe extern "C" fn cas_create(
    idmap: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { create_file(idmap, dir, dentry, mode) }
}

/// # Safety
///
/// As for [`mknod`].
#[no_mangle]
unsafe extern "C" fn cas_mknod(
    idmap: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
    device: bindings::dev_t,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { mknod(idmap, dir, dentry, mode, device) }
}

/// # Safety
///
/// As for [`symlink`].
#[no_mangle]
unsafe extern "C" fn cas_symlink(
    idmap: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    target: *const c_char,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { symlink(idmap, dir, dentry, target) }
}

/// # Safety
///
/// As for [`link`].
#[no_mangle]
unsafe extern "C" fn cas_link(
    source: *mut bindings::dentry,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { link(source, dir, dentry) }
}

/// Puts an inode in a directory whose lock is held. If this works, it takes over the reference.
///
/// # Safety
///
/// `dentry` must be negative and in `dir`, whose lock the caller must hold. `inode` must be a new
/// inode.
#[no_mangle]
unsafe extern "C" fn cas_dir_add_child(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    inode: *mut bindings::inode,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe {
        let mut dir = Locked::borrow(Node::from_inode(dir));
        let result = dir.add_entry(name_of(dentry), Node::from_inode(inode));
        if result.is_ok() {
            bindings::d_make_persistent(dentry, NewInode::from_raw(inode).into_raw());
            dir.touch();
        }
        to_errno(result)
    }
}
