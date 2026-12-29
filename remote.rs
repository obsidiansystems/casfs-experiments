// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The daemon that gets objects which are not in the cache.
//!
//! `docs/provider.md` describes the messages.
//!
//! There are two threads for each mount. One keeps the connection, and gives each answer to the
//! task that waits for it. The other sends what nobody waits for: which objects are new or in use,
//! and now and then the question how the daemon is doing.

use crate::{
    ffi::{
        self,
        Sysfs, //
    },
    hash::Hash,
    socket::Socket,
    vfs::Path, //
};
use core::{
    ffi::c_void,
    ptr::{
        null_mut,
        NonNull, //
    }, //
};
use kernel::{
    bindings,
    error::{
        from_err_ptr,
        to_result, //
    },
    new_condvar, new_mutex,
    prelude::*,
    rbtree::RBTree,
    seq_file::SeqFile,
    seq_print,
    str::{
        BStr,
        CString, //
    },
    sync::{
        atomic::{
            Atomic,
            Relaxed, //
        },
        Arc,
        Completion,
        CondVar,
        CondVarTimeoutResult,
        Mutex, //
    },
    task::Task,
    time::{
        msecs_to_jiffies,
        Instant,
        Jiffies,
        Monotonic, //
    },
};

/// The types of messages.
pub(crate) mod message {
    pub(crate) const FETCH_BLOB: u8 = 0x01;
    pub(super) const FETCH_BLOB_RESP: u8 = 0x02;
    pub(crate) const FETCH_TREE: u8 = 0x03;
    pub(super) const FETCH_TREE_RESP: u8 = 0x04;
    pub(crate) const FETCH_OBJECT: u8 = 0x05;
    pub(super) const FETCH_OBJECT_RESP: u8 = 0x06;
    pub(crate) const NEW_BLOB: u8 = 0x07;
    pub(crate) const NEW_TREE: u8 = 0x08;
    pub(crate) const NEW_OBJECT: u8 = 0x09;
    pub(crate) const FETCH_STAT: u8 = 0x0b;
    pub(super) const FETCH_STAT_RESP: u8 = 0x0c;
    pub(crate) const NOTIFY_USE: u8 = 0x0e;
    pub(crate) const FETCH_ARI: u8 = 0x17;
    pub(super) const FETCH_ARI_RESP: u8 = 0x18;
    pub(super) const CHECK_STATUS: u8 = 0x1b;
    pub(super) const CHECK_STATUS_RESP: u8 = 0x1c;

    /// All types, with what they are called in debugfs.
    pub(super) const NAMES: [(u8, &str); 16] = [
        (FETCH_BLOB, "fetch_blob"),
        (FETCH_BLOB_RESP, "fetch_blob_resp"),
        (FETCH_TREE, "fetch_tree"),
        (FETCH_TREE_RESP, "fetch_tree_resp"),
        (FETCH_OBJECT, "fetch_object"),
        (FETCH_OBJECT_RESP, "fetch_object_resp"),
        (NEW_BLOB, "new_blob"),
        (NEW_TREE, "new_tree"),
        (NEW_OBJECT, "new_object"),
        (FETCH_STAT, "fetch_stat"),
        (FETCH_STAT_RESP, "fetch_stat_resp"),
        (NOTIFY_USE, "notify_use"),
        (FETCH_ARI, "fetch_ari"),
        (FETCH_ARI_RESP, "fetch_ari_resp"),
        (CHECK_STATUS, "check_status"),
        (CHECK_STATUS_RESP, "check_status_resp"),
    ];

    pub(super) const COUNT: usize = 0x1d;
}

/// How often to ask for the status of the daemon.
const STATUS_INTERVAL_MS: i64 = 5000;

/// How long to wait before connecting again.
const RECONNECT_MS: u32 = 250;

/// How long to wait before sending again, and how often to try.
const SEND_INTERVAL_MS: u32 = 50;
const SEND_TRIES: u32 = 600;

/// The answer to a request.
#[derive(Clone, Copy)]
pub(crate) struct Answer {
    result: u8,
    /// These are only set in the answer to [`message::FETCH_STAT`].
    pub(crate) size: u64,
    pub(crate) mode: u32,
    pub(crate) is_blob: bool,
}

impl Answer {
    const SUCCESS: u8 = 0x01;
    const NOT_FOUND: u8 = 0x02;
    const FAILED: u8 = 0x03;

    fn new(result: u8) -> Self {
        Self {
            result,
            size: 0,
            mode: 0,
            is_blob: false,
        }
    }
}

