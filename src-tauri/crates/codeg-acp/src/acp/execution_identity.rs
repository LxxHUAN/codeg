//! Recover ACP driver ownership after the host's runtime lease is released.

use std::io;

use serde::{Deserialize, Serialize};

use crate::{app_error::AppCommandError, computer::procinfo::process_start};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ExecutionIdentity {
    pid: u32,
    start_stamp: u64,
}

impl ExecutionIdentity {
    pub fn capture(pid: u32) -> Result<Option<Self>, AppCommandError> {
        if pid == 0 {
            return Ok(None);
        }
        let start_stamp = process_start(pid).ok_or_else(|| {
            AppCommandError::io_error("Could not identify the ACP driver process")
        })?;
        Ok(Some(Self { pid, start_stamp }))
    }

    /// Call only after proving the owning runtime is gone. A live driver
    /// with the same process identity can outlive the host's lock.
    pub async fn reconcile_release(self) -> Result<bool, AppCommandError> {
        self.reconcile(false).await
    }

    /// The pre-workspace-lease room recovery path owns its orphan cleanup.
    pub async fn reap_unleased_orphan(self) -> Result<bool, AppCommandError> {
        self.reconcile(true).await
    }

    async fn reconcile(self, reap: bool) -> Result<bool, AppCommandError> {
        if self.pid == 0 || self.start_stamp == 0 {
            return Ok(false);
        }
        tokio::task::spawn_blocking(move || self.reconcile_blocking(reap))
            .await
            .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
            .map_err(AppCommandError::io)
    }

    #[cfg(windows)]
    fn reconcile_blocking(self, reap: bool) -> io::Result<bool> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{
                OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE,
            },
        };

        // Opening a handle pins the pid while checking and terminating the
        // tree. A recycled pid is never a termination target.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                self.pid,
            )
        };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(true)
            } else {
                Err(error)
            };
        }
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let wait = |ms| match unsafe { WaitForSingleObject(process.as_raw_handle(), ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        };
        if wait(0)? {
            return Ok(true);
        }
        let start = process_start(self.pid)
            .ok_or_else(|| io::Error::other("Could not recheck the ACP process identity"))?;
        if start != self.start_stamp {
            return Ok(true);
        }
        if !reap {
            return Ok(false);
        }
        if let Err(error) = crate::process_tree::blocking::kill_tree(self.pid) {
            tracing::warn!(target: "codeg_lib::acp::execution_identity", pid = self.pid, %error, "Could not terminate orphaned ACP process tree");
        }
        wait(500)
    }

    #[cfg(unix)]
    fn reconcile_blocking(self, _reap: bool) -> io::Result<bool> {
        if let Some(start) = process_start(self.pid) {
            return Ok(start != self.start_stamp);
        }
        // No signal is sent. An unreadable process is not release evidence.
        let pid = libc::pid_t::try_from(self.pid).map_err(io::Error::other)?;
        if unsafe { libc::kill(pid, 0) } == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(true)
        } else {
            Err(error)
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn reconcile_blocking(self, _reap: bool) -> io::Result<bool> {
        Ok(process_start(self.pid).is_some_and(|start| start != self.start_stamp))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delegation_orphan_reconciliation_checks_identity_before_termination() {
        let mut child = tokio::process::Command::new("ping.exe")
            .args(["-n", "25", "127.0.0.1"])
            .creation_flags(0x08000000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let identity = ExecutionIdentity::capture(child.id().unwrap())
            .unwrap()
            .unwrap();
        let recycled = ExecutionIdentity {
            start_stamp: identity.start_stamp ^ 1,
            ..identity
        };
        assert!(recycled.reconcile_release().await.unwrap());
        assert!(child.try_wait().unwrap().is_none());
        assert!(!identity.reconcile_release().await.unwrap());
        assert!(child.try_wait().unwrap().is_none());
        let _ = identity.reap_unleased_orphan().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(identity.reconcile_release().await.unwrap());
    }
}
