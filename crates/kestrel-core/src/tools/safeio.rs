//! File access for the model's tools without check-then-use races.
//!
//! The policy checks a canonical path (no symlinks in it). Between that check
//! and the open, a command in the sandboxed shell (which may write in the
//! workspace) could swap a directory on that path for a symlink to a secret or
//! to `~/.config/autostart`. So every open here uses `openat2` with
//! `RESOLVE_NO_SYMLINKS`: a symlink anywhere in the path fails the open instead
//! of being followed. Writes go to a temporary file created and renamed inside
//! the parent directory's handle, never through a path.
//!
//! Reads also refuse anything that isn't a regular file (FIFOs would hang,
//! devices like /dev/zero never end) and stop at a size cap.

use anyhow::{Context, Result, bail};
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// `openat2(dirfd, path, flags, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS)`.
fn openat2(dirfd: libc::c_int, path: &Path, flags: libc::c_int, mode: u32) -> std::io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.mode = if flags & libc::O_CREAT != 0 { mode as u64 } else { 0 };
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    loop {
        let fd = unsafe { libc::syscall(libc::SYS_openat2, dirfd, c.as_ptr(), &how as *const libc::open_how, std::mem::size_of::<libc::open_how>()) };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) });
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EAGAIN) && e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

fn explain(e: std::io::Error, path: &Path) -> anyhow::Error {
    match e.raw_os_error() {
        Some(libc::ELOOP) | Some(libc::EXDEV) => anyhow::anyhow!("{}: a symlink appeared in the path after it was checked; not following it", path.display()),
        _ => anyhow::Error::new(e).context(path.display().to_string()),
    }
}

/// Open a checked, canonical path for reading: no symlinks on the way, a
/// regular file only, never blocking on a FIFO.
pub fn open_read(path: &Path) -> Result<(File, std::fs::Metadata)> {
    let fd = openat2(libc::AT_FDCWD, path, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY, 0).map_err(|e| explain(e, path))?;
    let f = File::from(fd);
    let md = f.metadata()?;
    if !md.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    Ok((f, md))
}

