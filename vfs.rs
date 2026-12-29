// SPDX-License-Identifier: GPL-2.0

//! Files and directories of the file system that the cache is on.

use core::ptr::{
    null_mut,
    NonNull, //
};
use kernel::{
    bindings,
    error::{
        from_err_ptr,
        to_result, //
    },
    prelude::*,
    task::Task, //
};

/// Returns the credentials of the current task.
pub(crate) fn current_cred() -> *const bindings::cred {
    // SAFETY: The current task is valid, and only it can change its credentials.
    unsafe { (*Task::current_raw()).cred }
}

/// Runs `f` with credentials that allow it to change the directory `dir`.
///
/// The cache can belong to someone else than the user of the file system.
fn as_owner_of<T>(dir: &Dentry, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // SAFETY: There are no requirements.
    let cred = NonNull::new(unsafe { bindings::prepare_creds() }).ok_or(ENOMEM)?;
    // SAFETY: These are new credentials, and the inode is valid.
    if let Err(e) = to_result(unsafe { bindings::set_create_files_as(cred.as_ptr(), dir.inode()) })
    {
        // SAFETY: These credentials were not used.
        unsafe { bindings::abort_creds(cred.as_ptr()) };
        return Err(e);
    }

    // SAFETY: The credentials are valid until they are put below.
    let old = unsafe { bindings::override_creds(cred.as_ptr()) };
    let result = f();
    // SAFETY: These are the credentials from before, and nothing else uses the new ones.
    unsafe {
        bindings::revert_creds(old);
        bindings::put_cred(cred.as_ptr());
    }
    result
}

/// Makes a `struct qstr`. The caller must not use it for longer than `name`.
pub(crate) fn qstr(name: &[u8]) -> bindings::qstr {
    bindings::qstr {
        __bindgen_anon_1: bindings::qstr__bindgen_ty_1 {
            __bindgen_anon_1: bindings::qstr__bindgen_ty_1__bindgen_ty_1 {
                hash: 0,
                len: name.len() as u32,
            },
        },
        name: name.as_ptr(),
    }
}

/// Makes a `struct qstr` with the hash that names in the directory `dir` have. The caller must not
/// use it for longer than `name`.
///
/// # Safety
///
/// `dir` must be valid.
pub(crate) unsafe fn qstr_in(dir: *mut bindings::dentry, name: &[u8]) -> bindings::qstr {
    let mut result = qstr(name);
    // SAFETY: The name is valid, and the directory is only used as a number.
    result.__bindgen_anon_1.__bindgen_anon_1.hash =
        unsafe { bindings::full_name_hash(dir.cast(), name.as_ptr().cast(), name.len() as u32) };
    result
}

/// A reference to a dentry with an inode.
///
/// # Invariants
///
/// This owns a reference to the dentry, which is positive. It stays that way for as long as there
/// is a reference.
#[repr(transparent)]
pub(crate) struct Dentry(NonNull<bindings::dentry>);

// SAFETY: Dentries can be used and released by any thread.
unsafe impl Send for Dentry {}

// SAFETY: As above.
unsafe impl Sync for Dentry {}

impl Dentry {
    /// Takes another reference to `dentry`.
    ///
    /// # Safety
    ///
    /// `dentry` must be valid and positive.
    pub(crate) unsafe fn get(dentry: *mut bindings::dentry) -> Self {
        // SAFETY: The caller promises that `dentry` is valid.
        unsafe { bindings::dget(dentry) };
        // INVARIANT: The reference was just taken.
        // SAFETY: A valid pointer is not null.
        Self(unsafe { NonNull::new_unchecked(dentry) })
    }

    /// # Safety
    ///
    /// The caller must own a reference to `dentry`, which it passes on. It must be positive.
    pub(crate) unsafe fn from_raw(dentry: *mut bindings::dentry) -> Self {
        // INVARIANT: The caller promises this.
        // SAFETY: A valid pointer is not null.
        Self(unsafe { NonNull::new_unchecked(dentry) })
    }

