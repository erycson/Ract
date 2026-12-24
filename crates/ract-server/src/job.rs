//! The Windows Job Object a worker runs in. It ends the worker, and any process the app started, when the supervisor lets go
//! of it, however the supervisor ends; and it holds the worker to its memory limit. Other systems have neither: there a
//! worker ends when its stdin closes, and has no limit.

use std::io;
use std::process::Child;

#[cfg(not(windows))]
pub struct Job;

#[cfg(not(windows))]
impl Job {
    pub fn hold(_child: &Child, _memory: usize) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn over_memory(&self) -> bool {
        false
    }
}

#[cfg(windows)]
pub struct Job {
    port: std::os::windows::io::OwnedHandle,
    /// Closed last by the drop, which kills what is in the job.
    _job: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl Job {
    /// Puts `child` in a job of its own. `memory` is the most each process in it may commit, in bytes, or 0 for no limit.
    pub fn hold(child: &Child, memory: usize) -> io::Result<Self> {
        use std::ffi::c_void;
        use std::mem::size_of;
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectAssociateCompletionPortInformation,
            JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        };
        use windows::Win32::System::IO::CreateIoCompletionPort;

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if memory > 0 {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.ProcessMemoryLimit = memory;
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
            AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))?;
            Ok(Self { port: owned_port, _job: owned_job })
        }
    }

    /// Whether a process in the job has been refused memory since the last call.
    pub fn over_memory(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::GetQueuedCompletionStatus;

        /// `JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT` of winnt.h.
        const PROCESS_MEMORY_LIMIT: u32 = 9;
        let (mut message, mut key, mut about) = (0, 0, std::ptr::null_mut());
        // SAFETY: the port is open for as long as `self`, and the call only writes to the three places. It does not wait.
        while unsafe {
            GetQueuedCompletionStatus(HANDLE(self.port.as_raw_handle()), &mut message, &mut key, &mut about, 0).is_ok()
        } {
            if message == PROCESS_MEMORY_LIMIT {
                return true;
            }
        }
        false
    }
}
