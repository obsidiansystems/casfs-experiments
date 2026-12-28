// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Reading objects from a store and writing them to it, a piece at a time.

use crate::{
    ffi::{
        self,
        Store, //
    },
    hash::Hash, //
};
use core::ptr::{
    null_mut,
    NonNull, //
};
use kernel::{
    bindings,
    crypto::sha1::Sha1,
    error::{
        from_err_ptr,
        to_result, //
    },
    page::PAGE_SIZE,
    prelude::*,
    task::Task,
    zlib::{
        Deflate,
        Inflate, //
    },
};

/// A reference to a path.
///
/// # Invariants
///
/// This owns a reference to the path.
pub(crate) struct Path(bindings::path);

impl Path {
    /// # Safety
    ///
    /// The caller must own a reference to `path`, which it passes on.
    pub(crate) unsafe fn from_raw(path: bindings::path) -> Self {
        // INVARIANT: The caller promises this.
        Self(path)
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::path_put(&self.0) };
    }
}

/// An open file that nothing else uses.
///
/// # Invariants
///
/// This owns a reference to the file.
struct OwnedFile(NonNull<bindings::file>);

impl OwnedFile {
    fn open(path: &Path) -> Result<Self> {
        // SAFETY: `path` is valid, and the credentials of the current task can only be changed by
        // that task.
        let file = from_err_ptr(unsafe {
            bindings::dentry_open(
                &path.0,
                (bindings::O_RDONLY | bindings::O_LARGEFILE) as c_int,
                (*Task::current_raw()).cred,
            )
        })?;
        // INVARIANT: `dentry_open()` returned a new file.
        NonNull::new(file).map(Self).ok_or(EINVAL)
    }

    /// Creates a file in the scratch directory of `store`.
    fn create_scratch(store: &Store) -> Result<Self> {
        // SAFETY: `store` is valid.
        let file = from_err_ptr(unsafe {
            ffi::casfs_helper_create_scratch_file(core::ptr::from_ref(store).cast_mut())
        })?;
        // INVARIANT: This is a new file.
        NonNull::new(file).map(Self).ok_or(EINVAL)
    }

    fn size(&self) -> u64 {
        // SAFETY: The file is open, so its inode is valid.
        unsafe { bindings::i_size_read((*self.0.as_ptr()).f_inode) as u64 }
    }

    /// Reads up to `buf.len()` bytes at `pos`, and advances it. Returns 0 at the end of the file.
    fn read(&self, buf: &mut [u8], pos: &mut i64) -> Result<usize> {
        // SAFETY: The file is open, and `buf` is valid for writes of `buf.len()` bytes.
        let n = unsafe {
            bindings::kernel_read(self.0.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), pos)
        };
        usize::try_from(n).map_err(|_| Error::from_errno(n as c_int))
    }

    /// Writes all of `buf` at `pos`, and advances it.
    fn write_all(&self, mut buf: &[u8], pos: &mut i64) -> Result {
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
    fn close(self) -> Result {
        let file = core::mem::ManuallyDrop::new(self);
        // SAFETY: By the type invariant this owns a reference, which is not used after this.
        to_result(unsafe { bindings::filp_close(file.0.as_ptr(), null_mut()) })
    }
}

impl Drop for OwnedFile {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::filp_close(self.0.as_ptr(), null_mut()) };
    }
}

/// A page of memory with unread data in it.
struct Buffer {
    page: KVec<u8>,
    start: usize,
    end: usize,
}

impl Buffer {
    fn new() -> Result<Self> {
        Ok(Self {
            page: KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?,
            start: 0,
            end: 0,
        })
    }

    fn data(&self) -> &[u8] {
        &self.page[self.start..self.end]
    }

    /// Marks the first `n` bytes of the data as read.
    fn consume(&mut self, n: usize) {
        self.start += n;
    }

    /// Replaces the data with what `f` writes, which returns the length of that.
    fn refill(&mut self, f: impl FnOnce(&mut [u8]) -> Result<usize>) -> Result<usize> {
        self.start = 0;
        self.end = 0;
        self.end = f(&mut self.page)?;
        Ok(self.end)
    }
}

