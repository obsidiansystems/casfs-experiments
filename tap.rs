// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Recording how files are used ("tap").
//!
//! A process starts a session by making a temporary file in the `tap` directory. Until it is
//! closed, reading it returns a record for each use of a file by the process group.

use crate::{
    file::Operations,
    inode::NewInode,
    mount::Mount,
    node::{
        Backend,
        Locked,
        Node, //
    },
    params,
    store::to_errno, //
};
use core::cmp::Reverse;
use kernel::{
    bindings,
    debugfs::{
        Dir,
        Scope, //
    },
    error::to_result,
    fmt,
    fs::File,
    list::{
        impl_list_arc_safe,
        impl_list_item,
        List,
        ListArc,
        ListLinks, //
    },
    new_mutex,
    prelude::*,
    rbtree::RBTree,
    static_lock_class,
    sync::{
        atomic::{
            Atomic,
            Relaxed, //
        },
        poll::{
            PollCondVarBox,
            PollTable, //
        },
        Arc,
        Mutex, //
    },
    uaccess::{
        UserPtr,
        UserSlice,
        UserSliceReader,
        UserSliceWriter, //
    },
};

/// The version of the format of records, which is the first byte that a session returns.
const VERSION: u8 = 3;

/// The most that one read returns.
const MAX_READ: usize = 64 * 1024;

/// The ways to use a file. The numbers are part of the format of records.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    MakeDir = 0,
    Symlink = 1,
    Link = 2,
    Unlink = 3,
    Rename = 4,
    ReadDir = 5,
    ReadLink = 6,
    Stat = 7,
    OpenRead = 8,
    OpenWrite = 9,
    ChangeAttributes = 10,
}

/// Something that happened, as user space gets it.
#[pin_data]
struct Record {
    data: KVec<u8>,
    #[pin]
    links: ListLinks,
}

impl_list_arc_safe! {
    impl ListArcSafe<0> for Record { untracked; }
}

impl_list_item! {
    impl ListItem<0> for Record { using ListLinks { self.links }; }
}

struct Queue {
    records: List<Record>,
    len: usize,
    /// The most that `len` was.
    peak: usize,
    /// The process group will not do anything else that matters.
    is_finished: bool,
    /// Something is missing, so the session is of no use anymore.
    is_incomplete: bool,
    version_sent: bool,
}

#[pin_data(PinnedDrop)]
struct Session {
    tap: Arc<Tap>,
    key: Key,
    #[pin]
    queue: Mutex<Queue>,
    changed: PollCondVarBox,
}

impl Session {
    fn push(&self, record: ListArc<Record>) {
        let mut queue = self.queue.lock();
        if queue.is_incomplete {
            // This has to be after the lock.
            drop(queue);
            drop(record);
            return;
        }
        queue.records.push_back(record);
        queue.len += 1;
        queue.peak = queue.peak.max(queue.len);
        self.tap.count_record();
        self.changed.notify_all();
    }

    fn finish(&self) {
        self.queue.lock().is_finished = true;
        self.changed.notify_all();
    }

    /// Makes reading fail, because it would not return everything that happened.
    fn set_incomplete(&self) {
        let was_incomplete = core::mem::replace(&mut self.queue.lock().is_incomplete, true);
        if !was_incomplete {
            self.tap.incomplete.fetch_add(1, Relaxed);
        }
        self.changed.notify_all();
    }

