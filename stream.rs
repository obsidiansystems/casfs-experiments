// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2024 Google LLC

//! Reading objects from a store and writing them to it, a piece at a time.

use crate::{
    hash::Hash,
    store::{
        Scratch,
        Store, //
    },
    vfs::{
        OwnedFile,
        Path, //
    }, //
};
use kernel::{
    crypto::sha1::Sha1,
    page::PAGE_SIZE,
    prelude::*,
    zlib::{
        Deflate,
        Inflate, //
    }, //
};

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
            file: path.open()?,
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

        let file = store.create()?;
        Ok(Self {
            scratch: Scratch::new(store, file.dentry()),
            file,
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
    pub(crate) fn commit(self) -> Result {
        self.scratch.commit(&self.hash)
    }

    /// Moves the object into the store as the sizes of the entries of `tree`.
    pub(crate) fn commit_sizes_of(self, tree: &Hash) -> Result {
        self.scratch.commit_sizes_of(tree)
    }
}