/// Reads an object.
pub(crate) struct Reader {
    file: OwnedFile,
    pos: i64,
    /// For a compressed file, the data from the file that is still compressed.
    inflate: Option<(Inflate, Buffer)>,
    data: Buffer,
}

impl Reader {
    pub(crate) fn open(path: &Path, compressed: bool) -> Result<Self> {
        Ok(Self {
            file: OwnedFile::open(path)?,
            pos: 0,
            inflate: if compressed {
                Some((Inflate::new()?, Buffer::new()?))
            } else {
                None
            },
            data: Buffer::new()?,
        })
    }

    /// Returns the size of the file.
    pub(crate) fn file_size(&self) -> u64 {
        self.file.size()
    }

    /// Gets more data. It is an error if there is none.
    fn fill(&mut self) -> Result {
        let Self {
            file,
            pos,
            inflate,
            data,
        } = self;

        let n = match inflate {
            None => data.refill(|page| file.read(page, pos))?,
            Some((inflate, input)) => data.refill(|page| loop {
                if input.data().is_empty() && input.refill(|page| file.read(page, pos))? == 0 {
                    return Ok(0);
                }
                let progress = inflate.run(input.data(), page)?;
                input.consume(progress.consumed);
                if progress.produced > 0 || progress.done {
                    return Ok(progress.produced);
                }
            })?,
        };
        if n == 0 {
            return Err(EIO);
        }
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8> {
        if self.data.data().is_empty() {
            self.fill()?;
        }
        let byte = self.data.data()[0];
        self.data.consume(1);
        Ok(byte)
    }

    /// Fills `out`.
    pub(crate) fn read_exact(&mut self, mut out: &mut [u8]) -> Result {
        while !out.is_empty() {
            if self.data.data().is_empty() {
                self.fill()?;
            }
            let n = out.len().min(self.data.data().len());
            let (now, later) = out.split_at_mut(n);
            now.copy_from_slice(&self.data.data()[..n]);
            self.data.consume(n);
            out = later;
        }
        Ok(())
    }

    /// Reads up to and including the byte `end`, which must come within `buf.len()` bytes.
    /// Returns what was before it.
    pub(crate) fn read_until<'a>(&mut self, end: u8, buf: &'a mut [u8]) -> Result<&'a [u8]> {
        for i in 0..buf.len() {
            buf[i] = self.read_byte()?;
            if buf[i] == end {
                return Ok(&buf[..i]);
            }
        }
        Err(EINVAL)
    }

    /// Reads a number in groups of seven bits, starting with the lowest.
    pub(crate) fn read_varint(&mut self) -> Result<u64> {
        let mut value = 0;
        for i in 0..8 {
            let byte = self.read_byte()?;
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(EINVAL)
    }

    /// Reads the header of an object of type `kind`. Returns the size of the object with its
    /// header.
    pub(crate) fn read_header(&mut self, kind: &[u8]) -> Result<u64> {
        let mut buf = [0; 32];
        if self.read_until(b' ', &mut buf)? != kind {
            return Err(EINVAL);
        }
        let size = self.read_until(b'\0', &mut buf)?;
        let header_len = kind.len() + 1 + size.len() + 1;
        parse(size, 10)?
            .checked_add(header_len as u64)
            .ok_or(EINVAL)
    }
}

/// Parses a number that consists only of digits.
pub(crate) fn parse(digits: &[u8], radix: u32) -> Result<u64> {
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(EINVAL);
    }
    let digits = core::str::from_utf8(digits).map_err(|_| EINVAL)?;
    u64::from_str_radix(digits, radix).map_err(|_| EINVAL)
}

