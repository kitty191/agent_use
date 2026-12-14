//! Single-instance advisory lock scoped to a specific `data_dir`.
//! Independent data directories (such as isolated test runs) acquire separate
//! locks and can run in parallel without interfering with each other.
use anyhow::{Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_owner_pid(data_dir: &Path) -> Option<u32> {
        let lock_path = data_dir.join("agent-use.lock");
        let raw = fs::read_to_string(lock_path).ok()?;
        raw.trim().parse::<u32>().ok().filter(|&pid| pid > 0)
    }

    /// Tries to acquire an exclusive non-blocking lock on `<data_dir>/agent-use.lock`.
    /// Returns `Ok(Some(lock))` if acquired, or `Ok(None)` if another live process
    /// already holds the lock for this exact `data_dir`.
    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir)?;
        let lock_path = data_dir.join("agent-use.lock");
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("无法打开实例锁文件 {}", lock_path.display()))?;

        if !try_lock_exclusive(&file)? {
            return Ok(None);
        }

        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
        Ok(Some(Self {
            _file: file,
            path: lock_path,
        }))
    }
}

#[cfg(unix)]
fn try_lock_exclusive(file: &File) -> Result<bool> {
    use std::os::unix::io::AsRawFd;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock
        || matches!(err.raw_os_error(), Some(11) | Some(35))
    {
        return Ok(false);
    }
    Err(err).context("获取单实例文件锁失败")
}

#[cfg(windows)]
fn try_lock_exclusive(file: &File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut std::ffi::c_void,
    }
    extern "system" {
        fn LockFileEx(
            h_file: *mut std::ffi::c_void,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        event: std::ptr::null_mut(),
    };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as *mut std::ffi::c_void,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(33)) {
        return Ok(false);
    }
    Err(err).context("获取 Windows 单实例文件锁失败")
}

#[cfg(not(any(unix, windows)))]
fn try_lock_exclusive(_file: &File) -> Result<bool> {
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn single_instance_lock_blocks_same_dir_and_allows_separate_dirs() -> Result<()> {
        let dir1 = tempdir()?;
        let dir2 = tempdir()?;
        let lock1 = InstanceLock::try_acquire(dir1.path())?;
        assert!(lock1.is_some(), "first instance must acquire lock");
        let dup = InstanceLock::try_acquire(dir1.path())?;
        assert!(dup.is_none(), "second instance on same data_dir must be rejected");
        let lock2 = InstanceLock::try_acquire(dir2.path())?;
        assert!(lock2.is_some(), "independent data_dir must run in parallel");
        drop(lock1);
        let reacquired = InstanceLock::try_acquire(dir1.path())?;
        assert!(reacquired.is_some(), "lock must release cleanly on drop");
        Ok(())
    }
}
