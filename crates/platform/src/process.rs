//! A running command's process group: signalling it, and identifying its leader exactly.
//! On Windows, which has neither process groups nor signals, the group is a Job Object named
//! after the leader's pid, and every signal terminates the job.

#[cfg(windows)]
pub use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// A signal that asks a process group to stop, from politest to forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

/// The process group led by `pid` (the job named after it on Windows). Each supervised
/// command leads its own group, so signals reach everything it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessGroup {
    pub pid: u32,
}

impl ProcessGroup {
    /// Signals every process in the group. A group that's already gone isn't an error.
    #[cfg(unix)]
    pub fn signal(self, signal: Signal) -> std::io::Result<()> {
        use rustix::process::{Signal as Unix, kill_process_group};

        let signal = match signal {
            Signal::Interrupt => Unix::INT,
            Signal::Terminate => Unix::TERM,
            Signal::Kill => Unix::KILL,
        };

        match kill_process_group(self.leader()?, signal) {
            Ok(()) => Ok(()),
            Err(e) if e == rustix::io::Errno::SRCH => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Terminates every process in the job: Windows has no polite stop for arbitrary
    /// console programs. A job that's already gone isn't an error.
    #[cfg(windows)]
    pub fn signal(self, _signal: Signal) -> std::io::Result<()> {
        use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
        use windows_sys::Win32::System::JobObjects::{OpenJobObjectW, TerminateJobObject};
        use windows_sys::Win32::System::SystemServices::JOB_OBJECT_TERMINATE;

        let name = self.job_name();
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call.
        #[allow(unsafe_code)]
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_TERMINATE, 0, name.as_ptr()) };
        if job.is_null() {
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(code) if code == ERROR_FILE_NOT_FOUND as i32 => Ok(()),
                _ => Err(e),
            };
        }
        let job = owned(job);

        // SAFETY: `job` is a live handle opened with JOB_OBJECT_TERMINATE.
        #[allow(unsafe_code)]
        let terminated = unsafe { TerminateJobObject(raw(&job), 1) };
        match terminated {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Puts the just-started leader in a new job named after its pid, so `signal` reaches
    /// everything it starts. Processes it starts before this call returns stay outside, a
    /// window of the leader's first instructions.
    #[cfg(windows)]
    pub fn adopt(self, process: std::os::windows::io::BorrowedHandle<'_>) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let process = process.as_raw_handle();
        let name = self.job_name();
        // SAFETY: a null security descriptor is allowed, and `name` is a NUL-terminated
        // UTF-16 string that outlives the call.
        #[allow(unsafe_code)]
        let job = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = owned(job);

        // SAFETY: both handles are live for the call.
        #[allow(unsafe_code)]
        let assigned = unsafe { AssignProcessToJobObject(raw(&job), process) };
        if assigned == 0 {
            return Err(std::io::Error::last_os_error());
        }

        // A job's name lasts only while a handle to it is open, so the leader holds one:
        // `signal` finds the job for as long as the leader runs, even from a later supervisor.
        let mut copy = std::ptr::null_mut();
        // SAFETY: all three handles are live, and `copy` is writable. The copy belongs to the
        // leader and closes when it exits.
        #[allow(unsafe_code)]
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                raw(&job),
                process,
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        match duplicated {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    #[cfg(windows)]
    fn job_name(self) -> Vec<u16> {
        format!("Local\\hame-job-{}", self.pid)
            .encode_utf16()
            .chain([0])
            .collect()
    }

    /// Whether the group's leader still exists.
    #[cfg(unix)]
    pub fn is_alive(self) -> bool {
        self.leader()
            .is_ok_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }

    #[cfg(windows)]
    pub fn is_alive(self) -> bool {
        use windows_sys::Win32::Foundation::STILL_ACTIVE;
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;

        let Some(process) = self.open_leader() else {
            return false;
        };
        let mut code = 0u32;
        // SAFETY: `process` is a live handle with query rights, and `code` is writable.
        #[allow(unsafe_code)]
        let read = unsafe { GetExitCodeProcess(raw(&process), &mut code) };

        read != 0 && code == STILL_ACTIVE as u32
    }

    /// The leader, opened to query it, if it still exists.
    #[cfg(windows)]
    fn open_leader(self) -> Option<std::os::windows::io::OwnedHandle> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // SAFETY: plain call; a null result means no such process we can open.
        #[allow(unsafe_code)]
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, self.pid) };

        (!process.is_null()).then(|| owned(process))
    }

    /// The OS's start time for the leader, as `ps` reports it. With the pid it names one
    /// exact process, never a later one that reused the pid.
    #[cfg(unix)]
    pub fn start_marker(self) -> Option<String> {
        use std::process::{Command, Stdio};

        let output = Command::new("ps")
            .args(["-o", "lstart=", "-p", &self.pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let marker = String::from_utf8_lossy(&output.stdout).trim().to_string();

        (!marker.is_empty()).then_some(marker)
    }

    /// The leader's creation time, in 100 ns ticks. With the pid it names one exact process,
    /// never a later one that reused the pid.
    #[cfg(windows)]
    pub fn start_marker(self) -> Option<String> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;

        let process = self.open_leader()?;
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: `process` is a live handle with query rights; the four out-params are
        // writable.
        #[allow(unsafe_code)]
        let read = unsafe {
            GetProcessTimes(
                raw(&process),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };

        (read != 0).then(|| {
            ((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
                .to_string()
        })
    }

    #[cfg(unix)]
    fn leader(self) -> std::io::Result<rustix::process::Pid> {
        i32::try_from(self.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .ok_or_else(|| std::io::Error::other(format!("invalid pid {}", self.pid)))
    }
}

/// Takes ownership of a handle the OS just returned, so it's closed when dropped.
#[cfg(windows)]
fn owned(handle: windows_sys::Win32::Foundation::HANDLE) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;

    // SAFETY: the caller passes a valid handle it owns and doesn't use or close otherwise.
    #[allow(unsafe_code)]
    unsafe {
        std::os::windows::io::OwnedHandle::from_raw_handle(handle)
    }
}

#[cfg(windows)]
fn raw(handle: &std::os::windows::io::OwnedHandle) -> windows_sys::Win32::Foundation::HANDLE {
    use std::os::windows::io::AsRawHandle;

    handle.as_raw_handle()
}
