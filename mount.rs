// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Mounting and unmounting.

use crate::{
    cache::Cache,
    dir,
    file::Operations,
    hash::Hash,
    inode::{
        self,
        NewInode, //
    },
    object::ObjectType,
    params,
    provider::Provider,
    remote::Remote,
    store::to_errno,
    sysfs::Status,
    tap::{
        self,
        Tap, //
    },
    vfs::current_cred,
    xattr, //
};
use core::ptr::null_mut;
use kernel::{
    bindings,
    debugfs::{
        Dir,
        Scope, //
    },
    error::to_result,
    fmt,
    prelude::*,
    seq_file::SeqFile,
    seq_print,
    str::{
        parse_int::ParseInt,
        BStr,
        CString, //
    },
    sync::{
        atomic::{
            Atomic,
            Relaxed, //
        },
        global_lock,
        Arc, //
    },
    time::{
        Instant,
        Monotonic, //
    },
    types::Opaque,
    ThisModule, //
};

/// The type of the file system in `struct statfs`.
const MAGIC: u32 = 0xca5f_5000;

/// The largest file, which is enough for an archive of everything that a large build makes.
const MAX_FILE_SIZE: i64 = 200 << 30;

global_lock! {
    // SAFETY: `init()` initializes this before anything can be mounted.
    unsafe(uninit) static INSTANCES: Mutex<KVec<bool>> = KVec::new();
}

/// Must be called once, before a [`Registration`] is made.
pub(crate) fn init() {
    // SAFETY: The caller calls this once.
    unsafe { INSTANCES.init() };
}

/// A number that no other mount has.
struct Instance(usize);

impl Instance {
    /// Returns the lowest one that is free, or `ENOSPC`.
    fn new() -> Result<Self> {
        let mut used = INSTANCES.lock();
        let i = match used.iter().position(|is_used| !*is_used) {
            Some(i) => i,
            None if used.len() < params::max_mounts() => {
                used.push(false, GFP_KERNEL)?;
                used.len() - 1
            }
            None => return Err(ENOSPC),
        };
        used[i] = true;
        Ok(Self(i))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let mut used = INSTANCES.lock();
        used[self.0] = false;
        // Nothing else would free this when the module is removed.
        if !used.contains(&true) {
            *used = KVec::new();
        }
    }
}

/// The options of a new mount.
#[derive(Default)]
struct Options {
    cache: Option<CString>,
    scratch: Option<CString>,
    socket: Option<CString>,
    is_local: bool,
    timeout_ms: u32,
}

/// The context of a new mount, for messages to whoever makes it.
#[derive(Clone, Copy)]
struct Context(*mut bindings::fs_context);

impl Context {
    /// # Safety
    ///
    /// `context` must stay valid for as long as this is used.
    unsafe fn new(context: *mut bindings::fs_context) -> Self {
        Self(context)
    }

    /// Explains an error, and returns it.
    fn error(self, e: Error, message: fmt::Arguments<'_>) -> Error {
        if let Ok(message) = CString::try_from_fmt(message) {
            // SAFETY: By the requirement of `new()` the context is valid, and so are the strings.
            unsafe {
                let log = &(*self.0).log;
                bindings::logfc(
                    log.log,
                    log.prefix,
                    b'e',
                    c"%s".as_char_ptr(),
                    message.as_char_ptr(),
                );
            }
        }
        e
    }
}

/// The value of an option.
enum OptionValue<'a> {
    None,
    Text(&'a CStr),
    Other,
}

/// Removes the backslashes that keep `mount` from splitting an option.
fn unescape(text: &CStr) -> Result<CString> {
    let mut result = KVec::with_capacity(text.count_bytes(), GFP_KERNEL)?;
    let mut bytes = text.to_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'\\' {
            bytes.next()
        } else {
            Some(byte)
        };
        if let Some(byte) = byte {
            result.push(byte, GFP_KERNEL)?;
        }
    }
    CString::try_from_fmt(fmt!("{}", BStr::from_bytes(&result)))
}

impl Options {
    /// Sets an option. Returns `ENOPARAM` if there is none with this name.
    fn set(&mut self, context: Context, name: &CStr, value: OptionValue<'_>) -> Result {
        let bad = || context.error(EINVAL, fmt!("Bad value for '{name}'"));
        let option = match name.to_bytes() {
            b"local" => {
                let OptionValue::None = value else {
                    return Err(context.error(EINVAL, fmt!("Unexpected value for '{name}'")));
                };
                self.is_local = true;
                return Ok(());
            }
            b"fetch-timeout" => {
                let OptionValue::Text(text) = value else {
                    return Err(bad());
                };
                let text = BStr::from_bytes(text.to_bytes());
                self.timeout_ms = u32::from_str(text).map_err(|_| bad())?;
                return Ok(());
            }
            b"cache" => &mut self.cache,
            b"scratch" => &mut self.scratch,
            b"socket" => &mut self.socket,
            _ => return Err(ENOPARAM),
        };
        match value {
            OptionValue::Text(text) if !text.is_empty() => {
                if option.is_some() {
                    return Err(context.error(EINVAL, fmt!("'{name}' is there more than once")));
                }
                *option = Some(unescape(text)?);
                Ok(())
            }
            _ => Err(bad()),
        }
    }
}