    pub(crate) fn as_ptr(&self) -> *mut bindings::dentry {
        self.0.as_ptr()
    }

    pub(crate) fn inode(&self) -> *mut bindings::inode {
        // SAFETY: By the type invariant the dentry is valid.
        unsafe { (*self.as_ptr()).d_inode }
    }

    fn parent(&self) -> Self {
        // INVARIANT: The function takes a reference, and a parent is always positive.
        // SAFETY: By the type invariant the dentry is valid, so it has a parent.
        Self(unsafe { NonNull::new_unchecked(bindings::dget_parent(self.as_ptr())) })
    }
}

impl Drop for Dentry {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::dput(self.as_ptr()) };
    }
}

/// A child of a directory that can be created or removed, because the directory is locked.
///
/// # Invariants
///
/// This owns a reference to the dentry, and the lock of its parent.
struct Locked(*mut bindings::dentry);

impl Locked {
    /// # Safety
    ///
    /// `dentry` must be the result of a function whose name starts with `start_`.
    unsafe fn new(dentry: *mut bindings::dentry) -> Result<Self> {
        // INVARIANT: The caller promises this.
        from_err_ptr(dentry).map(Self)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns the reference and the lock.
        unsafe { bindings::end_dirop(self.0) };
    }
}

/// The types of files that the cache consists of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileType {
    Directory,
    Regular,
}

/// A reference to a file or directory that exists.
///
/// # Invariants
///
/// This owns a reference to the path, and its dentry is positive.
#[repr(transparent)]
pub(crate) struct Path(bindings::path);

// SAFETY: Paths can be used and released by any thread.
unsafe impl Send for Path {}

// SAFETY: As above.
unsafe impl Sync for Path {}

impl Path {
    /// # Safety
    ///
    /// The caller must own a reference to `path`, which it passes on. Its dentry must be positive.
    pub(crate) unsafe fn from_raw(path: bindings::path) -> Self {
        // INVARIANT: The caller promises this.
        Self(path)
    }

    /// Takes another reference.
    pub(crate) fn get(&self) -> Self {
        // SAFETY: By the type invariant the path is valid.
        unsafe { bindings::path_get(&self.0) };
        // INVARIANT: The reference was just taken.
        Self(self.0)
    }

    /// Passes on the reference to the caller.
    pub(crate) fn into_raw(self) -> bindings::path {
        core::mem::ManuallyDrop::new(self).0
    }

    pub(crate) fn as_ptr(&self) -> *const bindings::path {
        &self.0
    }

    /// Looks up a directory by its path.
    pub(crate) fn open_dir(name: &CStr) -> Result<Self> {
        let mut path = bindings::path::default();
        let flags = bindings::LOOKUP_FOLLOW | bindings::LOOKUP_DIRECTORY;
        // SAFETY: The arguments are valid.
        to_result(unsafe { bindings::kern_path(name.as_char_ptr(), flags, &mut path) })?;
        // INVARIANT: The function takes a reference, and fails for a file that does not exist.
        Ok(Self(path))
    }

    /// Returns the dentry. It is valid for as long as this is.
    pub(crate) fn dentry(&self) -> &Dentry {
        // SAFETY: By the type invariant this is a pointer to a positive dentry, and `Dentry` has
        // the same representation. There is a reference to it for as long as `self` exists, and
        // the result cannot be dropped.
        unsafe { &*core::ptr::from_ref(&self.0.dentry).cast() }
    }

    fn idmap(&self) -> *const bindings::mnt_idmap {
        // SAFETY: By the type invariant the mount is valid.
        unsafe { bindings::mnt_idmap(self.0.mnt) }
    }

    /// Returns the path of `dentry`, which has to be in the same mount as this.
    fn sibling(&self, dentry: Dentry) -> Self {
        let dentry = core::mem::ManuallyDrop::new(dentry).as_ptr();
        // SAFETY: By the type invariant the mount is valid.
        let mnt = unsafe { bindings::mntget(self.0.mnt) };
        // INVARIANT: The reference to the mount was just taken, the one to the dentry comes from
        // the argument.
        Self(bindings::path { mnt, dentry })
    }

