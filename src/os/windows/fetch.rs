//! Pinned downloads, in process: HTTPS through WinHTTP (Windows' TLS, trust
//! store and proxy settings), and a SHA-256 the caller expects deciding
//! whether the bytes are used.
use std::ffi::{
    OsStr,
    c_void,
};
use std::path::Path;
use std::{
    fs,
    io,
    ptr,
};

use windows_sys::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle,
    WinHttpConnect,
    WinHttpOpen,
    WinHttpOpenRequest,
    WinHttpQueryHeaders,
    WinHttpReadData,
    WinHttpReceiveResponse,
    WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE,
    BCryptHash,
};

use super::wide;

/// Milliseconds a name lookup or connection may take, and each send or
/// receive.
const CONNECT_MS: i32 = 10_000;
const TRANSFER_MS: i32 = 30_000;
/// The largest body accepted; PawnIO's setup is about 3.4 MB.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// The SHA-256 of `bytes` in lowercase hex.
pub(super) fn sha256(bytes: &[u8]) -> Result<String, String> {
    let mut digest = [0u8; 32];
    let length = u32::try_from(bytes.len()).map_err(|e| e.to_string())?;
    // SAFETY: the SHA-256 pseudo-handle, no secret, `bytes` as input and a
    // 32-byte output.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err(format!("SHA-256 failed: NTSTATUS {status:#010x}"));
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `bytes`, when their SHA-256 is `expected`, or whatever it is when
/// `insecure` (which gives no `expected` for a version picked without one);
/// `what` names them in the error and the warning.
pub(super) fn checked(
    bytes: Vec<u8>,
    expected: Option<&str>,
    what: &str,
    insecure: bool,
) -> Result<Vec<u8>, String> {
    let actual = sha256(&bytes)?;
    let Some(expected) = expected
    else {
        tracing::warn!("{what} has SHA-256 {actual}, unchecked (--insecure)");
        return Ok(bytes);
    };
    if actual == expected {
        return Ok(bytes);
    }
    let mismatch =
        format!("{what} has SHA-256 {actual}, not the expected {expected}");
    if insecure {
        tracing::warn!("{mismatch}; --insecure uses it anyway");
        return Ok(bytes);
    }
    Err(format!(
        "{mismatch}; `vu1ctl install --insecure` would use it anyway"
    ))
}

/// A WinHTTP handle, closed on drop.
struct Internet(*mut c_void);
impl Internet {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: a handle WinHTTP opened, closed once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Fails with the last OS error when `done` is FALSE.
fn check(done: i32) -> io::Result<()> {
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The body of `url`, which must be `https://HOST/PATH`; redirects are
/// followed, never to plain HTTP.
pub(super) fn download(url: &str) -> Result<Vec<u8>, String> {
    get(url).map_err(|e| format!("cannot download {url}: {e}"))
}

fn get(url: &str) -> io::Result<Vec<u8>> {
    let invalid =
        |what: String| io::Error::new(io::ErrorKind::InvalidInput, what);
    let (host, path) = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split_at_checked(rest.find('/')?))
        .ok_or_else(|| invalid(format!("{url} is not https://HOST/PATH")))?;
    let agent = wide(OsStr::new("vu1ctl"));
    // SAFETY: a NUL-terminated agent name; the system's proxy settings.
    let session = Internet::new(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        )
    })?;
    // SAFETY: an open session.
    check(unsafe {
        WinHttpSetTimeouts(
            session.0,
            CONNECT_MS,
            CONNECT_MS,
            TRANSFER_MS,
            TRANSFER_MS,
        )
    })?;
    let host = wide(OsStr::new(host));
    // SAFETY: an open session and a NUL-terminated host name.
    let connection = Internet::new(unsafe {
        WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0)
    })?;
    let verb = wide(OsStr::new("GET"));
    let path = wide(OsStr::new(path));
    // SAFETY: an open connection and NUL-terminated strings; HTTP/1.1, no
    // referrer, any type.
    let request = Internet::new(unsafe {
        WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            path.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    // SAFETY: an open request without extra headers or body.
    check(unsafe {
        WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0)
    })?;
    // SAFETY: a sent request.
    check(unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) })?;
    let mut status = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the status code as a number into a u32 of `size` bytes.
    check(unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&raw mut status).cast(),
            &mut size,
            ptr::null_mut(),
        )
    })?;
    if status != 200 {
        return Err(io::Error::other(format!("HTTP status {status}")));
    }
    let mut body = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: `chunk` has room for its length.
        check(unsafe {
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            )
        })?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&chunk[..read as usize]);
        if body.len() > MAX_BODY {
            return Err(io::Error::other(format!(
                "more than {} MiB",
                MAX_BODY / (1024 * 1024)
            )));
        }
    }
}

/// Writes `bytes` to `path`, creating its directory.
pub(super) fn store(
    path: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)
            .map_err(|e| format!("{}: {e}", directory.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}