    /// Returns as many records as fit into `size` bytes, and whether they start with the version.
    ///
    /// Waits for one if there is none, unless the session is finished.
    fn take(&self, size: usize, wait: bool) -> Result<(List<Record>, bool)> {
        let mut queue = self.queue.lock();
        let mut is_interrupted = false;
        loop {
            if queue.is_incomplete {
                return Err(ENOSPC);
            }
            if !queue.records.is_empty() {
                break;
            }
            if queue.is_finished {
                return Ok((List::new(), false));
            }
            if !wait {
                return Err(EAGAIN);
            }
            if is_interrupted {
                return Err(ERESTARTSYS);
            }
            is_interrupted = self.changed.wait_interruptible(&mut queue);
        }

        let with_version = !queue.version_sent;
        let mut used = usize::from(with_version);
        let mut taken = List::new();
        let mut count = 0;
        let mut cursor = queue.records.cursor_front();
        while let Some(record) = cursor.peek_next() {
            used += record.data.len();
            if used > size {
                break;
            }
            taken.push_back(record.remove());
            count += 1;
        }
        if count == 0 {
            return Err(EMSGSIZE);
        }
        queue.len -= count;
        queue.version_sent = true;
        self.tap.records.fetch_sub(count as i64, Relaxed);
        Ok((taken, with_version))
    }

    fn read(&self, mut out: UserSliceWriter, wait: bool) -> Result<usize> {
        let size = out.len();
        let (records, with_version) = self.take(size, wait)?;
        let mut write = || -> Result {
            if with_version {
                out.write_slice(&[VERSION])?;
            }
            for record in records.iter() {
                out.write_slice(&record.data)?;
            }
            Ok(())
        };
        // The records are lost if this fails. That only happens if the reader is broken.
        write().inspect_err(|_| {
            if with_version {
                self.queue.lock().version_sent = false;
            }
        })?;
        Ok(size - out.len())
    }
}

#[pinned_drop]
impl PinnedDrop for Session {
    fn drop(self: Pin<&mut Self>) {
        let (unread, peak) = {
            let queue = self.queue.lock();
            (queue.len, queue.peak)
        };
        self.tap.records.fetch_sub(unread as i64, Relaxed);
        self.tap.depths.lock().add(peak);
        if unread != 0 {
            pr_err!("a session ended before all of its records were read\n");
        }
    }
}

/// A process group, and a number that is smaller for later sessions.
type Key = (i32, Reverse<u64>);

/// How long the queues of sessions were.
#[derive(Default)]
struct Depths {
    /// The number of sessions for each of [`DEPTHS`], and for more.
    sessions: [u64; DEPTHS.len() + 1],
    peak: usize,
}

const DEPTHS: [(usize, &str); 8] = [
    (1 << 6, "0 - 64"),
    (1 << 8, "65 - 256"),
    (1 << 10, "257 - 1K"),
    (1 << 12, "1K - 4K"),
    (1 << 14, "4K - 16K"),
    (1 << 16, "16K - 67K"),
    (1 << 18, "67K - 262K"),
    (1 << 20, "262K - 1024K"),
];

impl Depths {
    fn add(&mut self, depth: usize) {
        let i = DEPTHS.iter().position(|(max, _)| depth <= *max);
        self.sessions[i.unwrap_or(DEPTHS.len())] += 1;
        self.peak = self.peak.max(depth);
    }
}

/// The sessions of a mount.
#[pin_data]
pub(crate) struct Tap {
    #[pin]
    sessions: Mutex<RBTree<Key, Arc<Session>>>,
    /// The number of `sessions`, so that nothing needs the lock if there are none.
    session_count: Atomic<i32>,
    last_session: Atomic<u64>,

    /// The number of records that were not read yet, and the most that this was.
    records: Atomic<i64>,
    peak: Atomic<i64>,

    // The rest is only for debugfs.
    paths: Atomic<i64>,
    long_paths: Atomic<i64>,
    /// The number of sessions that [`Session::set_incomplete`] was used for.
    incomplete: Atomic<i64>,
    #[pin]
    depths: Mutex<Depths>,
}

/// Returns the process group of the current task.
fn current_group() -> i32 {
    // SAFETY: The current task and the first namespace are valid.
    unsafe {
        bindings::__task_pid_nr_ns(
            kernel::task::Task::current_raw(),
            bindings::pid_type_PIDTYPE_PGID,
            &raw mut bindings::init_pid_ns,
        )
    }
}

