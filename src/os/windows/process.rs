//! Child trees as Job Objects: the child starts suspended, joins a job that
//! kills every member when its handle closes, then runs; `kill_tree`
//! terminates the job, grandchildren included, as a process group kill does
//! on Unix.
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{
    Child,
    Command,
    ExitStatus,
    Stdio,
};
use std::{
    io,
    mem,
    ptr,
};

use windows_sys::Win32::Foundation::{
    CloseHandle,
    HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot,
    TH32CS_SNAPTHREAD,
    THREADENTRY32,
    Thread32First,
    Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject,
    CreateJobObjectW,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation,
    SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW,
    CREATE_SUSPENDED,
    OpenThread,
    ResumeThread,
    THREAD_SUSPEND_RESUME,
};

use super::super::{
    ProcessTree,
    Spawned,
};

/// The exit code of processes `kill_tree` terminates.
const KILLED: u32 = 1;

/// An owned kernel handle, closed on drop.
pub(super) struct Handle(HANDLE);
impl Handle {
    /// `raw`, or the last OS error when it is null or invalid.
    pub(super) fn new(raw: HANDLE) -> io::Result<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
    /// The handle, still owned by `self`.
    pub(super) fn raw(&self) -> HANDLE {
        self.0
    }
}
impl std::fmt::Debug for Handle {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        write!(f, "Handle({:p})", self.0)
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned, valid and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}
// SAFETY: kernel handles may be used and closed from any thread.
unsafe impl Send for Handle {}

/// A child in a kill-on-close job; dropping it ends whatever still runs.
struct JobTree {
    child: Child,
    job: Handle,
}
impl ProcessTree for JobTree {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }
    fn kill_tree(&mut self) {
        // SAFETY: `job` is a valid job handle with JOB_OBJECT_TERMINATE.
        unsafe { TerminateJobObject(self.job.0, KILLED) };
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn spawn_tree(mut command: Command) -> io::Result<Spawned> {
    let job = kill_on_close_job()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    // SAFETY: both handles are valid; the child's stays open while `child`
    // lives.
    let assigned = unsafe {
        AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE)
    };
    let started = if assigned == 0 {
        Err(io::Error::last_os_error())
    }
    else {
        resume(child.id())
    };
    if let Err(error) = started {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    Ok(Spawned {
        tree: Box::new(JobTree { child, job }),
        stdout,
        stderr,
    })
}

/// An unnamed job that kills its processes when its last handle closes.
fn kill_on_close_job() -> io::Result<Handle> {
    // SAFETY: null attributes and name create an unnamed job with default
    // security.
    let job =
        Handle::new(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `limits` is the structure the information class names, of the
    // size passed, and outlives the call.
    let set = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Resumes the threads of suspended process `pid`: the one main thread
/// `CREATE_SUSPENDED` leaves, which `std` does not expose.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: a thread snapshot takes no pointers.
    let snapshot =
        Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = 0;
    // SAFETY: `entry` is a THREADENTRY32 with `dwSize` set, as both calls
    // require.
    let mut more = unsafe { Thread32First(snapshot.0, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes no pointers.
            let thread = Handle::new(unsafe {
                OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID)
            })?;
            // SAFETY: `thread` was opened with THREAD_SUSPEND_RESUME.
            if unsafe { ResumeThread(thread.0) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed += 1;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.0, &mut entry) } != 0;
    }
    if resumed == 0 {
        return Err(io::Error::other(format!(
            "process {pid} has no thread to resume"
        )));
    }
    Ok(())
}
