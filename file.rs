// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Regular files.
//!
//! The content of a file is in another one, in the cache. As long as a file is not changed, that is
//! the object with its hash, which others use as well. To change it, it is copied to the scratch
//! directory first. It becomes an object when somebody asks for the hash.

use crate::{
    ffi::{
        self,
        RequestType, //
    },
    hash::Hash,
    node::{
        Backend,
        Locked,
        Node, //
    },
    object::ObjectType,
    provider::MAX_ARI_LEN,
    store::to_errno,
    vfs::{
        OwnedFile,
        Path, //
    },
};
use core::mem::MaybeUninit;
use kernel::{
    bindings,
    error::{
        from_err_ptr,
        to_result, //
    },
    page::PAGE_SIZE,
    prelude::*, //
};

/// `FMODE_WRITE`
const FMODE_WRITE: bindings::fmode_t = 0x2;

impl Locked<'_> {
    /// Makes sure that there is a file with the content.
    fn load(&mut self) -> Result {
        if self.backing().is_none() {
            let path = match (self.backend(), self.ari()) {
                (Backend::Ari, Some(ari)) => self.provider().ari(ari.to_bytes())?,
                (Backend::Object, _) => self.provider().object(&self.hash())?,
                _ => self.provider().blob(&self.hash())?,
            };
            self.set_backing(Some(path));
        }
        self.set_loaded(true);
        Ok(())
    }

    /// Makes sure that the content can be changed, and that the hash is not used anymore.
    fn make_writable(&mut self) -> Result {
        if self.is_dirty() {
            return Ok(());
        }
        self.load()?;

        // SAFETY: The inode is valid.
        let inode = unsafe { (*self.inode()).i_ino };
        let copy = self.blobs().create_for_inode(inode)?;
        if let Some(backing) = self.backing() {
            if let Err(e) = copy_all(&backing.open()?, &copy) {
                self.blobs().remove(&copy.dentry());
                return Err(e);
            }
        }
        self.set_backing(Some(copy.path()));
        self.set_changed();
        Ok(())
    }

    fn set_changed(&mut self) {
        self.set_dirtiness(1);
        // Now this has content of its own.
        if self.backend() == Backend::Ari {
            self.set_ari(None);
        }
        self.set_loaded(true);
    }

    /// Forgets the content, also if it was changed.
    fn reset(&mut self) {
        if self.is_dirty() {
            if let Some(backing) = self.backing() {
                self.blobs().remove(backing.dentry());
            }
        }
        self.set_backing(None);
        self.set_dirtiness(0);
    }

    /// Returns the file with the content, opened for what `file` is opened for.
    ///
    /// # Safety
    ///
    /// `file` must be an open file with this inode, for which [`cas_open`] was successful.
    unsafe fn real_file(&mut self, file: *mut bindings::file) -> Result<RealFile> {
        // SAFETY: The caller promises that this was set by `cas_open()`. It is only used with the
        // lock.
        let open = unsafe { &mut *(*file).private_data.cast::<OpenFile>() };
        if let (Some(real), true) = (&open.real, open.generation == self.generation()) {
            return Ok(real.get());
        }

        let backing = self.backing().ok_or(ENOENT)?;
        // SAFETY: The caller promises that this is an open file.
        let (mode, flags) = unsafe { ((*file).f_mode, (*file).f_flags) };
        let access = if mode & FMODE_WRITE != 0 {
            bindings::O_RDWR
        } else {
            bindings::O_RDONLY
        };
        let flags =
            access | bindings::O_LARGEFILE | (flags & (bindings::O_APPEND | bindings::O_NONBLOCK));
        // SAFETY: The arguments are valid.
        let real = from_err_ptr(unsafe {
            bindings::backing_file_open(
                file,
                flags as c_int,
                backing.as_ptr(),
                crate::vfs::current_cred(),
            )
        })?;
        // SAFETY: This is a new file.
        let real = RealFile(unsafe { OwnedFile::from_raw(real) });
        let result = real.get();
        open.real = Some(real);
        open.generation = self.generation();
        Ok(result)
    }
}

/// Copies the content of a file.
fn copy_all(from: &OwnedFile, to: &OwnedFile) -> Result {
    let mut buf = KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?;
    let mut read_pos = 0;
    let mut write_pos = 0;
    loop {
        // SAFETY: There is a current task.
        if unsafe { bindings::fatal_signal_pending(bindings::get_current()) } != 0 {
            return Err(EINTR);
        }
        match from.read(&mut buf, &mut read_pos)? {
            0 => return Ok(()),
            n => to.write_all(&buf[..n], &mut write_pos)?,
        }
    }
}