impl Tap {
    pub(crate) fn new() -> Result<Arc<Self>> {
        Arc::pin_init(
            pin_init!(Self {
                sessions <- new_mutex!(RBTree::new()),
                session_count: Atomic::new(0),
                last_session: Atomic::new(0),
                records: Atomic::new(0),
                peak: Atomic::new(0),
                paths: Atomic::new(0),
                long_paths: Atomic::new(0),
                incomplete: Atomic::new(0),
                depths <- new_mutex!(Depths::default()),
            }),
            GFP_KERNEL,
        )
    }

    fn count_record(&self) {
        let count = self.records.fetch_add(1, Relaxed) + 1;
        let mut peak = self.peak.load(Relaxed);
        while count > peak {
            match self.peak.cmpxchg(peak, count, Relaxed) {
                Ok(_) => break,
                Err(now) => peak = now,
            }
        }
    }

    /// Returns the last session that the current process group started.
    fn session(&self) -> Option<Arc<Session>> {
        // Whoever starts a session sees that it is counted in what it does after that.
        if self.session_count.load(Relaxed) == 0 {
            return None;
        }
        let group = current_group();
        let sessions = self.sessions.lock();
        let cursor = sessions.cursor_lower_bound(&(group, Reverse(u64::MAX)))?;
        let ((of, _), session) = cursor.current();
        (*of == group).then(|| session.clone())
    }

    /// Appends the path of `dentry` in its file system, with a zero.
    ///
    /// # Safety
    ///
    /// `dentry` must be valid.
    unsafe fn append_path(&self, data: &mut KVec<u8>, dentry: *mut bindings::dentry) -> Result {
        self.paths.fetch_add(1, Relaxed);
        let append = |data: &mut KVec<u8>, buffer: *mut u8, size: usize| -> Result {
            // SAFETY: The caller promises that the dentry is valid. The buffer has this size, and
            // the result is a string in it.
            unsafe {
                let path = bindings::dentry_path_raw(dentry, buffer.cast(), size as c_int);
                let path = CStr::from_char_ptr(kernel::error::from_err_ptr(path)?);
                Ok(data.extend_from_slice(path.to_bytes_with_nul(), GFP_KERNEL_ACCOUNT)?)
            }
        };

        let mut buffer = [0; 512];
        match append(data, buffer.as_mut_ptr(), buffer.len()) {
            Err(e) if e == ENAMETOOLONG => {}
            result => return result,
        }
        self.long_paths.fetch_add(1, Relaxed);
        let size = bindings::PATH_MAX as usize;
        let mut buffer = KVec::<u8>::with_capacity(size, GFP_KERNEL)?;
        append(data, buffer.as_mut_ptr(), size)
    }

    /// Adds a record to the session of the current process group, if there is one.
    ///
    /// `describe` appends whether the content was changed since it had a hash, if there is an
    /// identifier instead of a hash, that, and the size.
    ///
    /// # Safety
    ///
    /// The dentries must be valid. `node` must be the inode that `dentry` is or will be for.
    unsafe fn add(
        &self,
        access: Access,
        node: &Node,
        dentry: *mut bindings::dentry,
        old: Option<*mut bindings::dentry>,
        describe: impl FnOnce(&mut KVec<u8>) -> Result,
    ) {
        let Some(session) = self.session() else {
            return;
        };
        let record = || -> Result<_> {
            if self.records.load(Relaxed) >= i64::from(params::max_records()) {
                return Err(ENOSPC);
            }
            let mut data = KVec::with_capacity(128, GFP_KERNEL_ACCOUNT)?;
            data.push(access as u8, GFP_KERNEL_ACCOUNT)?;
            describe(&mut data)?;
            data.extend_from_slice(&i32::from(node.mode()).to_ne_bytes(), GFP_KERNEL_ACCOUNT)?;
            // SAFETY: The caller promises this.
            unsafe {
                self.append_path(&mut data, dentry)?;
                match old {
                    Some(old) => self.append_path(&mut data, old)?,
                    None => data.push(0, GFP_KERNEL_ACCOUNT)?,
                }
            }
            ListArc::pin_init::<Error>(
                try_pin_init!(Record {
                    data,
                    links <- ListLinks::new(),
                }? Error),
                GFP_KERNEL_ACCOUNT,
            )
        };
        match record() {
            Ok(record) => session.push(record),
            // Whoever needs to know everything must not miss this.
            Err(_) => session.set_incomplete(),
        }
    }

