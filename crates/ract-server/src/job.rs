//! The Windows Job Object a worker runs in. It ends the worker, and any process the app started, when the supervisor lets go
//! of it, however the supervisor ends; and it holds the worker to its memory limit, and the job as a whole, with what the app
//! started, to twice that and to `MAX_PROCESSES` processes. Other systems have neither: there a worker ends when its stdin
//! closes, and has no limit.

use std::io;
#[cfg(windows)]
use std::os::windows::io::BorrowedHandle;

#[cfg(not(windows))]
pub struct Job;

#[cfg(not(windows))]
impl Job {
    pub fn new(_memory: usize) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn over_memory(&self) -> bool {
        false
    }
}

/// The most processes a job holds at once, the worker among them. An app may start some: `native_open_external` runs
/// `rundll32`, which starts the user's browser, and a browser is many processes. Past this they do not start.
#[cfg(windows)]
const MAX_PROCESSES: u32 = 32;

#[cfg(windows)]
pub struct Job {
    /// The process ID of the worker, 0 before it has one.
    worker: u32,
    port: std::os::windows::io::OwnedHandle,
    /// Closed last by the drop, which kills what is in the job.
    job: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl Job {
    /// A job with nothing in it. `memory` is the most each process in it may commit, in bytes, and half of what they may
    /// commit all together; 0 sets no limit.
    pub fn new(memory: usize) -> io::Result<Self> {
        use std::ffi::c_void;
        use std::mem::size_of;
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectAssociateCompletionPortInformation,
            JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        };
        use windows::Win32::System::IO::CreateIoCompletionPort;

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = MAX_PROCESSES;
        if memory > 0 {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY;
            limits.ProcessMemoryLimit = memory;
            limits.JobMemoryLimit = memory.saturating_mul(2);
        }
        // SAFETY: each handle is owned as soon as it exists, and each structure is passed with its own size.
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null())?;
            let owned_job = OwnedHandle::from_raw_handle(job.0);
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            // The system says here that an allocation was refused. The process may outlive one, so it is not told by its end.
            let port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, HANDLE::default(), 0, 1)?;
            let owned_port = OwnedHandle::from_raw_handle(port.0);
            let notify = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: std::ptr::null_mut(), CompletionPort: port };
            SetInformationJobObject(
                job,
                JobObjectAssociateCompletionPortInformation,
                (&raw const notify).cast::<c_void>(),
                size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            )?;
            Ok(Self { worker: 0, port: owned_port, job: owned_job })
        }
    }

    /// Puts `worker`, whose process ID is `id`, in the job.
    pub fn hold(&mut self, worker: BorrowedHandle<'_>, id: u32) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;

        // SAFETY: both handles are open.
        unsafe { AssignProcessToJobObject(HANDLE(self.job.as_raw_handle()), HANDLE(worker.as_raw_handle())) }?;
        self.born_in(id);
        Ok(())
    }

    /// Says that the process `id` is the worker, which was started in the job.
    pub fn born_in(&mut self, id: u32) {
        self.worker = id;
    }

    /// For a process to be started in the job.
    pub fn as_handle(&self) -> BorrowedHandle<'_> {
        std::os::windows::io::AsHandle::as_handle(&self.job)
    }

    /// Whether the worker has been refused memory since the last call, by its own limit or by the job's. What the app started
    /// may be refused too, and that does not end the session.
    pub fn over_memory(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::GetQueuedCompletionStatus;

        /// `JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT` and `JOB_OBJECT_MSG_JOB_MEMORY_LIMIT` of winnt.h. `about` is the ID of the
        /// process that was refused.
        const PROCESS_MEMORY_LIMIT: u32 = 9;
        const JOB_MEMORY_LIMIT: u32 = 10;
        let (mut message, mut key, mut about) = (0, 0, std::ptr::null_mut());
        // SAFETY: the port is open for as long as `self`, and the call only writes to the three places. It does not wait.
        while unsafe {
            GetQueuedCompletionStatus(HANDLE(self.port.as_raw_handle()), &mut message, &mut key, &mut about, 0).is_ok()
        } {
            if matches!(message, PROCESS_MEMORY_LIMIT | JOB_MEMORY_LIMIT) && about as usize == self.worker as usize {
                return true;
            }
        }
        false
    }
}