/// A file with the content of another one.
struct RealFile(OwnedFile);

impl RealFile {
    /// Takes another reference, so that this can be used without the lock.
    fn get(&self) -> Self {
        // SAFETY: The file is valid, and this takes a reference for the result.
        Self(unsafe { OwnedFile::from_raw(bindings::get_file(self.0.as_ptr())) })
    }

    fn as_ptr(&self) -> *mut bindings::file {
        self.0.as_ptr()
    }

    fn size(&self) -> i64 {
        self.0.size() as i64
    }
}

/// What a `struct file` has a pointer to.
struct OpenFile {
    /// This is opened when it is needed, and again when the content is in another file.
    real: Option<RealFile>,
    generation: u32,
}

/// # Safety
///
/// `file` must be an open file of this file system.
unsafe fn node_of<'a>(file: *const bindings::file) -> &'a Node {
    // SAFETY: The caller promises this. The file has a reference to the inode.
    unsafe { Node::from_inode((*file).f_inode) }
}

/// Returns a file to read from.
///
/// # Safety
///
/// As for [`Locked::real_file`].
unsafe fn to_read(file: *mut bindings::file) -> Result<RealFile> {
    // SAFETY: The caller promises this.
    unsafe {
        let mut node = node_of(file).lock();
        node.load()?;
        node.real_file(file)
    }
}

/// Returns a file to write to.
///
/// # Safety
///
/// As for [`Locked::real_file`].
unsafe fn to_write(file: *mut bindings::file) -> Result<RealFile> {
    // SAFETY: The caller promises this.
    unsafe {
        let node = node_of(file);
        node.provider().status()?;
        let mut node = node.lock();
        node.make_writable()?;
        node.real_file(file)
    }
}

/// Holds the inode lock, for reading or writing.
struct InodeLock {
    inode: *mut bindings::inode,
    shared: bool,
}

impl InodeLock {
    fn shared(node: &Node) -> Self {
        // SAFETY: The inode is valid.
        unsafe { bindings::inode_lock_shared(node.inode()) };
        Self {
            inode: node.inode(),
            shared: true,
        }
    }

    fn exclusive(node: &Node) -> Self {
        // SAFETY: The inode is valid.
        unsafe { bindings::inode_lock(node.inode()) };
        Self {
            inode: node.inode(),
            shared: false,
        }
    }
}

impl Drop for InodeLock {
    fn drop(&mut self) {
        // SAFETY: This has the lock.
        unsafe {
            if self.shared {
                bindings::inode_unlock_shared(self.inode);
            } else {
                bindings::inode_unlock(self.inode);
            }
        }
    }
}

/// Accesses the content with the credentials of the current task, like the file itself.
fn backing_ctx() -> bindings::backing_file_ctx {
    bindings::backing_file_ctx {
        cred: crate::vfs::current_cred(),
        accessed: None,
        end_write: None,
    }
}

fn to_ssize(result: Result<isize>) -> isize {
    result.unwrap_or_else(|e| e.to_errno() as isize)
}