    /// # Safety
    ///
    /// As for [`Self::add`].
    unsafe fn add_node(
        &self,
        access: Access,
        node: &Node,
        ari: Option<&CStr>,
        dentry: *mut bindings::dentry,
        old: Option<*mut bindings::dentry>,
    ) {
        let describe = |data: &mut KVec<u8>| -> Result {
            let is_dirty = node.is_dirty();
            let has_ari = !is_dirty && node.backend() == Backend::Ari;
            data.push(u8::from(is_dirty), GFP_KERNEL_ACCOUNT)?;
            data.push(u8::from(has_ari), GFP_KERNEL_ACCOUNT)?;

            let (hash, _, mut size) = node.hashes();
            if has_ari {
                let ari = ari.unwrap_or(c"").to_bytes_with_nul();
                data.extend_from_slice(ari, GFP_KERNEL_ACCOUNT)?;
            } else if is_dirty {
                data.extend_from_slice(crate::hash::Hash::ZERO.as_bytes(), GFP_KERNEL_ACCOUNT)?;
            } else {
                data.extend_from_slice(hash.as_bytes(), GFP_KERNEL_ACCOUNT)?;
            }
            if is_dirty || node.kind().is_dir() {
                size = 0;
            }
            Ok(data.extend_from_slice(&size.to_ne_bytes(), GFP_KERNEL_ACCOUNT)?)
        };
        // SAFETY: The caller promises this.
        unsafe { self.add(access, node, dentry, old, describe) };
    }

    /// Records the use of an inode whose lock the caller holds.
    ///
    /// # Safety
    ///
    /// `dentry` must be the dentry of `node`.
    pub(crate) unsafe fn record_locked(
        &self,
        access: Access,
        node: &Locked<'_>,
        dentry: *mut bindings::dentry,
    ) {
        // SAFETY: The caller promises this.
        unsafe { self.add_node(access, node, node.ari(), dentry, None) };
    }

    /// Records the use of an inode. If it had another path before, that is the one of `old`.
    ///
    /// The caller must not hold the lock of `node`, but can hold those of directories.
    ///
    /// # Safety
    ///
    /// The dentries must be valid. `node` must be the inode that `dentry` is or will be for.
    pub(crate) unsafe fn record(
        &self,
        access: Access,
        node: &Node,
        dentry: *mut bindings::dentry,
        old: Option<*mut bindings::dentry>,
    ) {
        if self.session_count.load(Relaxed) == 0 {
            return;
        }
        // Only files have an identifier.
        let locked = node.kind().is_file().then(|| node.lock());
        let ari = locked.as_ref().and_then(|node| node.ari());
        // SAFETY: The caller promises this.
        unsafe { self.add_node(access, node, ari, dentry, old) };
    }

    /// Records that a directory was listed, with the hash of the names that this returned.
    ///
    /// # Safety
    ///
    /// `dentry` must be the dentry of `dir`.
    pub(crate) unsafe fn record_list(&self, dir: &mut Locked<'_>, dentry: *mut bindings::dentry) {
        let node = dir.node();
        let describe = |data: &mut KVec<u8>| -> Result {
            data.extend_from_slice(&[0, 0], GFP_KERNEL_ACCOUNT)?;
            data.extend_from_slice(dir.names_hash().as_bytes(), GFP_KERNEL_ACCOUNT)?;
            Ok(data.extend_from_slice(&0i64.to_ne_bytes(), GFP_KERNEL_ACCOUNT)?)
        };
        // SAFETY: The caller promises this.
        unsafe { self.add(Access::ReadDir, node, dentry, None, describe) };
    }
}