/// A file in the scratch directory of a store. It is removed, unless it is moved into the store.
///
/// # Invariants
///
/// This owns a reference to `dentry`.
struct Scratch<'a> {
    store: &'a Store,
    dentry: NonNull<bindings::dentry>,
    moved: bool,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let dentry = self.dentry.as_ptr();
        if !self.moved {
            // SAFETY: `dentry` is in the scratch directory of `store`.
            unsafe {
                ffi::casfs_helper_remove_scratch(core::ptr::from_ref(self.store).cast_mut(), dentry)
            };
        }
        // SAFETY: By the type invariant this owns a reference.
        unsafe { bindings::dput(dentry) };
    }
}

/// Writes an object.
pub(crate) struct Writer<'a> {
    // The file has to be closed before it is removed, so this comes before `scratch`.
    file: OwnedFile,
    scratch: Scratch<'a>,
    pos: i64,
    /// For a compressed file, the memory to compress to.
    deflate: Option<(Deflate, KVec<u8>)>,
    sha1: Sha1,
    len: u64,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(store: &'a Store, compressed: bool) -> Result<Self> {
        let deflate = if compressed {
            Some((
                Deflate::new(Deflate::DEFAULT_LEVEL)?,
                KVec::from_elem(0, PAGE_SIZE, GFP_KERNEL)?,
            ))
        } else {
            None
        };

        let file = OwnedFile::create_scratch(store)?;
        // SAFETY: The file is open, so it has a dentry.
        let dentry = unsafe { ffi::casfs_helper_get_file_dentry(file.0.as_ptr()) };
        Ok(Self {
            file,
            // INVARIANT: The function above took a reference.
            scratch: Scratch {
                store,
                dentry: NonNull::new(dentry).ok_or(EINVAL)?,
                moved: false,
            },
            pos: 0,
            deflate,
            sha1: Sha1::new(),
            len: 0,
        })
    }

    pub(crate) fn write(&mut self, mut data: &[u8]) -> Result {
        self.sha1.update(data);
        self.len += data.len() as u64;

        let Some((deflate, out)) = &mut self.deflate else {
            return self.file.write_all(data, &mut self.pos);
        };
        while !data.is_empty() {
            let progress = deflate.run(data, out, false)?;
            self.file
                .write_all(&out[..progress.produced], &mut self.pos)?;
            data = &data[progress.consumed..];
        }
        Ok(())
    }

    /// Ends the object, which can then be moved into the store.
    pub(crate) fn finish(mut self) -> Result<Finished<'a>> {
        if let Some((deflate, out)) = &mut self.deflate {
            loop {
                let progress = deflate.run(&[], out, true)?;
                self.file
                    .write_all(&out[..progress.produced], &mut self.pos)?;
                if progress.done {
                    break;
                }
            }
        }
        self.file.close()?;
        Ok(Finished {
            scratch: self.scratch,
            hash: Hash::from_digest(self.sha1.finish()),
            len: self.len,
        })
    }
}

/// An object that was written completely, but is not in the store yet.
pub(crate) struct Finished<'a> {
    scratch: Scratch<'a>,
    /// The hash of the object, before compression.
    pub(crate) hash: Hash,
    /// The size of the object, before compression.
    pub(crate) len: u64,
}

impl Finished<'_> {
    /// Moves the object into the store, where its hash is its name.
    pub(crate) fn commit(mut self) -> Result {
        // SAFETY: The store and the dentry are valid.
        to_result(unsafe {
            ffi::cas_store_put_file(
                core::ptr::from_ref(self.scratch.store).cast_mut(),
                &self.hash,
                self.scratch.dentry.as_ptr(),
            )
        })?;
        self.scratch.moved = true;
        Ok(())
    }

    /// Moves the object into the store as the sizes of the entries of `tree`.
    pub(crate) fn commit_sizes_of(mut self, tree: &Hash) -> Result {
        // SAFETY: The store and the dentry are valid.
        to_result(unsafe {
            ffi::cas_store_put_meta_tree_file(
                core::ptr::from_ref(self.scratch.store).cast_mut(),
                tree,
                self.scratch.dentry.as_ptr(),
            )
        })?;
        self.scratch.moved = true;
        Ok(())
    }
}
