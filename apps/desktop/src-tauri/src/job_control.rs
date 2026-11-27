use super::{err, Result};
use std::{ffi::c_void, io, mem::size_of, os::windows::io::AsRawHandle, ptr, sync::Mutex};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    },
};

pub(super) struct JobControl {
    handle: usize,
    stopped: Mutex<bool>,
}

impl JobControl {
    pub(super) fn new() -> Result<Self> {
        // An unnamed, non-inheritable job belongs only to this classroom run.
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if handle.is_null() {
            return Err(err(io::Error::last_os_error()));
        }
        let control = Self {
            handle: handle as usize,
            stopped: Mutex::new(false),
        };
        let mut settings = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        settings.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let result = unsafe {
            SetInformationJobObject(
                control.handle(),
                JobObjectExtendedLimitInformation,
                (&settings as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if result == 0 {
            return Err(err(io::Error::last_os_error()));
        }
        Ok(control)
    }

    fn handle(&self) -> HANDLE {
        self.handle as HANDLE
    }

    pub(super) fn attach(&self, child: &impl AsRawHandle) -> Result<()> {
        let stopped = self.stopped.lock().map_err(err)?;
        if *stopped {
            return Err("已终止".into());
        }
        if unsafe { AssignProcessToJobObject(self.handle(), child.as_raw_handle()) } == 0 {
            return Err(err(io::Error::last_os_error()));
        }
        Ok(())
    }

    pub(super) fn stop(&self) -> Result<()> {
        let mut stopped = self.stopped.lock().map_err(err)?;
        if !*stopped && unsafe { TerminateJobObject(self.handle(), 1) } == 0 {
            return Err(err(io::Error::last_os_error()));
        }
        *stopped = true;
        Ok(())
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.lock().map(|stopped| *stopped).unwrap_or(true)
    }

    pub(super) fn check(&self) -> Result<()> {
        if self.is_stopped() {
            Err("已终止".into())
        } else {
            Ok(())
        }
    }
}

impl Drop for JobControl {
    fn drop(&mut self) {
        // Closing the final handle also cleans up any subprocess the Worker left behind.
        unsafe { CloseHandle(self.handle()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::windows::process::CommandExt,
        path::Path,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };

    #[test]
    fn stopping_the_job_terminates_the_workers_subprocess() {
        let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/python.exe");
        if !runtime.is_file() {
            return;
        }
        let control = JobControl::new().unwrap();
        let mut worker = Command::new(runtime)
            .args(["-B", "-c", "import subprocess, sys, time; sys.stdin.readline(); child = subprocess.Popen([sys.executable, '-B', '-c', 'import time; time.sleep(60)']); print(child.pid, flush=True); time.sleep(60)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(0x08000000)
            .spawn()
            .unwrap();
        control.attach(&worker).unwrap();
        worker.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let mut pid = String::new();
        BufReader::new(worker.stdout.take().unwrap())
            .read_line(&mut pid)
            .unwrap();
        let child = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.trim().parse().unwrap()) };
        assert!(!child.is_null());
        control.stop().unwrap();
        assert!(!worker.wait().unwrap().success());
        let exited = unsafe { WaitForSingleObject(child, 2_000) };
        unsafe { CloseHandle(child) };
        assert_eq!(exited, WAIT_OBJECT_0);
    }
}
