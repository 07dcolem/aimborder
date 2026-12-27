//! Bounded, no-follow file helpers.
//!
//! Opens use `O_NOFOLLOW` so a swapped symlink is not followed. Reads of a
//! path that must be a regular file also use `O_NONBLOCK` and an `fstat`
//! check, so a FIFO swapped in cannot block the process.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{FileType, Mode, OFlags, Stat};

use crate::error::{Error, Result};

static UMASK_LOCK: Mutex<()> = Mutex::new(());

fn umask_lock() -> std::sync::MutexGuard<'static, ()> {
    UMASK_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

pub fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

pub fn mode_bits(mode: u32) -> u32 {
    mode & 0o777
}

fn file_type(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode)
}

pub fn fstat_fd(fd: impl rustix::fd::AsFd) -> Result<Stat> {
    rustix::fs::fstat(fd).map_err(|err| Error::new(format!("fstat: {err}")))
}

fn with_umask<T>(mask: u32, f: impl FnOnce() -> T) -> T {
    let _guard = umask_lock();
    let previous = rustix::process::umask(Mode::from_bits_truncate(mask));
    let value = f();
    let _ = rustix::process::umask(previous);
    value
}

/// Create files as mode `0600` and directories as mode `0700`.
pub fn with_private_umask<T>(f: impl FnOnce() -> T) -> T {
    with_umask(0o077, f)
}

/// Make a socket directory entry this process just created mode `0600`.
///
/// On Linux, `fstat` of the socket fd reports the sockfs inode, not the
/// directory entry `connect` checks. The entry is created mode `0777` masked
/// by umask, so it is born under umask `0177` and then checked. `fchmod` on
/// the listening fd does not change that entry.
pub fn private_socket_stat(path: &Path) -> Result<Stat> {
    let stat = owned_socket_stat(path)?;
    if mode_bits(stat.st_mode) != 0o600 {
        return Err(Error::new(format!(
            "control socket was not created as a private mode 0600 socket (mode {:o})",
            mode_bits(stat.st_mode)
        )));
    }
    Ok(stat)
}

/// Identity of a socket directory entry we own, whatever its mode is.
pub fn owned_socket_stat(path: &Path) -> Result<Stat> {
    let stat = nofollow_stat(path)?;
    if !file_type(&stat).is_socket() || stat.st_nlink != 1 || stat.st_uid != current_uid() {
        return Err(Error::new(
            "control socket was not created as a private mode 0600 socket",
        ));
    }
    Ok(stat)
}

fn nofollow_stat(path: &Path) -> Result<Stat> {
    rustix::fs::lstat(path).map_err(|err| Error::new(format!("lstat {}: {err}", path.display())))
}

/// Directory entries for Unix sockets are created mode `0777` masked by umask.
/// `0177` yields `0600`. Held only around the bind call.
pub fn with_socket_umask<T>(f: impl FnOnce() -> T) -> T {
    with_umask(0o177, f)
}

pub fn path_is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Open a regular file for reading. Symlinks, directories, FIFOs, and devices fail.
pub fn open_regular_no_follow(path: &Path) -> Result<File> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("open {}: {err}", path.display())))?;
    let stat = fstat_fd(&fd)?;
    if !file_type(&stat).is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(File::from(fd))
}

