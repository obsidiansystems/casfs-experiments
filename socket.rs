// SPDX-License-Identifier: GPL-2.0

//! UNIX stream sockets.

use core::ptr::{
    null_mut,
    NonNull, //
};
use kernel::{
    bindings,
    error::to_result,
    prelude::*, //
};

/// A connected socket.
///
/// # Invariants
///
/// This owns the socket.
pub(crate) struct Socket(NonNull<bindings::socket>);

// SAFETY: Sockets can be used and released by any thread.
unsafe impl Send for Socket {}

// SAFETY: Sockets do their own locking.
unsafe impl Sync for Socket {}

impl Socket {
    /// Connects to the socket at `path`. If this is relative, it is looked up in the working
    /// directory of the current task. This does not wait for the other side to accept.
    pub(crate) fn connect(path: &[u8]) -> Result<Self> {
        let mut addr = bindings::sockaddr_un {
            sun_family: bindings::AF_UNIX as bindings::__kernel_sa_family_t,
            ..Default::default()
        };
        // There has to be a zero byte at the end.
        if path.len() >= addr.sun_path.len() {
            return Err(ENAMETOOLONG);
        }
        for (to, from) in addr.sun_path.iter_mut().zip(path) {
            *to = *from;
        }

        let mut socket = null_mut();
        // SAFETY: The arguments are valid. The namespace is that of the first process, but this
        // does not matter for a socket that has a path.
        to_result(unsafe {
            bindings::sock_create_kern(
                &raw mut bindings::init_net,
                bindings::AF_UNIX as c_int,
                bindings::sock_type_SOCK_STREAM as c_int,
                0,
                &mut socket,
            )
        })?;
        // INVARIANT: This is a new socket.
        let socket = Self(NonNull::new(socket).ok_or(EINVAL)?);

        // SAFETY: The arguments are valid.
        to_result(unsafe {
            bindings::kernel_connect(
                socket.0.as_ptr(),
                (&raw mut addr).cast(),
                size_of_val(&addr) as c_int,
                bindings::O_NONBLOCK as c_int,
            )
        })?;
        Ok(socket)
    }

    /// Sends a message. Fails with `EAGAIN` if there is no space for it.
    ///
    /// A message that is much smaller than the buffer is sent completely or not at all. If this
    /// does not hold, it is an error, because the other side cannot tell where the next one is.
    pub(crate) fn send(&self, data: &[u8]) -> Result {
        let mut msg = bindings::msghdr {
            msg_flags: bindings::MSG_DONTWAIT | bindings::MSG_NOSIGNAL,
            ..Default::default()
        };
        let mut vec = bindings::kvec {
            iov_base: data.as_ptr().cast_mut().cast(),
            iov_len: data.len(),
        };
        // SAFETY: The arguments are valid, and the data is only read.
        let n =
            unsafe { bindings::kernel_sendmsg(self.0.as_ptr(), &mut msg, &mut vec, 1, data.len()) };
        to_result(n)?;
        if n as usize == data.len() {
            Ok(())
        } else {
            Err(EIO)
        }
    }

    /// Waits for data. Returns 0 if there will not be any more.
    pub(crate) fn receive(&self, buf: &mut [u8]) -> Result<usize> {
        let mut msg = bindings::msghdr::default();
        let mut vec = bindings::kvec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        // SAFETY: The arguments are valid.
        let n = unsafe {
            bindings::kernel_recvmsg(self.0.as_ptr(), &mut msg, &mut vec, 1, buf.len(), 0)
        };
        to_result(n)?;
        Ok(n as usize)
    }

    /// Ends the connection. This wakes up whoever is waiting for data.
    pub(crate) fn shutdown(&self) {
        // SAFETY: By the type invariant the socket is valid.
        unsafe {
            bindings::kernel_sock_shutdown(self.0.as_ptr(), bindings::sock_shutdown_cmd_SHUT_RDWR)
        };
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns the socket.
        unsafe { bindings::sock_release(self.0.as_ptr()) };
    }
}
