//! Fetching files from the web with what Windows has for it. The proxy and the certificates are
//! those of the user's Windows.

use std::ffi::c_void;
use std::ptr;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{Error, HSTRING, PCWSTR, w};

use crate::Result;

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            Err(problem(Error::from_thread()))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn problem(error: Error) -> String {
    // Windows keeps the words for these codes where they are not found by themselves.
    let code = error.code().0 & 0xFFFF;
    format!("Нет связи с GitHub, проверь интернет (код {code}).")
}

/// Fetches `url`, but no more than `most` bytes. `go_on` hears how many there are and can end it.
pub fn get(url: &str, most: u64, mut go_on: impl FnMut(u64) -> bool) -> Result<Vec<u8>> {
    const WRONG: &str = "неверный адрес";
    let (scheme, rest) = url.split_once("://").ok_or(WRONG)?;
    let (host, path) = rest.split_once('/').ok_or(WRONG)?;
    let is_secure = scheme == "https";
    let (host, port) = match host.split_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| WRONG)?),
        None => (host, if is_secure { 443 } else { 80 }),
    };
    let (host, path) = (HSTRING::from(host), HSTRING::from(format!("/{path}")));
    let flags = if is_secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let none = PCWSTR::null();
    unsafe {
        let proxy = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
        let session = Handle::new(WinHttpOpen(w!("LimeRecord"), proxy, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000).map_err(problem)?;
        let connection = Handle::new(WinHttpConnect(session.0, &host, port, 0))?;
        // Redirects are followed, but never from https to http.
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &path,
            none,
            none,
            ptr::null(),
            flags,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(problem)?;
        WinHttpReceiveResponse(request.0, ptr::null_mut()).map_err(problem)?;
        let number = |header: u32| {
            let (mut number, mut size) = (0u32, 4);
            WinHttpQueryHeaders(
                request.0,
                header | WINHTTP_QUERY_FLAG_NUMBER,
                none,
                Some((&raw mut number).cast()),
                &mut size,
                ptr::null_mut(),
            )
            .map(|()| number)
        };
        let length = number(WINHTTP_QUERY_CONTENT_LENGTH).ok();
        let status = number(WINHTTP_QUERY_STATUS_CODE).map_err(problem)?;
        if status != 200 {
            return Err(format!("GitHub не отдаёт файл (ответ {status})."));
        }
        let mut data = Vec::new();
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            let mut got = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut got,
            )
            .map_err(problem)?;
            if got == 0 {
                // Windows does not mind when a connection breaks off.
                return match length {
                    Some(length) if data.len() < length as usize => {
                        Err("Связь оборвалась, файл пришёл не целиком.".into())
                    }
                    _ => Ok(data),
                };
            }
            data.extend(&buffer[..got as usize]);
            if data.len() as u64 > most {
                return Err("Файл больше, чем должен быть.".into());
            }
            if !go_on(data.len() as u64) {
                return Err("Отменено.".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// A server on this computer with one answer for each connection.
    fn serve(answers: Vec<String>) -> String {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        thread::spawn(move || {
            for answer in answers {
                let (mut client, _) = server.accept().unwrap();
                let _ = client.read(&mut [0; 4096]);
                let _ = client.write_all(answer.as_bytes());
            }
        });
        format!("http://{address}/file")
    }

    fn answer(status: &str, body: &str) -> String {
        let length = body.len();
        format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")
    }

    #[test]
    fn files_are_fetched_whole_or_not_at_all() {
        let body = "x".repeat(200_000);
        let mut heard = Vec::new();
        let url = serve(vec![answer("200 OK", &body)]);
        let data = get(&url, 200_000, |got| {
            heard.push(got);
            true
        });
        assert_eq!(data.unwrap(), body.as_bytes());
        assert!(heard.is_sorted() && heard.last() == Some(&200_000));

        // Moved, as GitHub does with the files of a release.
        let target = serve(vec![answer("200 OK", "here")]);
        let moved = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(get(&serve(vec![moved]), 10, |_| true).unwrap(), b"here");

        let missing = serve(vec![answer("404 Not Found", "no")]);
        assert!(get(&missing, 10, |_| true).unwrap_err().contains("404"));
        let large = serve(vec![answer("200 OK", &body)]);
        assert!(get(&large, 1000, |_| true).is_err());
        let cancelled = serve(vec![answer("200 OK", &body)]);
        assert_eq!(
            get(&cancelled, 200_000, |_| false).unwrap_err(),
            "Отменено."
        );
        // The connection breaks off in the middle.
        let half = answer("200 OK", &body)[..100_000].to_owned();
        assert!(get(&serve(vec![half]), 200_000, |_| true).is_err());
        // Nobody listens there.
        assert!(get("http://127.0.0.1:9/file", 10, |_| true).is_err());
    }
}