/// A session that its process group uses. Dropping this ends it.
struct OpenSession(Arc<Session>);

impl OpenSession {
    fn new(tap: &Arc<Tap>) -> Result<Self> {
        let id = tap.last_session.fetch_add(1, Relaxed) + 1;
        let key = (current_group(), Reverse(id));
        let changed = PollCondVarBox::new(c"casfs_session", static_lock_class!())?;
        let session = Arc::pin_init(
            pin_init!(Session {
                tap: tap.clone(),
                key,
                queue <- new_mutex!(Queue {
                    records: List::new(),
                    len: 0,
                    peak: 0,
                    is_finished: false,
                    is_incomplete: false,
                    version_sent: false,
                }),
                changed,
            }),
            GFP_KERNEL,
        )?;
        tap.sessions
            .lock()
            .try_create_and_insert(key, session.clone(), GFP_KERNEL)?;
        tap.session_count.fetch_add(1, Relaxed);
        Ok(Self(session))
    }
}

impl Drop for OpenSession {
    fn drop(&mut self) {
        let tap = &self.0.tap;
        let removed = tap.sessions.lock().remove_node(&self.0.key);
        if removed.is_some() {
            tap.session_count.fetch_sub(1, Relaxed);
        }
    }
}

/// Returns the session of an open file.
///
/// # Safety
///
/// `file` must be a file that [`tmpfile`] opened, and stay open for `'a`.
unsafe fn session_of<'a>(file: *mut bindings::file) -> &'a Session {
    // SAFETY: The caller promises this, so the file has a pointer to an `OpenSession`.
    unsafe { &(*(*file).private_data.cast::<OpenSession>()).0 }
}

/// Starts a session.
///
/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn tmpfile(
    _: *const bindings::mnt_idmap,
    dir: *mut bindings::inode,
    file: *mut bindings::file,
    mode: bindings::umode_t,
) -> c_int {
    let open = || -> Result {
        // SAFETY: The VFS passes a directory of this file system, and a file that is being opened.
        unsafe {
            let sb = (*dir).i_sb;
            let inode = NewInode::control(
                sb,
                mode,
                FILE_INODE_OPERATIONS.as_ptr(),
                FILE_OPERATIONS.as_ptr(),
            )?;
            let session = KBox::new(OpenSession::new(Mount::of(sb).tap())?, GFP_KERNEL)?;
            bindings::d_tmpfile(file, inode.into_raw());
            let dentry = (*file).__bindgen_anon_1.f_path.dentry;
            to_result(bindings::finish_open(file, dentry, None))?;
            (*file).private_data = KBox::into_raw(session).cast();
            Ok(())
        }
    };
    to_errno(open())
}

/// # Safety
///
/// This and the functions below must only be called by the VFS, for a file from [`tmpfile`].
unsafe extern "C" fn read(
    file: *mut bindings::file,
    buffer: *mut c_char,
    size: usize,
    _: *mut bindings::loff_t,
) -> isize {
    // SAFETY: The VFS passes an open file.
    let (session, flags) = unsafe { (session_of(file), (*file).f_flags) };
    let out = UserSlice::new(UserPtr::from_ptr(buffer.cast()), size.min(MAX_READ)).writer();
    match session.read(out, flags & bindings::O_NONBLOCK == 0) {
        Ok(n) => n as isize,
        Err(e) => e.to_errno() as isize,
    }
}