/// A request that has not been answered.
#[pin_data]
struct Request {
    #[pin]
    answer: Mutex<Option<Answer>>,
    #[pin]
    answered: CondVar,
}

impl Request {
    fn answer(&self, answer: Answer) {
        *self.answer.lock() = Some(answer);
        self.answered.notify_all();
    }
}

struct Statistics {
    messages: [Atomic<u64>; message::COUNT],
    send_errors: Atomic<u64>,
    send_timeouts: Atomic<u64>,
    fetch_timeouts: Atomic<u64>,
    fetch_failures: Atomic<u64>,
}

impl Statistics {
    fn new() -> Self {
        Self {
            messages: core::array::from_fn(|_| Atomic::new(0)),
            send_errors: Atomic::new(0),
            send_timeouts: Atomic::new(0),
            fetch_timeouts: Atomic::new(0),
            fetch_failures: Atomic::new(0),
        }
    }

    fn reset(&self) {
        for count in &self.messages {
            count.store(0, Relaxed);
        }
        self.send_errors.store(0, Relaxed);
        self.send_timeouts.store(0, Relaxed);
        self.fetch_timeouts.store(0, Relaxed);
        self.fetch_failures.store(0, Relaxed);
    }
}

/// What the threads share.
#[pin_data]
struct Shared {
    /// The directory of the socket, and its name in there.
    ///
    /// A path of a socket can only have 107 bytes, and that of a cache can be longer. Threads of
    /// the kernel also do not have the root directory that a path would start from.
    dir: Path,
    name: KVec<u8>,
    #[pin]
    socket: Mutex<Option<Arc<Socket>>>,
    /// Is complete after connecting for the first time, with the result in `connect_error`.
    #[pin]
    tried: Completion,
    connect_error: Atomic<i32>,

    last_id: Atomic<u32>,
    #[pin]
    requests: Mutex<RBTree<u32, Arc<Request>>>,
    timeout: Jiffies,

    /// Messages that nobody waits for.
    #[pin]
    news: Mutex<KVec<(u8, Hash)>>,
    #[pin]
    news_changed: CondVar,

    /// 0 or a negative error number.
    status: Atomic<i32>,
    sysfs: *mut Sysfs,
    /// Set while unmounting.
    closing: Atomic<bool>,
    statistics: Statistics,
}

// SAFETY: `sysfs` can be used by any thread, and is valid for as long as the mount.
unsafe impl Send for Shared {}

// SAFETY: As above.
unsafe impl Sync for Shared {}

impl Shared {
    fn is_closing(&self) -> bool {
        self.closing.load(Relaxed)
    }

    fn set_status(&self, status: i32) {
        let old = self.status.xchg(status, Relaxed);
        if old != status && !self.is_closing() {
            // SAFETY: By the invariant of the mount this is valid.
            unsafe { ffi::casfs_sysfs_notify_upstream_status(self.sysfs) };
            pr_info!("the status of the daemon changed from {old} to {status}\n");
        }
    }

    /// Sends a message, and waits for space or a connection if there is none.
    fn send(&self, data: &[u8]) -> Result {
        for _ in 0..SEND_TRIES {
            let socket = self.socket.lock();
            if let Some(socket) = &*socket {
                match socket.send(data) {
                    Ok(()) => {
                        self.count(data[0]);
                        return Ok(());
                    }
                    Err(e) if e == EAGAIN => {}
                    Err(_) => {
                        // The thread that receives notices this, and connects again.
                        socket.shutdown();
                        self.statistics.send_errors.fetch_add(1, Relaxed);
                        return Err(EIO);
                    }
                }
            }
            drop(socket);

            if self.is_closing() {
                return Err(ESHUTDOWN);
            }
            // SAFETY: This is allowed to sleep, because locking the mutex is, too.
            unsafe { bindings::msleep_interruptible(SEND_INTERVAL_MS) };
            if kernel::current!().signal_pending() {
                return Err(ERESTARTSYS);
            }
        }
        self.statistics.send_timeouts.fetch_add(1, Relaxed);
        Err(ETIMEDOUT)
    }

    fn count(&self, kind: u8) {
        if let Some(count) = self.statistics.messages.get(usize::from(kind)) {
            count.fetch_add(1, Relaxed);
        }
    }

