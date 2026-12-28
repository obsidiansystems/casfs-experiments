// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Git object hashes.

use crate::stream::Reader;
use core::fmt::Write;
use kernel::{
    bindings,
    crypto::sha1::{
        self,
        Sha1, //
    },
    fs::File,
    page::PAGE_SIZE,
    prelude::*,
    str::Formatter, //
};

/// The length of a hash in hexadecimal.
const HEX_LEN: usize = 2 * sha1::DIGEST_SIZE;

/// `struct cas_hash`, the SHA-1 hash that names an object.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hash {
    bytes: [u8; sha1::DIGEST_SIZE],
}

impl Hash {
    pub(crate) const ZERO: Self = Self {
        bytes: [0; sha1::DIGEST_SIZE],
    };

    pub(crate) fn from_digest(bytes: [u8; sha1::DIGEST_SIZE]) -> Self {
        Self { bytes }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reads a hash that is stored as bytes.
    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        let mut hash = Self::ZERO;
        reader.read_exact(&mut hash.bytes)?;
        Ok(hash)
    }

    /// The hash of a blob without content.
    pub(crate) const EMPTY_FILE: Self = known(b"e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");

    /// Parses a hash from exactly [`HEX_LEN`] hexadecimal digits.
    const fn from_hex(hex: &[u8]) -> Option<Self> {
        if hex.len() != HEX_LEN {
            return None;
        }

        let mut bytes = [0; sha1::DIGEST_SIZE];
        let mut i = 0;
        // `for` is not available in `const fn`.
        while i < bytes.len() {
            let (Some(high), Some(low)) = (hex_digit(hex[2 * i]), hex_digit(hex[2 * i + 1])) else {
                return None;
            };
            bytes[i] = high << 4 | low;
            i += 1;
        }
        Some(Self { bytes })
    }

    fn to_hex(self) -> [u8; HEX_LEN] {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";

        let mut hex = [0; HEX_LEN];
        for (out, byte) in hex.chunks_exact_mut(2).zip(self.bytes) {
            out[0] = DIGITS[usize::from(byte >> 4)];
            out[1] = DIGITS[usize::from(byte & 0xf)];
        }
        hex
    }

    /// Hashes `data` as it is.
    fn of_bytes(data: &[u8]) -> Self {
        Self {
            bytes: sha1::digest(data),
        }
    }

    /// Hashes `data` as the content of a Git blob.
    fn of_blob(data: &[u8]) -> Self {
        let mut ctx = blob_hasher(data.len() as u64);
        ctx.update(data);
        Self {
            bytes: ctx.finish(),
        }
    }

    /// Hashes the content of `file`, and returns the hash with the number of bytes hashed.
    fn of_file(file: &File, is_blob: bool) -> Result<(Self, i64)> {
        // SAFETY: `file` is an open file, so its inode is valid.
        let len = unsafe { bindings::i_size_read((*file.as_ptr()).f_inode) };

        // SAFETY: `file` is an open file.
        let pos = unsafe { bindings::vfs_llseek(file.as_ptr(), 0, bindings::SEEK_SET as i32) };
        if pos < 0 {
            return Err(Error::from_errno(pos as i32));
        }

        let mut buf = KVec::from_elem(0u8, PAGE_SIZE, GFP_KERNEL)?;
        let mut ctx = if is_blob {
            blob_hasher(len as u64)
        } else {
            Sha1::new()
        };

        let mut offset = 0;
        while offset < len {
            let want = usize::try_from(len - offset).map_or(PAGE_SIZE, |n| n.min(PAGE_SIZE));
            // SAFETY: `file` is an open file, and `buf` is valid for writes of `want` bytes.
            let n = unsafe {
                bindings::kernel_read(file.as_ptr(), buf.as_mut_ptr().cast(), want, &mut offset)
            };
            match usize::try_from(n) {
                Ok(0) => return Err(EIO),
                Ok(n) => ctx.update(&buf[..n]),
                Err(_) => return Err(Error::from_errno(n as i32)),
            }
        }

        Ok((
            Self {
                bytes: ctx.finish(),
            },
            len,
        ))
    }
}

