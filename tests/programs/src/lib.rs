// SPDX-License-Identifier: GPL-2.0

//! What the test programs share: the system calls that `std` does not have.

use std::ffi::{CStr, CString};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

extern "C" {
    fn strerrorname_np(errno: libc::c_int) -> *const libc::c_char;
}

/// Converts what a system call returned.
pub fn result(ret: impl Into<i64>) -> io::Result<usize> {
    usize::try_from(ret.into()).map_err(|_| io::Error::last_os_error())
}

pub fn c_string(text: &str) -> CString {
    CString::new(text).expect("no NUL in a path")
}

pub fn getxattr(path: &str, name: &str, value: &mut [u8]) -> io::Result<usize> {
    let (path, name) = (c_string(path), c_string(name));
    // SAFETY: The strings end with NUL, and `value` is valid for its length.
    result(unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        ) as i64
    })
}

/// Like [`getxattr`], but of a symbolic link itself.
pub fn lgetxattr(path: &str, name: &str, value: &mut [u8]) -> io::Result<usize> {
    let (path, name) = (c_string(path), c_string(name));
    // SAFETY: The strings end with NUL, and `value` is valid for its length.
    result(unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        ) as i64
    })
}

/// Sets an attribute, of a symbolic link itself if `path` is one.
pub fn lsetxattr(path: &str, name: &str, value: &str) -> io::Result<()> {
    let (path, name) = (c_string(path), c_string(name));
    // SAFETY: The strings end with NUL, and `value` is valid for its length.
    result(unsafe {
        libc::lsetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    })
    .map(drop)
}

fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().expect("an error of a system call")
}

/// What `strerror()` says.
pub fn message(error: &io::Error) -> String {
    // SAFETY: It returns a string that is valid until this thread's next call.
    unsafe { CStr::from_ptr(libc::strerror(errno(error))) }
        .to_string_lossy()
        .into_owned()
}

/// The name of the error, such as `ENOENT`, or `0` for success.
pub fn error_name<T>(result: &io::Result<T>) -> &'static str {
    let Err(error) = result else { return "0" };
    // SAFETY: It takes any number.
    let name = unsafe { strerrorname_np(errno(error)) };
    if name.is_null() {
        return "???";
    }
    // SAFETY: The names are constants.
    unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("???")
}

/// Runs all `threads` until the time is over. Each has to stop once its
/// argument is true.
pub fn run_threads(seconds: u64, threads: &[&(dyn Fn(&AtomicBool) + Sync)]) {
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for thread in threads {
            scope.spawn(|| thread(&stop));
        }
        std::thread::sleep(Duration::from_secs(seconds));
        stop.store(true, Ordering::Relaxed);
    });
}