    /// Sends a request and waits for the answer.
    fn request(&self, kind: u8, data: &[u8]) -> Result<Answer> {
        let id = self.last_id.fetch_add(1, Relaxed).wrapping_add(1);
        let mut msg = KVec::with_capacity(5 + data.len(), GFP_KERNEL)?;
        msg.push(kind, GFP_KERNEL)?;
        msg.extend_from_slice(&id.to_le_bytes(), GFP_KERNEL)?;
        msg.extend_from_slice(data, GFP_KERNEL)?;

        let request = Arc::pin_init(
            pin_init!(Request {
                answer <- new_mutex!(None),
                answered <- new_condvar!(),
            }),
            GFP_KERNEL,
        )?;
        self.requests
            .lock()
            .try_create_and_insert(id, request.clone(), GFP_KERNEL)?;
        let answer = self.send(&msg).and_then(|()| self.wait(&request));
        // This is not there anymore if it was answered.
        drop(self.requests.lock().remove(&id));
        answer
    }

    fn wait(&self, request: &Request) -> Result<Answer> {
        let mut left = self.timeout;
        let mut answer = request.answer.lock();
        loop {
            if let Some(answer) = *answer {
                return Ok(answer);
            }
            if left == 0 {
                return Err(ETIMEDOUT);
            }
            left = match request
                .answered
                .wait_interruptible_timeout(&mut answer, left)
            {
                CondVarTimeoutResult::Woken { jiffies } => jiffies,
                CondVarTimeoutResult::Timeout => 0,
                CondVarTimeoutResult::Signal { .. } => return Err(ERESTARTSYS),
            };
        }
    }

    /// The thread that keeps the connection.
    fn receive(&self) {
        let mut buf = match self
            .enter_dir()
            .and_then(|()| Ok(KVec::from_elem(0, 1024, GFP_KERNEL)?))
        {
            Ok(buf) => buf,
            Err(e) => {
                self.connect_error.store(e.to_errno(), Relaxed);
                self.tried.complete_all();
                return;
            }
        };

        // Do not repeat the same message four times each second.
        let mut quiet = false;
        while !self.is_closing() {
            let socket =
                Socket::connect(&self.name).and_then(|socket| Ok(Arc::new(socket, GFP_KERNEL)?));
            let socket = match socket {
                Ok(socket) => socket,
                Err(e) => {
                    if !quiet {
                        pr_err!("cannot connect to the daemon: {e:?}\n");
                        quiet = true;
                    }
                    self.connect_error.store(e.to_errno(), Relaxed);
                    self.tried.complete_all();
                    // SAFETY: This is allowed to sleep.
                    unsafe { bindings::msleep_interruptible(RECONNECT_MS) };
                    continue;
                }
            };

            *self.socket.lock() = Some(socket.clone());
            // `drop()` of `Remote` sets this before it looks at the socket.
            if self.is_closing() {
                break;
            }
            pr_info!("connected to the daemon\n");
            quiet = false;
            self.set_status(0);
            self.tried.complete_all();

            let error = self.receive_from(&socket, &mut buf);
            *self.socket.lock() = None;
            if !self.is_closing() {
                pr_err!("lost the connection to the daemon: {error:?}\n");
            }
            // If the daemon sent something wrong, it is still there.
            if error != EPROTO {
                self.set_status(ENETDOWN.to_errno());
            }
            self.fail_requests();
        }
        *self.socket.lock() = None;
        self.tried.complete_all();
    }

    /// Makes `dir` the working directory of the current thread.
    fn enter_dir(&self) -> Result {
        // SAFETY: This is a thread of the kernel, which does not need to share this with others.
        // After that, nothing else uses it.
        unsafe {
            to_result(bindings::unshare_fs_struct())?;
            bindings::set_fs_pwd((*Task::current_raw()).fs, self.dir.as_ptr());
        }
        Ok(())
    }

    /// Receives messages until there is an error.
    fn receive_from(&self, socket: &Socket, buf: &mut [u8]) -> Error {
        let mut len = 0;
        loop {
            match socket.receive(&mut buf[len..]) {
                Ok(0) => return ECONNRESET,
                Ok(n) => len += n,
                Err(e) => return e,
            }
            let mut used = 0;
            loop {
                match self.handle(&buf[used..len]) {
                    Ok(0) => break,
                    Ok(n) => used += n,
                    Err(e) => return e,
                }
            }
            // Keep the start of a message that is not complete.
            buf.copy_within(used..len, 0);
            len -= used;
        }
    }

