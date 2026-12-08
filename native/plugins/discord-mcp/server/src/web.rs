//! The two things this program fetches by itself: a file from Discord's
//! file servers, and a file put where Discord said to upload it. Neither
//! carries the account's token; everything else goes through the plugin.

use url::Url;

/// What a file server answered a download with.
pub struct Fetched {
    pub status: u32,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// HTTPS, as tools need it. A trait so that tests need no network.
pub trait Web: Send + Sync {
    /// Fetches `url`, never following it elsewhere. An answer longer than
    /// `limit` bytes is an error.
    fn get(&self, url: &Url, limit: usize) -> Result<Fetched, String>;
    /// Puts `bytes` at `url` and returns the status answered.
    fn put(&self, url: &Url, bytes: &[u8]) -> Result<u32, String>;
}

/// The real thing.
pub struct Https;

#[cfg(not(windows))]
impl Web for Https {
    fn get(&self, _: &Url, _: usize) -> Result<Fetched, String> {
        Err("Downloading files is not available on this system yet.".to_owned())
    }

    fn put(&self, _: &Url, _: &[u8]) -> Result<u32, String> {
        Err("Uploading files is not available on this system yet.".to_owned())
    }
}

#[cfg(windows)]
impl Web for Https {
    fn get(&self, url: &Url, limit: usize) -> Result<Fetched, String> {
        winhttp::exchange(url, "GET", &[], "", limit)
    }

    fn put(&self, url: &Url, bytes: &[u8]) -> Result<u32, String> {
        winhttp::exchange(url, "PUT", bytes, "Content-Type: application/octet-stream\r\n", 1 << 20).map(|answer| answer.status)
    }
}

#[cfg(windows)]
mod winhttp {
    use super::Fetched;
    use std::{ffi::c_void, ptr::null};
    use url::Url;
    use windows_sys::Win32::{
        Foundation::GetLastError,
        Networking::WinHttp::{
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE,
            WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
            WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
            WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        },
    };

    /// A WinHTTP handle, closed when dropped.
    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle was opened by WinHTTP and is closed once.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn failed(what: &str) -> String {
        // SAFETY: reads the calling thread's last error.
        format!("{what} (Windows error {})", unsafe { GetLastError() })
    }

    /// One request over HTTPS and its whole answer, at most `limit` bytes.
    pub fn exchange(url: &Url, method: &str, body: &[u8], headers: &str, limit: usize) -> Result<Fetched, String> {
        if url.scheme() != "https" {
            return Err("Only HTTPS is spoken.".to_owned());
        }
        let host = url.host_str().ok_or("That link names no server.")?;
        let mut path = url.path().to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        let length = u32::try_from(body.len()).map_err(|_| "The file is too large to upload.")?;
        // SAFETY: every pointer passed is a live, NUL-terminated wide
        // string, a buffer of the length given, or null where WinHTTP
        // allows it; the handles are closed by `Handle`.
        unsafe {
            let session = Handle(WinHttpOpen(wide("ProtonnCord DiscordMCP").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
            if session.0.is_null() {
                return Err(failed("Windows cannot start an HTTPS session"));
            }
            let connection = Handle(WinHttpConnect(session.0, wide(host).as_ptr(), url.port().unwrap_or(443), 0));
            if connection.0.is_null() {
                return Err(failed("Cannot connect to the file server"));
            }
            let request = Handle(WinHttpOpenRequest(
                connection.0,
                wide(method).as_ptr(),
                wide(&path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ));
            if request.0.is_null() {
                return Err(failed("Cannot open the request"));
            }
            // No cookies, no Windows sign-in, and no following the server
            // anywhere else.
            let mut off = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
            let mut never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            let size = size_of::<u32>() as u32;
            if WinHttpSetOption(request.0, WINHTTP_OPTION_DISABLE_FEATURE, (&raw mut off).cast(), size) == 0
                || WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw mut never).cast(), size) == 0
                || WinHttpSetTimeouts(request.0, 10_000, 10_000, 120_000, 120_000) == 0
            {
                return Err(failed("Cannot set the request up"));
            }
            let header_text = wide(headers);
            let (header_pointer, header_length) = if headers.is_empty() { (null(), 0) } else { (header_text.as_ptr(), u32::MAX) };
            // WinHTTP only reads what it is given to send.
            let body_pointer = if body.is_empty() { std::ptr::null_mut() } else { body.as_ptr().cast_mut().cast::<c_void>() };
            if WinHttpSendRequest(request.0, header_pointer, header_length, body_pointer, length, length, 0) == 0 {
                return Err(failed("The file server could not be reached"));
            }
            if WinHttpReceiveResponse(request.0, std::ptr::null_mut()) == 0 {
                return Err(failed("The file server did not answer"));
            }
            let mut status = 0u32;
            let mut size = size_of::<u32>() as u32;
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &raw mut size,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(failed("The file server's answer has no status"));
            }
            let mut kind = [0u16; 256];
            let mut size = size_of_val(&kind) as u32;
            let content_type = (WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_TYPE,
                null(),
                kind.as_mut_ptr().cast(),
                &raw mut size,
                std::ptr::null_mut(),
            ) != 0)
                .then(|| String::from_utf16_lossy(&kind[..(size as usize / 2).min(kind.len())]))
                .filter(|kind| !kind.is_empty());
            let mut bytes = Vec::new();
            loop {
                let mut available = 0u32;
                if WinHttpQueryDataAvailable(request.0, &raw mut available) == 0 {
                    return Err(failed("The transfer broke off"));
                }
                if available == 0 {
                    break;
                }
                let start = bytes.len();
                if start + available as usize > limit {
                    return Err(format!("The file is larger than {limit} bytes."));
                }
                bytes.resize(start + available as usize, 0);
                let mut read = 0u32;
                if WinHttpReadData(request.0, bytes[start..].as_mut_ptr().cast(), available, &raw mut read) == 0 {
                    return Err(failed("The transfer broke off"));
                }
                bytes.truncate(start + read as usize);
            }
            Ok(Fetched { status, content_type, bytes })
        }
    }
}