/// # Safety
///
/// See [`read`].
unsafe extern "C" fn poll(
    file: *mut bindings::file,
    table: *mut bindings::poll_table_struct,
) -> bindings::__poll_t {
    // SAFETY: The VFS passes an open file, and a table that is valid during the call.
    let session = unsafe {
        let session = session_of(file);
        PollTable::from_raw(table).register_wait(File::from_raw_file(file), &session.changed);
        session
    };
    let queue = session.queue.lock();
    if !queue.records.is_empty() || queue.is_finished || queue.is_incomplete {
        bindings::POLLIN | bindings::POLLRDNORM
    } else {
        0
    }
}

/// `CASFS_IOC_TAP_FINISHED`
const FINISHED: c_uint = kernel::ioctl::_IO(b'C' as u32, 1);

/// `CASFS_IOC_TAP_FINISHED_OLD`
const FINISHED_OLD: c_uint = kernel::ioctl::_IO(b'T' as u32, 1);

/// # Safety
///
/// See [`read`].
unsafe extern "C" fn ioctl(file: *mut bindings::file, command: c_uint, _: c_ulong) -> c_long {
    match command {
        FINISHED | FINISHED_OLD => {
            // SAFETY: The VFS passes an open file.
            unsafe { session_of(file) }.finish();
            0
        }
        _ => ENOTTY.to_errno() as c_long,
    }
}

/// # Safety
///
/// See [`read`].
unsafe extern "C" fn release(_: *mut bindings::inode, file: *mut bindings::file) -> c_int {
    // SAFETY: Nothing uses the file anymore. It has no session if opening it failed.
    unsafe {
        let session = (*file).private_data.cast::<OpenSession>();
        if !session.is_null() {
            drop(KBox::from_raw(session));
        }
    }
    0
}

/// The `tap` directory.
pub(crate) static DIR_INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        tmpfile: Some(tmpfile),
        ..crate::ctrl::INODE_OPERATIONS.get()
    });

static FILE_INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        setattr: Some(bindings::simple_setattr),
        getattr: Some(bindings::simple_getattr),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

static FILE_OPERATIONS: Operations<bindings::file_operations> =
    Operations::new(bindings::file_operations {
        read: Some(read),
        poll: Some(poll),
        unlocked_ioctl: Some(ioctl),
        release: Some(release),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

fn show_depths(tap: &Arc<Tap>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let depths = tap.depths.lock();
    writeln!(f, "--- Tap Queue Depth Distribution HWM Summary ---")?;
    let names = Iterator::chain(DEPTHS.iter().map(|(_, name)| *name), ["> 1024K"]);
    for (name, count) in names.zip(depths.sessions) {
        writeln!(f, "{name:<12} items : {count}")?;
    }
    writeln!(f, "Absolute Peak Single Session HWM: {}", depths.peak)?;
    writeln!(f, "Mount-Wide HWM: {}", tap.peak.load(Relaxed))
}

fn reset_depths(tap: &Arc<Tap>, _: &mut UserSliceReader) -> Result {
    *tap.depths.lock() = Depths::default();
    Ok(())
}

/// Makes a directory with statistics.
pub(crate) fn debugfs<'a>(
    tap: &'a Arc<Tap>,
    parent: &'a Dir,
) -> impl PinInit<Scope<Arc<Tap>>, Error> + 'a {
    parent.scope(Ok::<_, Error>(tap.clone()), c"tap", |tap, dir| {
        dir.read_callback_file(c"paths_total", tap, &|tap: &Arc<Tap>, f| {
            writeln!(f, "{}", tap.paths.load(Relaxed))
        });
        dir.read_callback_file(c"paths_slow_heap", tap, &|tap: &Arc<Tap>, f| {
            writeln!(f, "{}", tap.long_paths.load(Relaxed))
        });
        dir.read_callback_file(c"session_overflows", tap, &|tap: &Arc<Tap>, f| {
            writeln!(f, "{}", tap.incomplete.load(Relaxed))
        });
        dir.read_write_callback_file(c"queue_depth_histogram", tap, &show_depths, &reset_depths);
    })
}