    pub(crate) fn mode(&self) -> u32 {
        // SAFETY: By the type invariant there is an inode.
        u32::from(unsafe { (*self.dentry().inode()).i_mode })
    }

    pub(crate) fn size(&self) -> u64 {
        // SAFETY: By the type invariant there is an inode.
        unsafe { bindings::i_size_read(self.dentry().inode()) as u64 }
    }

    /// Looks up a child of this directory. Fails with `ENOENT` if it does not exist.
    pub(crate) fn child(&self, name: &[u8], kind: FileType) -> Result<Self> {
        let mut name = qstr(name);
        // SAFETY: The arguments are valid.
        let dentry = from_err_ptr(unsafe {
            bindings::lookup_one_positive_unlocked(self.idmap(), &mut name, self.0.dentry)
        })?;
        // INVARIANT: On success, this is a new reference to a positive dentry.
        // SAFETY: On success, the function does not return null.
        let child = self.sibling(Dentry(unsafe { NonNull::new_unchecked(dentry) }));

        match (kind, child.mode() & bindings::S_IFMT) {
            (FileType::Directory, bindings::S_IFDIR) | (FileType::Regular, bindings::S_IFREG) => {
                Ok(child)
            }
            (FileType::Directory, _) => Err(ENOTDIR),
            (FileType::Regular, _) => Err(EINVAL),
        }
    }

    /// Looks up a directory in this directory, and creates it if it does not exist.
    pub(crate) fn child_dir(&self, name: &[u8]) -> Result<Self> {
        match self.child(name, FileType::Directory) {
            Err(e) if e == ENOENT => {}
            result => return result,
        }

        let created = as_owner_of(self.dentry(), || {
            // SAFETY: The arguments are valid.
            let new = unsafe {
                Locked::new(bindings::start_creating(
                    self.idmap(),
                    self.0.dentry,
                    &mut qstr(name),
                ))
            }?;
            // `vfs_mkdir()` takes over the reference and the lock, and passes them on, maybe with
            // another dentry, unless it fails.
            let new = core::mem::ManuallyDrop::new(new);
            // SAFETY: The arguments are valid, and the directory is locked.
            drop(unsafe {
                Locked::new(bindings::vfs_mkdir(
                    self.idmap(),
                    self.dentry().inode(),
                    new.0,
                    0o755,
                    null_mut(),
                ))
            }?);
            Ok(())
        });
        match created {
            Err(e) if e != EEXIST => return Err(e),
            _ => {}
        }

        let child = self.child(name, FileType::Directory)?;
        if created.is_ok() {
            // Undo what the umask did.
            child.set_mode(bindings::S_IFDIR | 0o755, true)?;
        }
        Ok(child)
    }

    /// Removes an empty directory that is in this directory.
    pub(crate) fn remove_dir(&self, child: &Self) -> Result {
        // SAFETY: Both dentries are valid.
        let locked = unsafe {
            Locked::new(bindings::start_removing_dentry(
                self.0.dentry,
                child.0.dentry,
            ))
        }?;
        // SAFETY: The arguments are valid, and the directory is locked.
        to_result(unsafe {
            bindings::vfs_rmdir(self.idmap(), self.dentry().inode(), locked.0, null_mut())
        })
    }

    /// Looks up a file in this directory, and creates it if it does not exist.
    pub(crate) fn child_file(&self, name: &[u8]) -> Result<Self> {
        match self.child(name, FileType::Regular) {
            Err(e) if e == ENOENT => {}
            result => return result,
        }

        let created = as_owner_of(self.dentry(), || {
            // SAFETY: The arguments are valid.
            let new = unsafe {
                Locked::new(bindings::start_creating(
                    self.idmap(),
                    self.0.dentry,
                    &mut qstr(name),
                ))
            }?;
            // SAFETY: The arguments are valid, and the directory is locked.
            to_result(unsafe { bindings::vfs_create(self.idmap(), new.0, 0o644, null_mut()) })
        });
        match created {
            Err(e) if e != EEXIST => return Err(e),
            _ => {}
        }

        let child = self.child(name, FileType::Regular)?;
        if created.is_ok() {
            // Undo what the umask did.
            child.set_mode(bindings::S_IFREG | 0o644, true)?;
        }
        Ok(child)
    }

