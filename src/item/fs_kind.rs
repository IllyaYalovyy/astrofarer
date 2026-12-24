use rustc_hash::FxHashMap;
use std::fs::Metadata;
use std::sync::{LazyLock, PoisonError, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsKind {
    Local,
    Remote,
    Gvfs,
}

impl FsKind {
    /// Kind of a filesystem from its type in the mount table.
    pub fn from_fs_type(fs_type: &str) -> FsKind {
        match fs_type {
            // SMB/CIFS variants
            "cifs" | "smb" | "smb2" | "smb3" | "smbfs" => FsKind::Remote,

            // NFS variants
            "nfs" | "nfs4" => FsKind::Remote,

            // FUSE-based remote filesystems
            "fuse.rclone" | "fuse.sshfs" | "fuse.davfs2" | "fuse.ceph" | "fuse.glusterfs"
            | "fuse.s3fs" | "fuse.goofys" | "fuse.gcsfuse" | "fuse.afp" | "fuse.afpfs"
            | "fuse.onedriver" => FsKind::Remote,

            // Other network protocols
            "afs" | "coda" | "ncpfs" | "davfs" | "davfs2" | "shfs" => FsKind::Remote,

            // Cluster/distributed filesystems
            "ceph" | "glusterfs" | "lustre" | "gfs" | "gfs2" | "ocfs2" => FsKind::Remote,

            // GVFS (GNOME Virtual File System)
            "fuse.gvfsd-fuse" => FsKind::Gvfs,

            _ => FsKind::Local,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn new(metadata: &Metadata) -> FsKind {
        use std::os::unix::fs::MetadataExt;

        static DEVICES: LazyLock<RwLock<FxHashMap<u64, FsKind>>> =
            LazyLock::new(|| RwLock::new(mounted_devices()));

        let device = metadata.dev();
        let known = |devices: &RwLock<FxHashMap<u64, FsKind>>| {
            let devices = devices.read().unwrap_or_else(PoisonError::into_inner);
            devices.get(&device).copied()
        };
        known(&DEVICES).unwrap_or_else(|| {
            // Mounted since the table was read, or a Btrfs subvolume, which it does not list.
            let mut devices = mounted_devices();
            let kind = *devices.entry(device).or_insert(FsKind::Local);
            DEVICES
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(devices);
            kind
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn new(_metadata: &Metadata) -> FsKind {
        FsKind::Local
    }
}

/// The kinds of all mounted filesystems by device number.
#[cfg(target_os = "linux")]
fn mounted_devices() -> FxHashMap<u64, FsKind> {
    //TODO: fix for https://github.com/eminence/procfs/issues/262
    let mut devices = FxHashMap::default();
    match procfs::process::Process::myself() {
        Ok(process) => match process.mountinfo() {
            Ok(mount_infos) => {
                devices = FxHashMap::from_iter(mount_infos.iter().filter_map(|mount_info| {
                    let mut parts = mount_info.majmin.split(':');
                    let major_str = parts.next()?;
                    let minor_str = parts.next()?;
                    let major = major_str.parse::<libc::c_uint>().ok()?;
                    let minor = minor_str.parse::<libc::c_uint>().ok()?;
                    let dev = libc::makedev(major, minor);
                    Some((dev, FsKind::from_fs_type(&mount_info.fs_type)))
                }));
            }
            Err(err) => {
                log::warn!("failed to get mount info: {err}");
            }
        },
        Err(err) => {
            log::warn!("failed to get process info: {err}");
        }
    }
    devices
}