    /// Handles the first message in `data`. Returns its length, or 0 if it is not complete.
    fn handle(&self, data: &[u8]) -> Result<usize> {
        let Some(&kind) = data.first() else {
            return Ok(0);
        };
        let len = match kind {
            message::FETCH_BLOB_RESP
            | message::FETCH_TREE_RESP
            | message::FETCH_OBJECT_RESP
            | message::FETCH_ARI_RESP => 6,
            message::FETCH_STAT_RESP => 19,
            message::CHECK_STATUS_RESP => 10,
            _ => return Err(EPROTO),
        };
        let Some(data) = data.get(..len) else {
            return Ok(0);
        };
        self.count(kind);

        let id = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let mut answer = Answer::new(data[5]);
        match kind {
            message::CHECK_STATUS_RESP => {
                let error = i32::from_le_bytes([data[6], data[7], data[8], data[9]]);
                if answer.result == Answer::SUCCESS {
                    // Errors have a sign in some languages, but not in others.
                    self.set_status(-error.saturating_abs().min(bindings::MAX_ERRNO as i32));
                }
                return Ok(len);
            }
            message::FETCH_STAT_RESP => {
                let mut size = [0; 8];
                size.copy_from_slice(&data[6..14]);
                answer.size = u64::from_le_bytes(size);
                answer.mode = u32::from_le_bytes([data[14], data[15], data[16], data[17]]);
                answer.is_blob = data[18] == 0x01;
            }
            _ => {}
        }

        let request = self.requests.lock().remove(&id);
        if let Some(request) = request {
            request.answer(answer);
        } else if self.last_id.load(Relaxed).wrapping_sub(id) > u32::MAX / 2 {
            // Others were given up, because it took too long or there was a signal.
            pr_warn!("received an answer to {id:#x}, which was never sent\n");
        }
        Ok(len)
    }

    fn fail_requests(&self) {
        let requests = core::mem::replace(&mut *self.requests.lock(), RBTree::new());
        for request in requests.values() {
            request.answer(Answer::new(Answer::FAILED));
        }
    }

    /// The thread that sends what nobody waits for.
    fn report(&self) {
        let mut asked = Instant::<Monotonic>::now();
        loop {
            let until_status = STATUS_INTERVAL_MS - asked.elapsed().as_millis();
            let mut news = self.news.lock();
            if news.is_empty() && !self.is_closing() && until_status > 0 {
                let _ = self
                    .news_changed
                    .wait_interruptible_timeout(&mut news, msecs_to_jiffies(until_status as u32));
            }
            let batch = core::mem::replace(&mut *news, KVec::new());
            drop(news);

            for (kind, hash) in &batch {
                // Without a connection, this waits for one, unless this is unmounting.
                while self.send_news(*kind, hash).is_err() {
                    if self.is_closing() {
                        return;
                    }
                }
            }
            if self.is_closing() {
                return;
            }

            if asked.elapsed().as_millis() >= STATUS_INTERVAL_MS {
                asked = Instant::now();
                // Nobody waits for the answer to this, so the number does not matter.
                if self.socket.lock().is_some() {
                    let _ = self.send(&[message::CHECK_STATUS, 0, 0, 0, 0]);
                }
            }
        }
    }

    fn send_news(&self, kind: u8, hash: &Hash) -> Result {
        let mut msg = [0; 1 + size_of::<Hash>()];
        msg[0] = kind;
        msg[1..].copy_from_slice(hash.as_bytes());
        self.send(&msg)
    }
}

/// A thread of the kernel.
///
/// # Invariants
///
/// This owns a reference to the task.
struct Thread(NonNull<bindings::task_struct>);

// SAFETY: Threads can be stopped by any other thread.
unsafe impl Send for Thread {}

// SAFETY: There are no methods.
unsafe impl Sync for Thread {}

impl Thread {
    /// # Safety
    ///
    /// `shared` must be valid until this is dropped.
    unsafe fn new(
        name: &CStr,
        shared: *const Shared,
        main: unsafe extern "C" fn(*mut c_void) -> c_int,
    ) -> Result<Self> {
        // SAFETY: The arguments are valid.
        let task = from_err_ptr(unsafe {
            bindings::kthread_create_on_node(
                Some(main),
                shared.cast_mut().cast(),
                bindings::NUMA_NO_NODE,
                c"%s".as_char_ptr(),
                name.as_char_ptr(),
            )
        })?;
        // SAFETY: This is a new thread.
        unsafe {
            bindings::get_task_struct(task);
            bindings::wake_up_process(task);
        }
        // INVARIANT: The reference was just taken.
        NonNull::new(task).map(Self).ok_or(ENOMEM)
    }
}