/// Read at most `cap` bytes of a checked, canonical path. `None` = no such file.
pub fn read_capped(path: &Path, cap: u64) -> Result<Option<(Vec<u8>, u64)>> {
    let (f, md) = match open_read(path) {
        Ok(x) => x,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => return Ok(None),
        Err(e) if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    f.take(cap).read_to_end(&mut bytes)?;
    Ok(Some((bytes, md.len())))
}

/// Read a whole file for an edit or overwrite (refused above `cap`, so the
/// diff isn't built from a truncated copy).
pub fn read_whole(path: &Path, cap: u64) -> Result<Option<Vec<u8>>> {
    match read_capped(path, cap + 1)? {
        Some((b, len)) if b.len() as u64 > cap || len > cap => bail!("{} is larger than {} KiB; not editing it", path.display(), cap / 1024),
        Some((b, _)) => Ok(Some(b)),
        None => Ok(None),
    }
}

/// Replace `path` (checked, canonical; its parent exists) with `content`:
/// a temporary file in the parent directory's handle, renamed over the name.
/// An existing regular file keeps its permission bits (minus setuid/setgid); a
/// new file gets 0644, never an exec bit.
/// A symlink at the final name is replaced, not followed.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let dir = path.parent().context("no parent directory")?;
    let name = path.file_name().context("no file name")?;
    let dfd = openat2(libc::AT_FDCWD, dir, libc::O_PATH | libc::O_DIRECTORY, 0).map_err(|e| explain(e, dir))?;
    // The existing entry (not followed): its mode, and it must not be a directory.
    let cname = CString::new(name.as_bytes())?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let exists = unsafe { libc::fstatat(dfd.as_raw_fd(), cname.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0;
    let mode = if exists && (st.st_mode & libc::S_IFMT) == libc::S_IFREG {
        st.st_mode & 0o7777 & !0o6000 // never keep setuid/setgid
    } else if exists && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
        bail!("{} is a directory", path.display());
    } else {
        0o644
    };
    // A fresh name in the same directory.
    let mut tmp_name = None;
    let mut file = None;
    for i in 0..32u32 {
        let candidate = format!(".{}.kestrel-{}-{i}.tmp", name.to_string_lossy(), std::process::id());
        match openat2(dfd.as_raw_fd(), Path::new(&candidate), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW, 0o600) {
            Ok(fd) => {
                tmp_name = Some(candidate);
                file = Some(File::from(fd));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(explain(e, dir)),
        }
    }
    let (Some(tmp_name), Some(mut file)) = (tmp_name, file) else { bail!("could not create a temporary file in {}", dir.display()) };
    let ctmp = CString::new(tmp_name.as_bytes())?;
    let cleanup = |dfd: &OwnedFd| unsafe {
        libc::unlinkat(dfd.as_raw_fd(), ctmp.as_ptr(), 0);
    };
    let written = (|| -> Result<()> {
        file.write_all(content)?;
        let rc = unsafe { libc::fchmod(file.as_raw_fd(), mode) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        cleanup(&dfd);
        return Err(e);
    }
    let rc = unsafe { libc::renameat(dfd.as_raw_fd(), ctmp.as_ptr(), dfd.as_raw_fd(), cname.as_ptr()) };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        cleanup(&dfd);
        return Err(anyhow::Error::new(e).context(format!("renaming into {}", path.display())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpath(p: &Path) -> CString {
        CString::new(p.as_os_str().as_bytes()).unwrap()
    }

    #[test]
    fn refuses_symlinks_fifos_and_devices() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().canonicalize().unwrap();
        std::fs::write(d.join("real"), "hello").unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/f"), "x").unwrap();
        std::os::unix::fs::symlink(d.join("sub"), d.join("link")).unwrap();
        assert_eq!(read_capped(&d.join("real"), 100).unwrap().unwrap().0, b"hello");
        assert!(read_capped(&d.join("link/f"), 100).unwrap_err().to_string().contains("symlink"));
        let fifo = d.join("fifo");
        let c = cpath(&fifo);
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(read_capped(&fifo, 100).unwrap_err().to_string().contains("not a regular file"));
        assert!(read_capped(Path::new("/dev/zero"), 100).unwrap_err().to_string().contains("not a regular file"));
        assert!(read_capped(&d.join("missing"), 100).unwrap().is_none());
        assert!(read_whole(&d.join("real"), 3).is_err());
    }

    #[test]
    fn writes_atomically_without_following_links() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().canonicalize().unwrap();
        std::fs::create_dir(d.join("ws")).unwrap();
        std::fs::create_dir(d.join("outside")).unwrap();
        // New file.
        write_atomic(&d.join("ws/a.txt"), b"one").unwrap();
        assert_eq!(std::fs::read(d.join("ws/a.txt")).unwrap(), b"one");
        // Mode kept (minus setuid), content replaced.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d.join("ws/a.txt"), std::fs::Permissions::from_mode(0o4755)).unwrap();
        write_atomic(&d.join("ws/a.txt"), b"two").unwrap();
        assert_eq!(std::fs::metadata(d.join("ws/a.txt")).unwrap().permissions().mode() & 0o7777, 0o755);
        // A symlinked final name is replaced, not followed.
        std::os::unix::fs::symlink(d.join("outside/target"), d.join("ws/l")).unwrap();
        write_atomic(&d.join("ws/l"), b"x").unwrap();
        assert!(!d.join("outside/target").exists() && std::fs::symlink_metadata(d.join("ws/l")).unwrap().is_file());
        // A symlinked parent directory is refused.
        std::os::unix::fs::symlink(d.join("outside"), d.join("ws/dir")).unwrap();
        assert!(write_atomic(&d.join("ws/dir/evil"), b"x").unwrap_err().to_string().contains("symlink"));
        assert!(!d.join("outside/evil").exists());
        // No temp files left behind.
        assert!(std::fs::read_dir(d.join("ws")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".kestrel-")));
    }
}
