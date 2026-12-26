//! Fixtures shared by the tests of file operations.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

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