impl Drop for Thread {
    /// Waits for the thread to end.
    fn drop(&mut self) {
        // SAFETY: By the type invariant this owns a reference.
        unsafe {
            bindings::kthread_stop(self.0.as_ptr());
            bindings::put_task_struct(self.0.as_ptr());
        }
    }
}

/// # Safety
///
/// `shared` must point to a `Shared`.
unsafe extern "C" fn receive_main(shared: *mut c_void) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { (*shared.cast::<Shared>()).receive() };
    0
}

/// # Safety
///
/// `shared` must point to a `Shared`.
unsafe extern "C" fn report_main(shared: *mut c_void) -> c_int {
    // SAFETY: The caller promises this.
    unsafe { (*shared.cast::<Shared>()).report() };
    0
}

/// A connection to the daemon.
pub(crate) struct Remote {
    shared: Arc<Shared>,
    /// These are `None` after they ended.
    receiver: Option<Thread>,
    reporter: Option<Thread>,
    debugfs: *mut bindings::dentry,
}

// SAFETY: The directory in debugfs can be removed by any thread.
unsafe impl Send for Remote {}

// SAFETY: As above.
unsafe impl Sync for Remote {}

impl Remote {
    /// Connects to the daemon.
    ///
    /// # Safety
    ///
    /// `sysfs` must be valid for as long as this exists, and `debugfs` must be a directory or null.
    pub(crate) unsafe fn new(
        socket: &CStr,
        timeout_ms: u32,
        sysfs: *mut Sysfs,
        debugfs: *mut bindings::dentry,
    ) -> Result<Self> {
        let path = socket.to_bytes();
        let split = path.iter().rposition(|c| *c == b'/').map_or(0, |i| i + 1);
        let (dir, name) = path.split_at(split);
        let dir = CString::try_from_fmt(fmt!("{}.", BStr::from_bytes(dir)))?;
        let dir = Path::open_dir(&dir)?;
        let mut name_vec = KVec::new();
        name_vec.extend_from_slice(name, GFP_KERNEL)?;

        let shared = Arc::pin_init(
            pin_init!(Shared {
                dir,
                name: name_vec,
                socket <- new_mutex!(None),
                tried <- Completion::new(),
                connect_error: Atomic::new(0),
                last_id: Atomic::new(0),
                requests <- new_mutex!(RBTree::new()),
                timeout: msecs_to_jiffies(timeout_ms).max(1),
                news <- new_mutex!(KVec::new()),
                news_changed <- new_condvar!(),
                status: Atomic::new(0),
                sysfs,
                closing: Atomic::new(false),
                statistics: Statistics::new(),
            }),
            GFP_KERNEL,
        )?;

        let mut this = Self {
            shared,
            receiver: None,
            reporter: None,
            debugfs: null_mut(),
        };
        let shared: *const Shared = &*this.shared;
        // SAFETY: `drop()` waits for the threads before it drops its reference.
        this.receiver = Some(unsafe { Thread::new(c"casfs_provider", shared, receive_main) }?);
        this.shared.tried.wait_for_completion();
        to_result(this.shared.connect_error.load(Relaxed))?;
        // SAFETY: As above.
        this.reporter = Some(unsafe { Thread::new(c"casfs_report", shared, report_main) }?);
        // SAFETY: `drop()` removes this before it drops its reference.
        this.debugfs = unsafe { create_debugfs(debugfs, shared) };
        Ok(this)
    }

    /// Returns the last error that the daemon reported, or the one from losing the connection.
    pub(crate) fn status(&self) -> Result {
        to_result(self.shared.status.load(Relaxed))
    }

    /// Makes a request, for which there are at most a few kilobytes of `data`. `target` is what to
    /// call it if this fails.
    pub(crate) fn request(
        &self,
        kind: u8,
        data: &[u8],
        target: &dyn kernel::fmt::Display,
    ) -> Result<Answer> {
        let statistics = &self.shared.statistics;
        match self.shared.request(kind, data) {
            Ok(answer) => match answer.result {
                Answer::SUCCESS => Ok(answer),
                Answer::NOT_FOUND => Err(ENOENT),
                _ => {
                    statistics.fetch_failures.fetch_add(1, Relaxed);
                    pr_warn!("the daemon failed to get {target}\n");
                    Err(EIO)
                }
            },
            Err(e) => {
                if e == ETIMEDOUT {
                    statistics.fetch_timeouts.fetch_add(1, Relaxed);
                    pr_warn!("the daemon took too long to get {target}\n");
                }
                Err(e)
            }
        }
    }