    /// Changes the mode. With `force`, this does not need the permission to do so.
    fn set_mode(&self, mode: u32, force: bool) -> Result {
        set_mode(self.idmap(), self.dentry(), mode, force)
    }

    /// Removes `file`, which is in a directory of the same mount as this.
    pub(crate) fn remove_file(&self, file: &Dentry) -> Result {
        let dir = file.parent();
        as_owner_of(&dir, || {
            // SAFETY: Both dentries are valid.
            let locked = unsafe {
                Locked::new(bindings::start_removing_dentry(dir.as_ptr(), file.as_ptr()))
            }?;
            // SAFETY: The arguments are valid, and the directory is locked.
            to_result(unsafe {
                bindings::vfs_unlink(self.idmap(), dir.inode(), locked.0, null_mut())
            })
        })
    }

    /// Makes `file` read-only and moves it into this directory. It has to be in the same mount.
    ///
    /// Fails with `EEXIST` if there is a file with this name.
    pub(crate) fn move_here(&self, file: &Dentry, name: &[u8]) -> Result {
        match self.child(name, FileType::Regular) {
            Err(e) if e == ENOENT => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(EEXIST),
        }

        // SAFETY: There is an inode.
        let mode = u32::from(unsafe { (*file.inode()).i_mode });
        set_mode(self.idmap(), file, mode & !0o222, false)
            .inspect_err(|e| pr_err!("failed to make a scratch file read-only: {e:?}\n"))?;

        let mut rename = bindings::renamedata {
            mnt_idmap: self.idmap(),
            new_parent: self.0.dentry,
            flags: bindings::RENAME_NOREPLACE,
            ..Default::default()
        };
        // SAFETY: The arguments are valid.
        to_result(unsafe {
            bindings::start_renaming_dentry(&mut rename, 0, file.as_ptr(), &mut qstr(name))
        })?;
        // SAFETY: The function above locked the directories and filled in the rest.
        let result = to_result(unsafe { bindings::vfs_rename(&mut rename) });
        // SAFETY: This belongs to the function above.
        unsafe { bindings::end_renaming(&mut rename) };
        result
    }

    /// Opens this file for reading.
    pub(crate) fn open(&self) -> Result<OwnedFile> {
        self.open_with(bindings::O_RDONLY)
    }

    /// Opens this file for writing, and removes what is in it.
    pub(crate) fn open_empty(&self) -> Result<OwnedFile> {
        let file = self.open_with(bindings::O_RDWR)?;
        // SAFETY: The path is valid.
        to_result(unsafe { bindings::vfs_truncate(&self.0, 0) })
            .inspect_err(|e| pr_err!("failed to truncate a scratch file: {e:?}\n"))?;
        Ok(file)
    }

    fn open_with(&self, flags: u32) -> Result<OwnedFile> {
        // SAFETY: The path and the credentials are valid.
        let file = from_err_ptr(unsafe {
            bindings::dentry_open(
                &self.0,
                (flags | bindings::O_LARGEFILE) as c_int,
                current_cred(),
            )
        })?;
        // INVARIANT: `dentry_open()` returned a new file.
        NonNull::new(file).map(OwnedFile).ok_or(EINVAL)
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::path_put(&self.0) };
    }
}

fn set_mode(idmap: *const bindings::mnt_idmap, file: &Dentry, mode: u32, force: bool) -> Result {
    let mut attr = bindings::iattr {
        ia_mode: mode as bindings::umode_t,
        ia_valid: bindings::ATTR_MODE | if force { bindings::ATTR_FORCE } else { 0 },
        ..Default::default()
    };
    // SAFETY: The arguments are valid, and the inode is locked during the change.
    unsafe {
        bindings::inode_lock(file.inode());
        let ret = bindings::notify_change(idmap, file.as_ptr(), &mut attr, null_mut());
        bindings::inode_unlock(file.inode());
        to_result(ret)
    }
}