/// # Safety
///
/// This and the other functions with this comment must be called by the VFS, for a file of this
/// file system.
#[no_mangle]
unsafe extern "C" fn cas_open(inode: *mut bindings::inode, file: *mut bindings::file) -> c_int {
    let open = || -> Result {
        // SAFETY: The VFS calls this with a file that is being opened.
        unsafe {
            let flags = (*file).f_flags;
            let read_only =
                flags & bindings::O_ACCMODE == bindings::O_RDONLY && flags & bindings::O_CREAT == 0;
            let open = KBox::new(
                OpenFile {
                    real: None,
                    generation: 0,
                },
                GFP_KERNEL,
            )?;

            let mut node = Node::from_inode(inode).lock();
            if flags & bindings::O_TRUNC != 0 {
                node.reset();
                node.set_content(&Hash::EMPTY_FILE, 0);
                node.touch();
            }
            node.load()?;

            (*file).private_data = KBox::into_raw(open).cast();
            if flags & bindings::O_APPEND != 0 {
                (*file).f_pos = node.size();
            }
            ffi::cas_tap_open(file, read_only);
            if !node.is_dirty() {
                node.provider().report_use(&node.hash());
            }
            Ok(())
        }
    };
    to_errno(open())
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_release(inode: *mut bindings::inode, file: *mut bindings::file) -> c_int {
    // SAFETY: The VFS calls this once for each file that was opened, when nothing uses it anymore.
    unsafe {
        let open = core::mem::replace(&mut (*file).private_data, core::ptr::null_mut());
        if !open.is_null() {
            drop(KBox::from_raw(open.cast::<OpenFile>()));
        }
        let node = Node::from_inode(inode);
        if !node.is_excluded() && node.is_dirty() {
            ffi::cas_dir_changed((*bindings::file_dentry(file)).d_parent);
        }
    }
    0
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_llseek(file: *mut bindings::file, offset: i64, whence: c_int) -> i64 {
    let seek = || -> Result<i64> {
        // SAFETY: The VFS calls this with an open file, and nothing else uses its position.
        unsafe {
            // These do not depend on the content.
            if offset == 0 {
                match whence as u32 {
                    bindings::SEEK_CUR => return Ok((*file).f_pos),
                    bindings::SEEK_SET => return Ok(bindings::vfs_setpos(file, 0, 0)),
                    _ => {}
                }
            }
            let mut node = node_of(file).lock();
            node.load()?;
            // The lock is also for the position of this file.
            let real = node.real_file(file)?;
            (*real.as_ptr()).f_pos = (*file).f_pos;
            let pos = bindings::vfs_llseek(real.as_ptr(), offset, whence);
            if pos >= 0 {
                (*file).f_pos = (*real.as_ptr()).f_pos;
            }
            Ok(pos)
        }
    };
    seek().unwrap_or_else(|e| i64::from(e.to_errno()))
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_read_iter(
    iocb: *mut bindings::kiocb,
    iter: *mut bindings::iov_iter,
) -> isize {
    let read = || -> Result<isize> {
        // SAFETY: The VFS calls this with an open file.
        unsafe {
            let file = (*iocb).ki_filp;
            let node = node_of(file);
            let _lock = InodeLock::shared(node);
            let real = to_read(file)?;
            if node.size() != real.size() {
                node.set_size(real.size());
            }
            bindings::file_accessed(file);
            Ok(bindings::backing_file_read_iter(
                real.as_ptr(),
                iter,
                iocb,
                (*iocb).ki_flags,
                &mut backing_ctx(),
            ))
        }
    };
    to_ssize(read())
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_write_iter(
    iocb: *mut bindings::kiocb,
    iter: *mut bindings::iov_iter,
) -> isize {
    let write = || -> Result<isize> {
        // SAFETY: The VFS calls this with a file that is open for writing.
        unsafe {
            let file = (*iocb).ki_filp;
            let node = node_of(file);
            let _lock = InodeLock::exclusive(node);
            let real = to_write(file)?;
            let n = bindings::backing_file_write_iter(
                real.as_ptr(),
                iter,
                iocb,
                (*iocb).ki_flags,
                &mut backing_ctx(),
            );
            if n > 0 {
                node.touch();
                node.set_size(real.size());
            }
            Ok(n)
        }
    };
    to_ssize(write())
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_splice_read(
    file: *mut bindings::file,
    pos: *mut i64,
    pipe: *mut bindings::pipe_inode_info,
    len: usize,
    flags: c_uint,
) -> isize {
    let splice = || -> Result<isize> {
        // SAFETY: The VFS calls this with an open file, and `pos` is valid.
        unsafe {
            let _lock = InodeLock::shared(node_of(file));
            let real = to_read(file)?;
            let mut iocb = kiocb(file, *pos);
            let n = bindings::backing_file_splice_read(
                real.as_ptr(),
                &mut iocb,
                pipe,
                len,
                flags,
                &mut backing_ctx(),
            );
            if n > 0 {
                *pos = iocb.ki_pos;
                bindings::file_accessed(file);
            }
            Ok(n)
        }
    };
    to_ssize(splice())
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_splice_write(
    pipe: *mut bindings::pipe_inode_info,
    file: *mut bindings::file,
    pos: *mut i64,
    len: usize,
    flags: c_uint,
) -> isize {
    let splice = || -> Result<isize> {
        // SAFETY: The VFS calls this with a file that is open for writing, and `pos` is valid.
        unsafe {
            let node = node_of(file);
            let _lock = InodeLock::exclusive(node);
            let real = to_write(file)?;
            let mut iocb = kiocb(file, *pos);
            let n = bindings::backing_file_splice_write(
                pipe,
                real.as_ptr(),
                &mut iocb,
                len,
                flags,
                &mut backing_ctx(),
            );
            if n > 0 {
                *pos = iocb.ki_pos;
                node.touch();
                node.set_size(real.size());
            }
            Ok(n)
        }
    };
    to_ssize(splice())
}

/// # Safety
///
/// `file` must be an open file.
unsafe fn kiocb(file: *mut bindings::file, pos: i64) -> bindings::kiocb {
    let mut iocb = MaybeUninit::uninit();
    // SAFETY: The function initializes all of it.
    let mut iocb = unsafe {
        bindings::init_sync_kiocb(iocb.as_mut_ptr(), file);
        iocb.assume_init()
    };
    iocb.ki_pos = pos;
    iocb
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_fsync(file: *mut bindings::file, _: i64, _: i64, data: c_int) -> c_int {
    // SAFETY: The VFS calls this with an open file.
    unsafe {
        match to_read(file) {
            Ok(real) => bindings::vfs_fsync(real.as_ptr(), data),
            Err(e) => e.to_errno(),
        }
    }
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_mmap(
    file: *mut bindings::file,
    vma: *mut bindings::vm_area_struct,
) -> c_int {
    // SAFETY: The VFS calls this with an open file, and with the lock for the memory.
    unsafe {
        let flags = (*vma).__bindgen_anon_2.vm_flags;
        // User space does not expect to be interrupted here.
        let mut signals = MaybeUninit::uninit();
        ffi::block_signals(signals.as_mut_ptr());
        // The file has to be writable for the first.
        let real = if flags & bindings::VM_SHARED != 0 {
            to_write(file)
        } else {
            to_read(file)
        };
        ffi::unblock_signals(signals.as_mut_ptr());
        match real {
            // The mapping gets its own reference.
            Ok(real) => bindings::backing_file_mmap(real.as_ptr(), vma, &mut backing_ctx()),
            Err(e) => e.to_errno(),
        }
    }
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_fallocate(
    file: *mut bindings::file,
    mode: c_int,
    offset: i64,
    len: i64,
) -> c_long {
    // SAFETY: The VFS calls this with a file that is open for writing.
    unsafe {
        let node = node_of(file);
        let _lock = InodeLock::exclusive(node);
        match to_write(file) {
            Ok(real) => {
                let ret = bindings::vfs_fallocate(real.as_ptr(), mode, offset, len);
                if ret == 0 {
                    node.set_size(real.size());
                    node.touch();
                }
                ret as c_long
            }
            Err(e) => e.to_errno() as c_long,
        }
    }
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_fadvise(
    file: *mut bindings::file,
    offset: i64,
    len: i64,
    advice: c_int,
) -> c_int {
    // SAFETY: The VFS calls this with an open file.
    unsafe {
        match to_read(file) {
            Ok(real) => bindings::vfs_fadvise(real.as_ptr(), offset, len, advice),
            Err(e) => e.to_errno(),
        }
    }
}

/// # Safety
///
/// See [`cas_open`].
#[no_mangle]
unsafe extern "C" fn cas_flush(file: *mut bindings::file, id: bindings::fl_owner_t) -> c_int {
    // SAFETY: The VFS calls this with an open file.
    unsafe {
        let real = {
            let _node = node_of(file).lock();
            let open = (*file).private_data.cast::<OpenFile>();
            if open.is_null() {
                return 0;
            }
            (*open).real.as_ref().map(RealFile::get)
        };
        let Some(real) = real else {
            return 0;
        };
        match (*(*real.as_ptr()).f_op).flush {
            Some(flush) => flush(real.as_ptr(), id),
            None => 0,
        }
    }
}

/// Changes the attributes, of files and other inodes.
///
/// # Safety
///
/// This must be called by the VFS.
#[no_mangle]
unsafe extern "C" fn cas_setattr(
    idmap: *const bindings::mnt_idmap,
    dentry: *mut bindings::dentry,
    attr: *mut bindings::iattr,
) -> c_int {
    let set = || -> Result {
        // SAFETY: The VFS calls this with valid arguments, and holds the inode lock.
        unsafe {
            let node = Node::from_inode((*dentry).d_inode);
            node.provider().status()?;
            to_result(bindings::setattr_prepare(idmap, dentry, attr))?;
            let valid = (*attr).ia_valid;

            // Other attributes are not part of the hash.
            let mut changed = false;
            if node.kind().is_file() {
                if valid & bindings::ATTR_SIZE != 0 {
                    set_file_size(node, (*attr).ia_size)?;
                    changed = true;
                }
                if valid & bindings::ATTR_MODE != 0 {
                    node.lock().set_kind(if (*attr).ia_mode & 0o100 != 0 {
                        ObjectType::REG_EXEC
                    } else {
                        ObjectType::REG
                    });
                    changed = true;
                }
            }
            bindings::setattr_copy(idmap, node.inode(), attr);
            bindings::mark_inode_dirty(node.inode());

            {
                let _node = node.lock();
                ffi::cas_tap_attr_change(dentry);
            }
            if changed && !node.is_excluded() {
                ffi::cas_dir_changed((*dentry).d_parent);
            }
            Ok(())
        }
    };
    to_errno(set())
}

fn set_file_size(node: &Node, size: i64) -> Result {
    let mut node = node.lock();
    if size == node.size() {
        return Ok(());
    }
    node.make_writable()?;
    let backing = node.backing().ok_or(ENOENT)?;
    // SAFETY: The path and the inode are valid.
    unsafe {
        to_result(bindings::vfs_truncate(backing.as_ptr(), size))?;
        bindings::truncate_setsize(node.inode(), size);
    }
    node.touch();
    Ok(())
}

/// The VFS and other C code only read these.
#[repr(transparent)]
struct Operations<T>(T);

// SAFETY: These are never changed.
unsafe impl<T> Sync for Operations<T> {}

#[no_mangle]
static cas_file_operations: Operations<bindings::file_operations> =
    Operations(bindings::file_operations {
        open: Some(cas_open),
        release: Some(cas_release),
        llseek: Some(cas_llseek),
        read_iter: Some(cas_read_iter),
        write_iter: Some(cas_write_iter),
        splice_read: Some(cas_splice_read),
        splice_write: Some(cas_splice_write),
        fsync: Some(cas_fsync),
        mmap: Some(cas_mmap),
        fallocate: Some(cas_fallocate),
        fadvise: Some(cas_fadvise),
        flush: Some(cas_flush),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

#[no_mangle]
static cas_file_inode_operations: Operations<bindings::inode_operations> =
    Operations(bindings::inode_operations {
        setattr: Some(cas_setattr),
        getattr: Some(ffi::cas_getattr),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// Makes a file the one with this hash, or with this identifier if there is one.
fn replace(node: &Node, hash: Option<&Hash>, ari: Option<&[u8]>, size: i64) -> Result<bool> {
    let mut node = node.lock();
    if node.is_dirty() {
        pr_warn_ratelimited!("cannot replace the content of a file that was changed\n");
        return Err(EINVAL);
    }
    if let Some(ari) = ari {
        if node.backend() == Backend::Ari && node.ari().is_some_and(|old| old.to_bytes() == ari) {
            return Ok(false);
        }
        let mut new = KVec::with_capacity(ari.len() + 1, GFP_KERNEL)?;
        new.extend_from_slice(ari, GFP_KERNEL)?;
        new.push(0, GFP_KERNEL)?;
        node.reset();
        node.set_ari(Some(new));
        node.set_size(size);
    } else if let Some(hash) = hash {
        if node.backend() == Backend::Blob && node.hash() == *hash {
            return Ok(false);
        }
        node.reset();
        node.set_content(hash, size);
    }
    node.set_loaded(false);
    node.touch();
    Ok(true)
}

/// Makes the content an object, if it was changed.
fn snapshot(node: &Node) -> Result {
    if node.backend() == Backend::Ari {
        return Err(EINVAL);
    }
    if !node.is_dirty() {
        return Ok(());
    }

    // This can run while the lock of the directory that the file is in is held, but `link()`,
    // `unlink()`, and `rename()` take that lock while the VFS holds the inode lock of the file.
    // This is not a deadlock, because they also hold the inode lock of the directory, and it is not
    // hashed without that. lockdep does not see this, so tell it apart from the inode locks that
    // the VFS takes.
    // SAFETY: The inode is valid.
    unsafe {
        bindings::inode_lock_nested(
            node.inode(),
            bindings::inode_i_mutex_lock_class_I_MUTEX_XATTR,
        )
    };
    let _lock = InodeLock {
        inode: node.inode(),
        shared: false,
    };
    let mut node = node.lock();
    if !node.is_dirty() {
        return Ok(());
    }

    let backing = node.backing().ok_or(ENOENT)?;
    // SAFETY: The inode and its mapping are valid.
    unsafe {
        let mapping = (*backing.dentry().inode()).i_mapping;
        if bindings::mapping_writably_mapped(mapping) {
            return Err(EBUSY);
        }
        to_result(bindings::filemap_write_and_wait_range(mapping, 0, i64::MAX))?;
    }
    let (hash, size) = Hash::of_file(&backing.open()?)?;
    node.blobs().put_file(&hash, backing.dentry())?;

    node.set_backing(None);
    node.set_dirtiness(0);
    node.set_content(&hash, size);
    node.provider().report_new(&hash, RequestType::BLOB);
    Ok(())
}

// The rest is what the C code uses; `node.h` declares it.

/// # Safety
///
/// `dentry` must be that of a regular file.
unsafe fn after_replacing(dentry: *mut bindings::dentry, result: Result<bool>) -> c_int {
    // SAFETY: The caller promises that this is valid.
    unsafe {
        let node = Node::from_inode((*dentry).d_inode);
        if matches!(result, Ok(true)) && !node.is_excluded() {
            ffi::cas_dir_changed((*dentry).d_parent);
        }
    }
    to_errno(result.map(drop))
}

/// # Safety
///
/// `dentry` must be that of a regular file, and `hash` must be valid.
#[no_mangle]
unsafe extern "C" fn cas_force_file_hash(
    dentry: *mut bindings::dentry,
    hash: *const Hash,
    size: u64,
) -> c_int {
    // SAFETY: The caller promises this.
    unsafe {
        let node = Node::from_inode((*dentry).d_inode);
        after_replacing(dentry, replace(node, Some(&*hash), None, size as i64))
    }
}

/// # Safety
///
/// `dentry` must be that of a regular file, and `ari` must be valid for reads of `len` bytes.
#[no_mangle]
unsafe extern "C" fn cas_force_file_ari(
    dentry: *mut bindings::dentry,
    ari: *const u8,
    len: c_int,
    size: u64,
) -> c_int {
    let len = match usize::try_from(len) {
        Ok(len) if (1..=MAX_ARI_LEN).contains(&len) => len,
        _ => return EINVAL.to_errno(),
    };
    // SAFETY: The caller promises this.
    unsafe {
        let node = Node::from_inode((*dentry).d_inode);
        let ari = core::slice::from_raw_parts(ari, len);
        after_replacing(dentry, replace(node, None, Some(ari), size as i64))
    }
}

/// # Safety
///
/// `node` must be a regular file that nothing else uses anymore.
#[no_mangle]
unsafe extern "C" fn cas_free_file(node: *mut Node) {
    // SAFETY: The caller promises this.
    let mut node = unsafe { (*node).lock() };
    node.reset();
    node.set_ari(None);
}

/// # Safety
///
/// `node` must be a regular file.
#[no_mangle]
unsafe extern "C" fn cas_file_snapshot(node: *mut Node) -> c_int {
    // SAFETY: The caller promises this.
    to_errno(snapshot(unsafe { &*node }))
}

/// Uses a file from the scratch directory as the content.
///
/// # Safety
///
/// `node` must be a regular file, and `path` must be a file in the scratch directory.
#[no_mangle]
unsafe extern "C" fn cas_file_scratch_setup_external(
    node: *mut Node,
    path: *const Path,
    size: i64,
) {
    // SAFETY: The caller promises this.
    let (mut node, path) = unsafe { ((*node).lock(), &*path) };
    node.set_backing(Some(path.get()));
    node.set_changed();
    node.set_size(size);
}

/// Returns whether the content of a file is in the cache or was changed.
///
/// # Safety
///
/// `node` must be a regular file, and the caller must hold its lock.
#[no_mangle]
unsafe extern "C" fn cas_file_has_content(node: *const Node) -> bool {
    // SAFETY: The caller promises this.
    unsafe { Locked::borrow(&*node).backing().is_some() }
}

/// # Safety
///
/// `node` must be a regular file, and `path` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_file_content_path(node: *mut Node, path: *mut bindings::path) -> c_int {
    // SAFETY: The caller promises this.
    unsafe {
        let content = (*node).lock().backing().map(Path::get);
        crate::store::write_path(content.ok_or(ENOENT), path)
    }
}