    /// Tells the daemon about an object, without waiting for that.
    pub(crate) fn report(&self, kind: u8, hash: &Hash) {
        // This can be called while holding locks that freeing memory might need.
        let queued = self.shared.news.lock().push((kind, *hash), GFP_NOWAIT);
        if queued.is_ok() {
            self.shared.news_changed.notify_all();
        } else {
            let _ = self.shared.send_news(kind, hash);
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // SAFETY: This is null or a directory that `new()` created.
        unsafe { bindings::debugfs_remove(self.debugfs) };

        {
            // With the lock, the thread cannot start to wait in between.
            let _news = self.shared.news.lock();
            self.shared.closing.store(true, Relaxed);
        }
        self.shared.news_changed.notify_all();
        // If there is a connection, this sends what is left.
        self.reporter = None;

        if let Some(socket) = &*self.shared.socket.lock() {
            socket.shutdown();
        }
        self.receiver = None;
    }
}

/// # Safety
///
/// `parent` must be a directory or null, and `shared` must be valid until the result is removed.
unsafe fn create_debugfs(
    parent: *mut bindings::dentry,
    shared: *const Shared,
) -> *mut bindings::dentry {
    if parent.is_null() {
        return null_mut();
    }
    // SAFETY: The arguments are valid. The functions of debugfs accept errors of each other.
    unsafe {
        let dir = bindings::debugfs_create_dir(c"provider".as_char_ptr(), parent);
        bindings::debugfs_create_file_full(
            c"message_stats".as_char_ptr(),
            0o644,
            dir,
            shared.cast_mut().cast(),
            core::ptr::null(),
            &STATISTICS_OPS.0,
        );
        dir
    }
}

/// The operations are only read, but they contain pointers, so Rust does not let threads share them.
struct FileOperations(bindings::file_operations);

// SAFETY: This is never changed.
unsafe impl Sync for FileOperations {}

static STATISTICS_OPS: FileOperations = FileOperations(bindings::file_operations {
    open: Some(statistics_open),
    read: Some(bindings::seq_read),
    write: Some(statistics_reset),
    llseek: Some(bindings::seq_lseek),
    release: Some(bindings::single_release),
    // SAFETY: Zero is valid for all of the members.
    ..unsafe { core::mem::zeroed() }
});

/// # Safety
///
/// This must be called for a file of [`create_debugfs`].
unsafe extern "C" fn statistics_open(
    inode: *mut bindings::inode,
    file: *mut bindings::file,
) -> c_int {
    // SAFETY: The caller promises this, so the inode has a pointer to a `Shared`.
    unsafe { bindings::single_open(file, Some(statistics_show), (*inode).i_private) }
}

/// # Safety
///
/// This must be called for a file that [`statistics_open`] opened.
unsafe extern "C" fn statistics_show(m: *mut bindings::seq_file, _: *mut c_void) -> c_int {
    // SAFETY: The caller promises this. The `Shared` is valid for as long as the file exists.
    let (m, statistics) = unsafe {
        let shared = (*m).private.cast::<Shared>();
        (SeqFile::from_raw(m), &(*shared).statistics)
    };

    seq_print!(m, "--- CASFS Provider Protocol Wire Audit ---\n");
    for (kind, name) in message::NAMES {
        let count = statistics.messages[usize::from(kind)].load(Relaxed);
        seq_print!(m, "{name:<22} (0x{kind:02x}) : {count}\n");
    }
    seq_print!(m, "\n--- CASFS Provider Error Counters ---\n");
    for (name, count) in [
        ("send_err_comm", &statistics.send_errors),
        ("send_err_timeout", &statistics.send_timeouts),
        ("fetch_timeouts", &statistics.fetch_timeouts),
        ("fetch_failures", &statistics.fetch_failures),
    ] {
        seq_print!(m, "{name:<22} : {}\n", count.load(Relaxed));
    }
    0
}

/// # Safety
///
/// This must be called for a file that [`statistics_open`] opened.
unsafe extern "C" fn statistics_reset(
    file: *mut bindings::file,
    _: *const c_char,
    count: usize,
    _: *mut bindings::loff_t,
) -> isize {
    // SAFETY: The caller promises this.
    unsafe {
        let m = (*file).private_data.cast::<bindings::seq_file>();
        (*(*m).private.cast::<Shared>()).statistics.reset();
    }
    count as isize
}
