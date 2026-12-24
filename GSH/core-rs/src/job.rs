//! Windows Job Object guard so spawned helper (`gsh-windows.exe`) and temporary
//! Chromium/Edge processes terminate automatically when the host process exits.
use std::process::Child;

#[cfg(windows)]
mod imp {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::Child,
        ptr::null,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct JobGroup {
        handle: OwnedHandle,
    }

    // SAFETY: Win32 job object handles are thread-safe kernel handles.
    unsafe impl Send for JobGroup {}
    unsafe impl Sync for JobGroup {}

    impl JobGroup {
        pub fn new() -> io::Result<Self> {
            unsafe {
                let job = CreateJobObjectW(null(), null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let handle = OwnedHandle::from_raw_handle(job);
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of_val(&limits) as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self { handle })
            }
        }

        pub fn assign(&self, child: &Child) {
            unsafe {
                let _ = AssignProcessToJobObject(self.handle.as_raw_handle(), child.as_raw_handle());
            }
        }

        pub fn assign_handle(&self, process: &OwnedHandle) {
            unsafe {
                let _ =
                    AssignProcessToJobObject(self.handle.as_raw_handle(), process.as_raw_handle());
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::{io, process::Child};

    pub struct JobGroup;

    impl JobGroup {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }
        pub fn assign(&self, _child: &Child) {}
    }
}

pub use imp::JobGroup;

pub fn assign_opt(job: Option<&JobGroup>, child: &Child) {
    if let Some(j) = job {
        j.assign(child);
    }
}
