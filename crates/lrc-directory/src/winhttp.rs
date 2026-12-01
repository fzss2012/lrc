use std::ffi::c_void;
use std::ptr;
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

use super::{DirectoryError, Result};

struct Handle(*mut c_void);

impl Handle {
    fn checked(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            Err(DirectoryError::Unavailable)
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn post(endpoint: &str, action: &str, body: &[u8]) -> Result<(u32, String)> {
    let authority = endpoint
        .strip_prefix("https://")
        .ok_or(DirectoryError::Unavailable)?;
    let (host, port) = if authority.ends_with(']') {
        (authority, 443)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, port.parse().map_err(|_| DirectoryError::Unavailable)?)
    } else {
        (authority, 443)
    };
    let host = wide(host);
    let resource = wide(&format!("/v1/{action}"));
    let unavailable = |_| DirectoryError::Unavailable;
    let null = PCWSTR::null();
    // Handles are scoped in dependency order. All pointers remain valid for these synchronous calls.
    unsafe {
        let session = Handle::checked(WinHttpOpen(
            w!("LRC/1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null,
            null,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 3000, 3000, 3000, 4000).map_err(unavailable)?;
        let connection =
            Handle::checked(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), port, 0))?;
        let request = Handle::checked(WinHttpOpenRequest(
            connection.0,
            w!("POST"),
            PCWSTR(resource.as_ptr()),
            null,
            null,
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()),
        )
        .map_err(unavailable)?;
        // Windows' default certificate chain, expiry and hostname checks stay enabled.
        let headers: Vec<u16> = "Content-Type: application/x-www-form-urlencoded\r\n"
            .encode_utf16()
            .collect();
        let len = body
            .len()
            .try_into()
            .map_err(|_| DirectoryError::Unavailable)?;
        WinHttpSendRequest(
            request.0,
            Some(&headers),
            Some(body.as_ptr().cast()),
            len,
            len,
            0,
        )
        .map_err(unavailable)?;
        WinHttpReceiveResponse(request.0, ptr::null_mut()).map_err(unavailable)?;
        let mut status = 0u32;
        let mut status_size = 4;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null,
            Some(ptr::addr_of_mut!(status).cast()),
            &mut status_size,
            ptr::null_mut(),
        )
        .map_err(unavailable)?;
        let mut response = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read = 0;
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            )
            .map_err(unavailable)?;
            if read == 0 {
                break;
            }
            if response.len() + read as usize > 1_048_576 {
                return Err(DirectoryError::Unavailable);
            }
            response.extend_from_slice(&chunk[..read as usize]);
        }
        Ok((
            status,
            String::from_utf8(response).map_err(|_| DirectoryError::Unavailable)?,
        ))
    }
}