/// Returns the options that a context has.
///
/// # Safety
///
/// `context` must come from [`init_context`], and nothing else may use its options for `'a`.
unsafe fn options_of<'a>(context: *mut bindings::fs_context) -> &'a mut Options {
    // SAFETY: The caller promises this.
    unsafe { &mut *(*context).fs_private.cast() }
}

/// # Safety
///
/// This and the other functions for contexts must only be called by the VFS.
unsafe extern "C" fn parse_param(
    context: *mut bindings::fs_context,
    param: *mut bindings::fs_parameter,
) -> c_int {
    // SAFETY: The VFS passes a context of this file system that nothing else uses, and an option.
    let result = unsafe {
        let value = match (*param).type_() {
            bindings::fs_value_type_fs_value_is_flag => OptionValue::None,
            bindings::fs_value_type_fs_value_is_string => {
                OptionValue::Text(CStr::from_char_ptr((*param).__bindgen_anon_1.string))
            }
            _ => OptionValue::Other,
        };
        let name = CStr::from_char_ptr((*param).key);
        options_of(context).set(Context::new(context), name, value)
    };
    to_errno(result)
}

/// # Safety
///
/// See [`parse_param`].
unsafe extern "C" fn get_tree(context: *mut bindings::fs_context) -> c_int {
    // SAFETY: The VFS passes a context of this file system.
    unsafe { bindings::get_tree_nodev(context, Some(fill_super)) }
}

/// # Safety
///
/// See [`parse_param`].
unsafe extern "C" fn free_context(context: *mut bindings::fs_context) {
    // SAFETY: The VFS passes a context that nothing uses after this. It has no options if
    // `init_context()` failed.
    unsafe {
        let options = (*context).fs_private.cast::<Options>();
        if !options.is_null() {
            drop(KBox::from_raw(options));
        }
    }
}