/// An open file that nothing else uses.
///
/// # Invariants
///
/// This owns a reference to the file.
pub(crate) struct OwnedFile(NonNull<bindings::file>);

// SAFETY: Files can be used and released by any thread.
unsafe impl Send for OwnedFile {}

// SAFETY: As above. Positions are not shared, because every method takes one.
unsafe impl Sync for OwnedFile {}

impl OwnedFile {
    /// # Safety
    ///
    /// The caller must own a reference to `file`, which it passes on.
    pub(crate) unsafe fn from_raw(file: *mut bindings::file) -> Self {
        // INVARIANT: The caller promises this.
        // SAFETY: A valid pointer is not null.
        Self(unsafe { NonNull::new_unchecked(file) })
    }

    /// Passes on the reference to the caller.
    pub(crate) fn into_raw(self) -> *mut bindings::file {
        core::mem::ManuallyDrop::new(self).0.as_ptr()
    }

    pub(crate) fn as_ptr(&self) -> *mut bindings::file {
        self.0.as_ptr()
    }

    pub(crate) fn path(&self) -> Path {
        // SAFETY: The file is open, so it has a positive path. This takes a reference to it.
        unsafe {
            let path = &raw const (*self.0.as_ptr()).__bindgen_anon_1.f_path;
            bindings::path_get(path);
            Path::from_raw(*path)
        }
    }

    pub(crate) fn dentry(&self) -> Dentry {
        // SAFETY: The file is open, so it has a positive dentry.
        unsafe { Dentry::get(bindings::file_dentry(self.0.as_ptr())) }
    }

    pub(crate) fn size(&self) -> u64 {
        // SAFETY: The file is open, so its inode is valid.
        unsafe { bindings::i_size_read((*self.0.as_ptr()).f_inode) as u64 }
    }

    /// Reads up to `buf.len()` bytes at `pos`, and advances it. Returns 0 at the end of the file.
    pub(crate) fn read(&self, buf: &mut [u8], pos: &mut i64) -> Result<usize> {
        // SAFETY: The file is open, and `buf` is valid for writes of `buf.len()` bytes.
        let n = unsafe {
            bindings::kernel_read(self.0.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), pos)
        };
        usize::try_from(n).map_err(|_| Error::from_errno(n as c_int))
    }

    /// Reads all of the file.
    pub(crate) fn read_all(&self) -> Result<KVec<u8>> {
        let mut buf = KVec::from_elem(0, self.size() as usize, GFP_KERNEL)?;
        let mut pos = 0;
        let mut len = 0;
        while len < buf.len() {
            match self.read(&mut buf[len..], &mut pos)? {
                0 => return Err(EIO),
                n => len += n,
            }
        }
        Ok(buf)
    }

    /// Writes all of `buf` at `pos`, and advances it.
    pub(crate) fn write_all(&self, mut buf: &[u8], pos: &mut i64) -> Result {
        while !buf.is_empty() {
            // SAFETY: The file is open, and `buf` is valid for reads of `buf.len()` bytes.
            let n = unsafe {
                bindings::kernel_write(self.0.as_ptr(), buf.as_ptr().cast(), buf.len(), pos)
            };
            match usize::try_from(n) {
                Ok(0) => return Err(EIO),
                Ok(n) => buf = &buf[n..],
                Err(_) => return Err(Error::from_errno(n as c_int)),
            }
        }
        Ok(())
    }

    /// Closes the file. Unlike dropping it, this returns errors.
    pub(crate) fn close(self) -> Result {
        // SAFETY: By the type invariant this owns a reference, which is not used after this.
        to_result(unsafe { bindings::filp_close(self.into_raw(), null_mut()) })
    }
}

impl Drop for OwnedFile {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::filp_close(self.0.as_ptr(), null_mut()) };
    }
}
