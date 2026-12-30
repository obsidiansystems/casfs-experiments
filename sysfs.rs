// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2026 Google LLC

//! `/sys/fs/casfs`, which has a directory for each mount.

use crate::file::Operations;
use kernel::{
    bindings,
    error::to_result,
    prelude::*,
    str::as_char_ptr_in_const_context,
    sync::{
        atomic::{
            Atomic,
            Relaxed, //
        },
        Arc,
        Completion,
        SetOnce, //
    },
    types::Opaque, //
};

/// `/sys/fs/casfs`
pub(crate) struct Root(*mut bindings::kobject);

// SAFETY: The reference count of a `struct kobject` can be used by any thread.
unsafe impl Send for Root {}

// SAFETY: As above.
unsafe impl Sync for Root {}

/// The directory that mounts add theirs to. It exists for as long as there can be mounts.
static ROOT: SetOnce<usize> = SetOnce::new();

impl Root {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: The arguments are valid.
        let root =
            unsafe { bindings::kobject_create_and_add(c"casfs".as_char_ptr(), bindings::fs_kobj) };
        if root.is_null() {
            return Err(ENOMEM);
        }
        ROOT.populate(root.expose_provenance());
        Ok(Self(root))
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // SAFETY: This is the reference from `new()`.
        unsafe { bindings::kobject_put(self.0) };
    }
}

/// The status of the daemon of a mount, which its directory shows.
#[pin_data(PinnedDrop)]
pub(crate) struct Status {
    #[pin]
    kobject: Opaque<bindings::kobject>,
    /// Is complete when nothing uses `kobject` anymore.
    #[pin]
    released: Completion,
    /// Whether there is no daemon.
    is_local: bool,
    /// 0 or a negative error number.
    error: Atomic<i32>,
}

// SAFETY: A `struct kobject` can be used by any thread.
unsafe impl Send for Status {}

// SAFETY: As above.
unsafe impl Sync for Status {}

impl Status {
    /// Adds the directory of the mount with the number `instance`.
    pub(crate) fn new(instance: usize, is_local: bool) -> Result<Arc<Self>> {
        let root = ROOT.copy().ok_or(ENODEV)?;
        let init = try_pin_init!(Self {
            kobject <- Opaque::ffi_init(|kobject| {
                // SAFETY: This is not used yet.
                unsafe { core::ptr::write_bytes(kobject, 0, 1) }
            }),
            released <- Completion::new(),
            is_local,
            error: Atomic::new(0),
        }? Error);
        let this = Arc::pin_init(init, GFP_KERNEL)?;
        // SAFETY: This is a new object that stays where it is, and `drop()` waits until nothing
        // uses it. If this fails, dropping it is still necessary. The type is never changed.
        to_result(unsafe {
            bindings::kobject_init_and_add(
                this.kobject.get(),
                TYPE.as_ptr(),
                core::ptr::with_exposed_provenance_mut(root),
                c"%d".as_char_ptr(),
                instance as c_int,
            )
        })?;
        Ok(this)
    }

    pub(crate) fn get(&self) -> Result {
        to_result(self.error.load(Relaxed))
    }

    /// Changes the status, and returns the one from before.
    pub(crate) fn set(&self, error: i32) -> i32 {
        self.error.xchg(error, Relaxed)
    }

    /// Wakes up whoever waits for a change.
    pub(crate) fn notify(&self) {
        // SAFETY: The object is valid, and has such a file.
        unsafe {
            bindings::sysfs_notify(
                self.kobject.get(),
                core::ptr::null(),
                c"upstream_status".as_char_ptr(),
            )
        };
    }
}

#[pinned_drop]
impl PinnedDrop for Status {
    fn drop(self: Pin<&mut Self>) {
        // This removes the directory, if there is one, and waits for whoever reads the status.
        // SAFETY: `new()` initialized this, and nothing else has a reference.
        unsafe { bindings::kobject_put(self.kobject.get()) };
        self.released.wait_for_completion();
    }
}

/// Returns the object that `kobject` is in.
///
/// # Safety
///
/// `kobject` must be that of a [`Status`], which must stay valid for `'a`.
unsafe fn status_of<'a>(kobject: *mut bindings::kobject) -> &'a Status {
    // SAFETY: The caller promises this.
    unsafe { &*kernel::container_of!(Opaque::cast_from(kobject), Status, kobject) }
}

/// # Safety
///
/// This must only be called by sysfs.
unsafe extern "C" fn show(
    kobject: *mut bindings::kobject,
    _: *mut bindings::attribute,
    buffer: *mut c_char,
) -> isize {
    // SAFETY: Sysfs passes a valid object, and a buffer that `sysfs_emit()` can use.
    let n = unsafe {
        let status = status_of(kobject);
        match status.error.load(Relaxed) {
            _ if status.is_local => bindings::sysfs_emit(buffer, c"local (0)\n".as_char_ptr()),
            0 => bindings::sysfs_emit(buffer, c"connected (0)\n".as_char_ptr()),
            error => bindings::sysfs_emit(
                buffer,
                c"disconnected (%d: %pe)\n".as_char_ptr(),
                error,
                Error::from_errno(error).to_ptr::<c_void>(),
            ),
        }
    };
    n as isize
}

/// # Safety
///
/// This must only be called when there are no references to the object of a [`Status`].
unsafe extern "C" fn release(kobject: *mut bindings::kobject) {
    // SAFETY: The object stays valid until this is complete.
    unsafe { status_of(kobject) }.released.complete_all();
}

// There are more members if lockdep is enabled.
#[allow(clippy::needless_update)]
static UPSTREAM_STATUS: Operations<bindings::attribute> = Operations::new(bindings::attribute {
    name: as_char_ptr_in_const_context(c"upstream_status"),
    mode: 0o444,
    // SAFETY: Zero is valid for all of the members.
    ..unsafe { core::mem::zeroed() }
});

static ATTRIBUTES: Operations<[*const bindings::attribute; 2]> =
    Operations::new([UPSTREAM_STATUS.as_ptr(), core::ptr::null()]);

static GROUP: Operations<bindings::attribute_group> = Operations::new(bindings::attribute_group {
    __bindgen_anon_2: bindings::attribute_group__bindgen_ty_2 {
        attrs: ATTRIBUTES.as_ptr().cast_mut().cast(),
    },
    // SAFETY: Zero is valid for all of the members.
    ..unsafe { core::mem::zeroed() }
});

static GROUPS: Operations<[*const bindings::attribute_group; 2]> =
    Operations::new([GROUP.as_ptr(), core::ptr::null()]);

static SYSFS_OPERATIONS: Operations<bindings::sysfs_ops> = Operations::new(bindings::sysfs_ops {
    show: Some(show),
    store: None,
});

static TYPE: Operations<bindings::kobj_type> = Operations::new(bindings::kobj_type {
    release: Some(release),
    sysfs_ops: SYSFS_OPERATIONS.as_ptr(),
    default_groups: GROUPS.as_ptr().cast_mut().cast(),
    // SAFETY: Zero is valid for all of the members.
    ..unsafe { core::mem::zeroed() }
});