static CONTEXT_OPERATIONS: Operations<bindings::fs_context_operations> =
    Operations::new(bindings::fs_context_operations {
        free: Some(free_context),
        parse_param: Some(parse_param),
        get_tree: Some(get_tree),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// # Safety
///
/// See [`parse_param`].
unsafe extern "C" fn init_context(context: *mut bindings::fs_context) -> c_int {
    let options = Options {
        timeout_ms: 120_000,
        ..Options::default()
    };
    match KBox::new(options, GFP_KERNEL) {
        Ok(options) => {
            // SAFETY: The VFS passes a new context.
            unsafe {
                (*context).fs_private = KBox::into_raw(options).cast();
                (*context).ops = CONTEXT_OPERATIONS.as_ptr();
            }
            0
        }
        Err(_) => ENOMEM.to_errno(),
    }
}

/// A mounted file system.
///
/// The order matters, because what comes later is dropped later.
pub(crate) struct Mount {
    provider: Provider,
    _tap_debugfs: Pin<KBox<Scope<Arc<Tap>>>>,
    tap: Arc<Tap>,
    _debugfs: Dir,
    /// The path of the cache, as it was given.
    cache_name: CString,
    /// The path of the socket of the daemon, if there is one.
    socket_name: Option<CString>,
    last_inode: Atomic<u64>,
    /// The number of inodes that are in memory.
    inodes: Atomic<i64>,
    instance: Instance,
}

impl Mount {
    fn new(options: &mut Options, context: Context) -> Result<Self> {
        let cache_name = options
            .cache
            .take()
            .ok_or_else(|| context.error(EINVAL, fmt!("'cache' is missing")))?;
        let instance = Instance::new().inspect_err(|e| {
            if *e == ENOSPC {
                let max = params::max_mounts();
                context.error(*e, fmt!("There are already {max} mounts of casfs"));
            }
        })?;
        let scratch = match options.scratch.take() {
            Some(scratch) => scratch,
            None => CString::try_from_fmt(fmt!("mnt_{}", instance.0))?,
        };
        // This does not return the error, which would look like one about the mountpoint.
        let cache = Cache::new(&cache_name, &scratch)
            .map_err(|e| context.error(EINVAL, fmt!("Cannot use the cache: {e:?}")))?;

        let socket_name = match options.socket.take() {
            _ if options.is_local => None,
            Some(socket) => Some(socket),
            None => Some(CString::try_from_fmt(fmt!("{}/socket", &*cache_name))?),
        };
        let status = Status::new(instance.0, options.is_local)?;
        let debugfs = Dir::new(&CString::try_from_fmt(fmt!("casfs_{}", instance.0))?);
        let remote = match &socket_name {
            Some(name) => Some(
                Remote::new(name, options.timeout_ms, status.clone(), &debugfs).inspect_err(
                    |e| {
                        context.error(*e, fmt!("Cannot connect to the daemon: {e:?}"));
                    },
                )?,
            ),
            None => None,
        };
        let tap = Tap::new()?;
        Ok(Self {
            provider: Provider::new(cache, remote, status),
            _tap_debugfs: KBox::pin_init(tap::debugfs(&tap, &debugfs), GFP_KERNEL)?,
            tap,
            _debugfs: debugfs,
            cache_name,
            socket_name,
            last_inode: Atomic::new(0),
            inodes: Atomic::new(0),
            instance,
        })
    }

    /// Returns the mount of a super block.
    ///
    /// # Safety
    ///
    /// `sb` must be a super block of this file system, which must stay mounted for `'a`.
    pub(crate) unsafe fn of<'a>(sb: *const bindings::super_block) -> &'a Self {
        // SAFETY: The caller promises this, so `fill_super()` set the pointer.
        unsafe { &*(*sb).s_fs_info.cast() }
    }

    pub(crate) fn provider(&self) -> &Provider {
        &self.provider
    }

    pub(crate) fn tap(&self) -> &Arc<Tap> {
        &self.tap
    }

    /// Returns a number that no other inode has.
    pub(crate) fn next_inode(&self) -> u64 {
        self.last_inode.fetch_add(1, Relaxed) + 1
    }

    pub(crate) fn count_inodes(&self, change: i64) {
        self.inodes.fetch_add(change, Relaxed);
    }

    /// Returns the user and group that files belong to.
    pub(crate) fn owner(&self) -> (bindings::kuid_t, bindings::kgid_t) {
        let root = self.provider.cache().root().dentry().inode();
        // SAFETY: The inode is valid.
        unsafe { ((*root).i_uid, (*root).i_gid) }
    }
}

/// # Safety
///
/// `sb` must be a new super block, and `context` the one that it is for.
unsafe fn fill(sb: *mut bindings::super_block, context: *mut bindings::fs_context) -> Result {
    // SAFETY: The caller promises this. The tables of operations are never changed.
    unsafe {
        // Permissions and owners are not translated.
        if (*sb).s_user_ns != (*current_cred()).user_ns {
            return Err(EIO);
        }
        let mount = Mount::new(options_of(context), Context::new(context))?;
        (*sb).s_fs_info = KBox::into_raw(KBox::new(mount, GFP_KERNEL)?).cast();

        // There are no access times.
        (*sb).s_flags |= bindings::SB_NOATIME;
        (*sb).s_blocksize = kernel::page::PAGE_SIZE;
        (*sb).s_blocksize_bits = kernel::page::PAGE_SHIFT as u8;
        (*sb).s_magic = MAGIC as usize;
        (*sb).s_maxbytes = MAX_FILE_SIZE;
        (*sb).s_time_gran = 1;
        (*sb).s_op = SUPER_OPERATIONS.as_ptr();
        (*sb).s_xattr = xattr::HANDLERS.as_ptr().cast();
        bindings::set_default_d_op(sb, dir::DENTRY_OPERATIONS.as_ptr());

        let root = NewInode::new(sb, ObjectType::DIR, &Hash::EMPTY_DIR, 0, None)?;
        // This drops the inode if it fails.
        (*sb).s_root = bindings::d_make_root(root.into_raw());
        if (*sb).s_root.is_null() {
            return Err(ENOMEM);
        }
    }
    Ok(())
}

/// # Safety
///
/// `sb` must be a super block of this file system without inodes, and nothing may use its mount
/// after this.
unsafe fn free_mount(sb: *mut bindings::super_block) {
    // SAFETY: The caller promises this. If there is a mount, `fill()` made it.
    unsafe {
        let mount = core::mem::replace(&mut (*sb).s_fs_info, null_mut()).cast::<Mount>();
        if !mount.is_null() {
            drop(KBox::from_raw(mount));
        }
    }
}

/// # Safety
///
/// This must only be called for a context of this file system, with a new super block.
unsafe extern "C" fn fill_super(
    sb: *mut bindings::super_block,
    context: *mut bindings::fs_context,
) -> c_int {
    // SAFETY: The caller promises this. There is no inode if it fails.
    unsafe {
        let result = fill(sb, context);
        if result.is_err() {
            free_mount(sb);
        }
        to_errno(result)
    }
}

/// # Safety
///
/// This and the functions below must only be called by the VFS, for a super block of this file
/// system.
unsafe extern "C" fn put_super(sb: *mut bindings::super_block) {
    // SAFETY: The VFS calls this when there are no inodes anymore.
    unsafe { free_mount(sb) };
}

/// # Safety
///
/// See [`put_super`].
unsafe extern "C" fn kill_super(sb: *mut bindings::super_block) {
    let start = Instant::<Monotonic>::now();
    // SAFETY: The VFS passes a super block that is not used anymore.
    unsafe { bindings::kill_anon_super(sb) };
    pr_info!(
        "Successfully unmounted in {} milli-seconds\n",
        start.elapsed().as_millis()
    );
}

/// Shows an option of a mount in `/proc/mounts`.
fn show_option(m: &SeqFile, name: &str, value: &CStr) {
    /// `ESCAPE_OCTAL`
    const OCTAL: u32 = 1 << 3;

    seq_print!(m, ",{name}=");
    let value = value.to_bytes();
    // SAFETY: The file and the strings are valid.
    unsafe {
        bindings::seq_escape_mem(
            core::ptr::from_ref(m).cast_mut().cast(),
            value.as_ptr().cast(),
            value.len(),
            OCTAL,
            c" \t\n\\,".as_char_ptr(),
        )
    };
}

/// # Safety
///
/// See [`put_super`].
unsafe extern "C" fn show_options(
    m: *mut bindings::seq_file,
    root: *mut bindings::dentry,
) -> c_int {
    // SAFETY: The VFS passes a valid file, and a dentry of this file system.
    let (m, mount) = unsafe { (SeqFile::from_raw(m), Mount::of((*root).d_sb)) };
    seq_print!(m, ",instance={}", mount.instance.0);
    show_option(m, "cache", &mount.cache_name);
    show_option(m, "scratch", mount.provider.cache().scratch_name());
    match &mount.socket_name {
        Some(name) => show_option(m, "socket", name),
        None => seq_print!(m, ",local"),
    }
    0
}

/// # Safety
///
/// See [`put_super`].
unsafe extern "C" fn statfs(dentry: *mut bindings::dentry, stat: *mut bindings::kstatfs) -> c_int {
    // SAFETY: The VFS passes a dentry of this file system, and something to write to.
    unsafe {
        let mount = Mount::of((*dentry).d_sb);
        let ret = bindings::vfs_statfs(mount.provider.cache().root().as_ptr(), stat);
        if ret != 0 {
            return ret;
        }
        (*stat).f_type = MAGIC as isize;
        (*stat).f_namelen = bindings::NAME_MAX as isize;
        let used = mount.inodes.load(Relaxed) as u64;
        (*stat).f_ffree = (*stat).f_files.saturating_sub(used);
    }
    0
}

/// Inodes that nothing refers to are not kept.
///
/// # Safety
///
/// See [`put_super`].
unsafe extern "C" fn drop_inode(_: *mut bindings::inode) -> c_int {
    1
}

static SUPER_OPERATIONS: Operations<bindings::super_operations> =
    Operations::new(bindings::super_operations {
        alloc_inode: Some(inode::alloc),
        destroy_inode: Some(inode::destroy),
        free_inode: Some(inode::free),
        drop_inode: Some(drop_inode),
        put_super: Some(put_super),
        show_options: Some(show_options),
        statfs: Some(statfs),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// Makes it possible to mount the file system. When this is dropped, there must be no mounts.
#[pin_data(PinnedDrop)]
pub(crate) struct Registration {
    #[pin]
    kind: Opaque<bindings::file_system_type>,
}

// SAFETY: The VFS uses this with its own lock.
unsafe impl Send for Registration {}

// SAFETY: As above.
unsafe impl Sync for Registration {}

impl Registration {
    pub(crate) fn new(module: &'static ThisModule) -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            kind <- Opaque::try_ffi_init(|kind: *mut bindings::file_system_type| {
                // SAFETY: This is memory for the type, which stays where it is until `drop()`.
                unsafe {
                    kind.write(bindings::file_system_type {
                        owner: module.as_ptr(),
                        name: c"casfs".as_char_ptr(),
                        // `dir::rename()` does this.
                        fs_flags: bindings::FS_RENAME_DOES_D_MOVE as c_int,
                        init_fs_context: Some(init_context),
                        kill_sb: Some(kill_super),
                        // Zero is valid for all of the members.
                        ..core::mem::zeroed()
                    });
                    to_result(bindings::register_filesystem(kind))
                }
            }),
        })
    }
}

#[pinned_drop]
impl PinnedDrop for Registration {
    fn drop(self: Pin<&mut Self>) {
        // SAFETY: `new()` registered this.
        unsafe { bindings::unregister_filesystem(self.kind.get()) };
    }
}