pub fn read_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(format!("{} is a symlink", path.display())));
        }
        if meta.is_file() && meta.len() > max_bytes {
            return Err(Error::new(format!(
                "{} is {} bytes; the limit is {max_bytes}",
                path.display(),
                meta.len()
            )));
        }
    }
    let mut file = open_regular_no_follow(path)?;
    let stat = fstat_fd(&file)?;
    if stat.st_size < 0 || stat.st_size as u64 > max_bytes {
        return Err(Error::new(format!(
            "{} exceeds the {max_bytes} byte read limit",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 8192];
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > limit {
            return Err(Error::new(format!(
                "{} exceeds the {max_bytes} byte read limit",
                path.display()
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// `lstat` a directory we are willing to create private files in.
pub fn inspect_dir(path: &Path) -> Result<Stat> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("{}: {err}", path.display())))?;
    let stat = fstat_fd(&fd)?;
    if !file_type(&stat).is_dir() {
        return Err(Error::new(format!("{} is not a directory", path.display())));
    }
    if stat.st_uid != current_uid() {
        return Err(Error::new(format!(
            "{} is not owned by the current user",
            path.display()
        )));
    }
    Ok(stat)
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok() {
        let stat = inspect_dir(path)?;
        if mode_bits(stat.st_mode) & 0o077 != 0 {
            let fd = rustix::fs::open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|err| Error::new(format!("{}: {err}", path.display())))?;
            rustix::fs::fchmod(&fd, Mode::from_bits_truncate(0o700))
                .map_err(|err| Error::new(format!("fchmod {}: {err}", path.display())))?;
            let again = fstat_fd(&fd)?;
            if mode_bits(again.st_mode) != 0o700 {
                return Err(Error::new(format!(
                    "{} could not be kept at mode 0700",
                    path.display()
                )));
            }
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let created = with_private_umask(|| fs::create_dir(path));
    created.map_err(|err| Error::new(format!("mkdir {}: {err}", path.display())))?;
    let stat = inspect_dir(path)?;
    if mode_bits(stat.st_mode) & 0o077 != 0 {
        return Err(Error::new(format!(
            "{} was created with mode {:o}",
            path.display(),
            mode_bits(stat.st_mode)
        )));
    }
    Ok(())
}

/// Parent of a control socket: real directory, our uid, not group/world writable, not a symlink.
pub fn validate_socket_parent(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|err| Error::new(format!("socket directory {}: {err}", dir.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!(
            "socket directory {} is a symlink",
            dir.display()
        )));
    }
    let stat = inspect_dir(dir)?;
    if mode_bits(stat.st_mode) & 0o022 != 0 {
        return Err(Error::new(format!(
            "socket directory {} is group or world writable",
            dir.display()
        )));
    }
    Ok(())
}

struct TempFile {
    path: PathBuf,
    dev: u64,
    ino: u64,
    armed: bool,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return;
        }
        use std::os::unix::fs::MetadataExt;
        if meta.dev() == self.dev && meta.ino() == self.ino {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn unique_tmp(parent: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(".aimborder-{}-{nanos}.tmp", std::process::id()))
}

/// Atomically publish `bytes` as `dest` with mode `0600`.
///
/// `dest` is this program's own config file. The write goes to an `O_EXCL`
/// temp in the same directory and `rename`s onto `dest`. A symlink destination
/// is refused and left in place.
pub fn write_private_file(dest: &Path, bytes: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| Error::new("config path has no parent directory"))?;
    prepare_parent(parent)?;
    refuse_odd_dest(dest)?;

    let tmp_path = unique_tmp(parent);
    let fd = with_private_umask(|| {
        rustix::fs::open(
            &tmp_path,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
    })
    .map_err(|err| Error::new(format!("temp file: {err}")))?;
    let stat = fstat_fd(&fd)?;
    if !file_type(&stat).is_file() || stat.st_nlink != 1 || mode_bits(stat.st_mode) != 0o600 {
        let _ = fs::remove_file(&tmp_path);
        return Err(Error::new(
            "refusing to write a config temp that is not a private regular file",
        ));
    }
    let mut tmp = TempFile {
        path: tmp_path.clone(),
        dev: stat.st_dev,
        ino: stat.st_ino,
        armed: true,
    };
    {
        let mut file = File::from(fd);
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    refuse_odd_dest(dest)?;
    fs::rename(&tmp_path, dest)?;
    tmp.armed = false;
    confirm_saved(dest, tmp.dev, tmp.ino)
}

fn prepare_parent(parent: &Path) -> Result<()> {
    match fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(Error::new(format!("{} is a symlink", parent.display())));
            }
            inspect_dir(parent)?;
            if parent.file_name().and_then(|name| name.to_str()) == Some("aimborder") {
                ensure_private_dir(parent)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => ensure_private_dir(parent),
        Err(err) => Err(Error::new(format!("{}: {err}", parent.display()))),
    }
}

fn refuse_odd_dest(dest: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(dest) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!(
            "{} is a symlink; refusing to replace it",
            dest.display()
        )));
    }
    if !meta.is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file",
            dest.display()
        )));
    }
    Ok(())
}

/// Remove a regular file this program owns, without following a symlink.
///
/// The name is moved aside with `RENAME_NOREPLACE` and unlinked only when
/// that moved inode is still the one we saw. A swap is moved back when the
/// original name is free.
pub fn remove_private_file(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| Error::new("path has no parent directory"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::new("path has no file name"))?;
    if !safe_file_name(name) {
        return Err(Error::new("refusing to remove an unexpected file name"));
    }
    let dir = rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("{}: {err}", parent.display())))?;
    let listed = match rustix::fs::statat(&dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(err) => return Err(Error::new(format!("{name}: {err}"))),
    };
    let kind = file_type(&listed);
    if kind.is_symlink() || !kind.is_file() || listed.st_uid != current_uid() {
        return Err(Error::new(format!(
            "refusing to remove {name}: it is not a private regular file"
        )));
    }
    let hold = discard_name();
    match rustix::fs::renameat_with(
        &dir,
        name,
        &dir,
        hold.as_str(),
        rustix::fs::RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(err) => return Err(Error::new(format!("move {name} aside: {err}"))),
    }
    let moved = match rustix::fs::statat(&dir, hold.as_str(), rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
    {
        Ok(stat) => stat,
        Err(err) => return Err(Error::new(format!("moved file: {err}"))),
    };
    let moved_kind = file_type(&moved);
    if !moved_kind.is_file() || moved.st_dev != listed.st_dev || moved.st_ino != listed.st_ino {
        let _ = rustix::fs::renameat_with(
            &dir,
            hold.as_str(),
            &dir,
            name,
            rustix::fs::RenameFlags::NOREPLACE,
        );
        return Err(Error::new(format!(
            "left {name} in place: it changed before it could be removed"
        )));
    }
    rustix::fs::unlinkat(&dir, hold.as_str(), rustix::fs::AtFlags::empty())
        .map_err(|err| Error::new(format!("remove {name}: {err}")))?;
    Ok(())
}

fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 80
        && !name.starts_with('.')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | ':'))
}

fn discard_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|stamp| stamp.as_nanos())
        .unwrap_or(0);
    format!(".aimborder-discard-{}-{nanos}", std::process::id())
}

fn confirm_saved(dest: &Path, dev: u64, ino: u64) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(dest)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file after save",
            dest.display()
        )));
    }
    if meta.dev() != dev || meta.ino() != ino || meta.mode() & 0o777 != 0o600 {
        return Err(Error::new(format!(
            "{} was not saved as mode 0600",
            dest.display()
        )));
    }
    Ok(())
}