impl kernel::fmt::Display for Hash {
    fn fmt(&self, f: &mut kernel::fmt::Formatter<'_>) -> kernel::fmt::Result {
        for byte in self.bytes {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

const fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Starts hashing a Git blob with `len` bytes of content.
fn blob_hasher(len: u64) -> Sha1 {
    // This is enough for "blob ", up to 20 digits, and a zero byte, so writing it cannot fail.
    let mut header = [0; 32];
    let mut f = Formatter::new(&mut header);
    let _ = write!(f, "blob {len}\0");
    let header_len = f.bytes_written();

    let mut ctx = Sha1::new();
    ctx.update(&header[..header_len]);
    ctx
}

/// Parses a hash in a constant.
const fn known(hex: &[u8]) -> Hash {
    match Hash::from_hex(hex) {
        Some(hash) => hash,
        None => panic!("invalid hash"),
    }
}

// The rest is what the C code uses; `hash.h` declares it.

#[no_mangle]
static cas_zero_hash: Hash = Hash::ZERO;

#[no_mangle]
static cas_empty_file_hash: Hash = Hash::EMPTY_FILE;

#[no_mangle]
static cas_empty_dir_hash: Hash = known(b"4b825dc642cb6eb9a060e54bf8d69288fbee4904");

#[no_mangle]
static cas_empty_dir_content_len: c_int = b"tree 0\0".len() as c_int;

/// # Safety
///
/// `hex` must be valid for reads of `len` bytes, and `h` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_hash_from_hex(hex: *const u8, len: c_int, h: *mut Hash) -> c_int {
    if len as usize != HEX_LEN {
        return EINVAL.to_errno();
    }
    // SAFETY: The caller promises that `hex` is valid for reads of `len` bytes.
    let hex = unsafe { core::slice::from_raw_parts(hex, HEX_LEN) };
    let Some(hash) = Hash::from_hex(hex) else {
        return EINVAL.to_errno();
    };
    // SAFETY: The caller promises that `h` is valid for writes.
    unsafe { h.write(hash) };
    0
}

/// # Safety
///
/// `h` must be valid for reads, and `buf` for writes of `HEX_LEN + 1` bytes.
#[no_mangle]
unsafe extern "C" fn cas_hash_fill_hex(h: *const Hash, buf: *mut u8) {
    // SAFETY: The caller promises that `h` is valid for reads.
    let hex = unsafe { *h }.to_hex();
    // SAFETY: The caller promises that `buf` is valid for writes of `HEX_LEN + 1` bytes.
    unsafe {
        buf.cast::<[u8; HEX_LEN]>().write(hex);
        buf.add(HEX_LEN).write(0);
    }
}

/// # Safety
///
/// `buf` must be valid for reads of `len` bytes, and `h` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_hash_bytes(buf: *const u8, len: usize, h: *mut Hash) {
    // SAFETY: The caller promises that `buf` is valid for reads of `len` bytes.
    let data = unsafe { core::slice::from_raw_parts(buf, len) };
    // SAFETY: The caller promises that `h` is valid for writes.
    unsafe { h.write(Hash::of_bytes(data)) };
}

/// # Safety
///
/// `buf` must be valid for reads of `len` bytes, and `h` must be valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_hash_blob(buf: *const u8, len: usize, h: *mut Hash) {
    // SAFETY: The caller promises that `buf` is valid for reads of `len` bytes.
    let data = unsafe { core::slice::from_raw_parts(buf, len) };
    // SAFETY: The caller promises that `h` is valid for writes.
    unsafe { h.write(Hash::of_blob(data)) };
}

/// # Safety
///
/// `file` must be an open file whose position nothing else is using, and `h` and `size` must be
/// valid for writes.
#[no_mangle]
unsafe extern "C" fn cas_hash_file(
    file: *mut bindings::file,
    h: *mut Hash,
    size: *mut i64,
    is_blob: bool,
) -> c_int {
    // SAFETY: The caller promises that `file` is an open file.
    let file = unsafe { File::from_raw_file(file) };
    match Hash::of_file(file, is_blob) {
        Ok((hash, len)) => {
            // SAFETY: The caller promises that `h` and `size` are valid for writes.
            unsafe {
                h.write(hash);
                size.write(len);
            }
            0
        }
        Err(e) => e.to_errno(),
    }
}
