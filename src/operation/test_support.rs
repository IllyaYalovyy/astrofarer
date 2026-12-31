//! Fixtures shared by the tests of file operations.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::{TempDir, tempdir_in};

/// A folder on another device than `beside`, so that a move between them has to copy.
///
/// Fails instead of skipping: a test that needs two devices proves nothing on one.
pub(crate) fn dir_on_another_device(beside: &Path) -> TempDir {
    let dir = tempdir_in("/dev/shm").expect("this test needs a writable /dev/shm");
    assert_ne!(
        fs::metadata(beside).unwrap().dev(),
        fs::metadata(dir.path()).unwrap().dev(),
        "this test needs the temporary directory and /dev/shm on different devices"
    );
    dir
}

/// A folder on a drive of its own that ignores case, for a private mount namespace.
#[cfg(target_os = "linux")]
pub(crate) fn case_insensitive_drive(at: &Path) -> std::path::PathBuf {
    let run = |program: &str, args: &[&str]| {
        let status = std::process::Command::new(program)
            .args(args)
            .arg(at)
            .status();
        assert!(status.unwrap().success(), "{program}");
    };
    run("mount", &["-t", "tmpfs", "-o", "size=1m,casefold", "tmpfs"]);
    run("chattr", &["+F"]);
    at.to_path_buf()
}

/// A mounted drive that never answers. Dropping it fails what waits for it.
#[cfg(target_os = "linux")]
pub(crate) struct SilentDrive {
    device: Arc<Mutex<Option<fs::File>>>,
    /// Whether the drive was given up to free a thread that waited for it
    gave_up: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl SilentDrive {
    /// Mounts a FUSE file system over the folder `at` that no process serves. A thread that waits
    /// for it cannot be interrupted, so it is given up after `patience`.
    pub(crate) fn mount(at: &Path, patience: Duration) -> Self {
        let device = fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/fuse")
            .unwrap();
        let options = format!(
            "fd={},rootmode=40000,user_id=0,group_id=0",
            device.as_raw_fd()
        );
        let options = std::ffi::CString::new(options).unwrap();
        let at = std::ffi::CString::new(at.as_os_str().as_bytes()).unwrap();
        // SAFETY: the pointers are to NUL-terminated strings that outlive the call.
        let mounted = unsafe {
            libc::mount(
                c"silent".as_ptr(),
                at.as_ptr(),
                c"fuse".as_ptr(),
                0,
                options.as_ptr().cast(),
            )
        };
        assert_eq!(mounted, 0, "{}", std::io::Error::last_os_error());
        let drive = Self {
            device: Arc::new(Mutex::new(Some(device))),
            gave_up: Arc::default(),
        };
        let (device, gave_up) = (drive.device.clone(), drive.gave_up.clone());
        std::thread::spawn(move || {
            std::thread::sleep(patience);
            if device.lock().unwrap().take().is_some() {
                gave_up.store(true, Ordering::Relaxed);
            }
        });
        drive
    }

    pub(crate) fn gave_up(&self) -> bool {
        self.gave_up.load(Ordering::Relaxed)
    }
}

#[cfg(target_os = "linux")]
impl Drop for SilentDrive {
    fn drop(&mut self) {
        self.device.lock().unwrap().take();
    }
}
