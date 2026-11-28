//! `LocalSockets` on Unix: AF_UNIX stream sockets named by filesystem paths.
use std::os::fd::{
    AsRawFd,
    FromRawFd,
};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{
    FileTypeExt,
    MetadataExt,
    PermissionsExt,
};
use std::os::unix::net::{
    UnixListener,
    UnixStream,
};
use std::path::{
    Path,
    PathBuf,
};
use std::time::{
    Duration,
    Instant,
};
use std::{
    fs,
    io,
};

use crate::server::os::{
    Host,
    LocalListener,
    LocalSockets,
    LocalStream,
};
use crate::server::rpc::RpcError;

impl LocalStream for UnixStream {
    fn set_read_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        UnixStream::set_read_timeout(self, timeout)
    }
    fn set_write_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        UnixStream::set_write_timeout(self, timeout)
    }
    fn shutdown_write(&self) -> io::Result<()> {
        self.shutdown(std::net::Shutdown::Write)
    }
}

/// A bound socket whose file is removed on drop, unless another process has
/// replaced it since.
struct Listener {
    listener: UnixListener,
    path: PathBuf,
    device: u64,
    inode: u64,
}
impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.dev() == self.device && m.ino() == self.inode)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
impl LocalListener for Listener {
    fn accept(&self) -> io::Result<Box<dyn LocalStream>> {
        let (socket, _) = self.listener.accept()?;
        // Accepted sockets may inherit the listener's non-blocking mode.
        socket.set_nonblocking(false)?;
        Ok(Box::new(socket))
    }
}

/// Sets `FD_CLOEXEC` and `O_NONBLOCK`: what `SOCK_CLOEXEC | SOCK_NONBLOCK`
/// do on Linux, portable to macOS.
fn cloexec_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor the caller owns; no memory involved.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0
            || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0
        {
            return Err(io::Error::last_os_error());
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0
            || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl LocalSockets for Host {
    fn unsupported(&self) -> Option<&'static str> {
        None
    }
    fn socket_at(
        &self,
        path: &Path,
    ) -> io::Result<Option<PathBuf>> {
        match fs::metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::canonicalize(path).map(Some)
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    /// Connects within `timeout`; a non-blocking connect polled for
    /// writability, since std has no Unix connect timeout.
    fn connect(
        &self,
        path: &Path,
        timeout: Duration,
    ) -> Result<Box<dyn LocalStream>, RpcError> {
        // SAFETY: sockaddr_un is plain data; all-zero is a valid value.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        let bytes = path.as_os_str().as_bytes();
        if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
            return Err(RpcError::validation(
                "Unix socket path is too long or contains NUL",
            ));
        }
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (destination, byte) in address.sun_path.iter_mut().zip(bytes) {
            *destination = *byte as libc::c_char;
        }
        // SAFETY: plain socket creation; the descriptor is owned below.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: `fd` is a fresh socket, transferred exactly once.
        let socket = unsafe { UnixStream::from_raw_fd(fd) };
        cloexec_nonblocking(fd)?;
        // SAFETY: `address` is a valid sockaddr_un of the given length.
        let result = unsafe {
            libc::connect(
                socket.as_raw_fd(),
                &address as *const _ as *const libc::sockaddr,
                std::mem::size_of_val(&address) as libc::socklen_t,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINPROGRESS)
                && error.raw_os_error() != Some(libc::EAGAIN)
            {
                return Err(error.into());
            }
            let deadline = Instant::now() + timeout;
            loop {
                let remaining =
                    deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(RpcError::new(
                        "deadline_exceeded",
                        "Unix connection deadline exceeded",
                    ));
                }
                let mut descriptor = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid pollfd for the socket owned above.
                let result = unsafe {
                    libc::poll(
                        &mut descriptor,
                        1,
                        remaining.as_millis().min(i32::MAX as u128).max(1)
                            as i32,
                    )
                };
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error.into());
                }
                if result == 0 {
                    continue;
                }
                if let Some(error) = socket.take_error()? {
                    return Err(error.into());
                }
                break;
            }
        }
        socket.set_nonblocking(false)?;
        Ok(Box::new(socket))
    }
    fn listen(
        &self,
        path: &Path,
    ) -> io::Result<Box<dyn LocalListener>> {
        let listener = UnixListener::bind(path)?;
        let metadata = fs::symlink_metadata(path)?;
        let listener = Listener {
            listener,
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.listener.set_nonblocking(true)?;
        Ok(Box::new(listener))
    }
}
