//! Windows host: protected-DACL private files, Known Folders, a console
//! control handler, a cancellable stdin reader thread, and no local sockets
//! (the TCP loopback target is the default).
use std::io;
use std::path::{
    Path,
    PathBuf,
};
use std::time::Duration;

use crate::server::os::{
    LocalListener,
    LocalSockets,
    LocalStream,
};
use crate::server::rpc::RpcError;

mod dirs;
mod fs;
mod signals;
mod stdin;

/// Every capability of this crate on Windows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;

const NO_LOCAL_SOCKETS: &str = "Unix sockets are not supported on Windows; use \
                                the TCP loopback target (the default)";

impl LocalSockets for Host {
    fn unsupported(&self) -> Option<&'static str> {
        Some(NO_LOCAL_SOCKETS)
    }
    fn socket_at(
        &self,
        _path: &Path,
    ) -> io::Result<Option<PathBuf>> {
        Ok(None)
    }
    fn connect(
        &self,
        _path: &Path,
        _timeout: Duration,
    ) -> Result<Box<dyn LocalStream>, RpcError> {
        Err(RpcError::new("unsupported_transport", NO_LOCAL_SOCKETS))
    }
    fn listen(
        &self,
        _path: &Path,
    ) -> io::Result<Box<dyn LocalListener>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, NO_LOCAL_SOCKETS))
    }
}
