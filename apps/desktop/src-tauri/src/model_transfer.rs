use super::{err, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};
use url::Url;
use windows_sys::Win32::Networking::WinHttp::*;

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // The handle came from a successful WinHTTP constructor and is owned here.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

struct Response {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

impl Response {
    fn get(url: &Url, offset: u64) -> io::Result<Self> {
        let host = url
            .host_str()
            .ok_or_else(|| invalid("Model URL requires a host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| invalid("Model URL requires a port"))?;
        let secure = url.scheme() == "https";
        let loopback_test = cfg!(test) && url.scheme() == "http" && host == "127.0.0.1";
        if !(secure || loopback_test)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid(
                "Model files require an HTTPS URL without embedded credentials",
            ));
        }

        let agent = wide("AI Classroom Model Manager");
        let host = wide(host);
        let mut target = url.path().to_owned();
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        let target = wide(&target);
        let verb = wide("GET");
        let headers = wide(&format!(
            "Range: bytes={offset}-\r\nAccept-Encoding: identity\r\n"
        ));
        let proxy = if loopback_test {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        // All strings are terminated and remain live for these synchronous calls.
        unsafe {
            let session = Handle::new(WinHttpOpen(agent.as_ptr(), proxy, null(), null(), 0))?;
            check(WinHttpSetTimeouts(
                session.0, 10_000, 15_000, 15_000, 30_000,
            ))?;
            let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                null(),
                if secure { WINHTTP_FLAG_SECURE } else { 0 },
            ))?;
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            check(WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&policy as *const u32).cast(),
                4,
            ))?;
            check(WinHttpSendRequest(
                request.0,
                headers.as_ptr(),
                u32::MAX,
                null(),
                0,
                0,
                0,
            ))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;
            Ok(Self {
                request,
                _connection: connection,
                _session: session,
            })
        }
    }

    fn status(&self) -> io::Result<u32> {
        let mut status = 0;
        let mut bytes = 4;
        // The numeric query writes one DWORD into the supplied buffer.
        check(unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut bytes,
                null_mut(),
            )
        })?;
        Ok(status)
    }

    fn content_range(&self) -> io::Result<String> {
        let mut output = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&output) as u32;
        // The buffer size is reported in bytes; this query writes UTF-16 text.
        check(unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                WINHTTP_QUERY_CONTENT_RANGE,
                null(),
                output.as_mut_ptr().cast(),
                &mut bytes,
                null_mut(),
            )
        })?;
        let end = output
            .iter()
            .position(|&character| character == 0)
            .unwrap_or(output.len());
        String::from_utf16(&output[..end]).map_err(|_| invalid("Invalid Content-Range"))
    }
}

impl Read for Response {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        let capacity = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // WinHTTP receives the caller's actual output buffer and its bounded length.
        check(unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                capacity,
                &mut read,
            )
        })?;
        Ok(read as usize)
    }
}

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Download to a caller-owned staging file. Completion requires the exact size
/// and SHA-256 listed in the externally reviewed manifest.
pub(super) fn download(
    url: &Url,
    partial: &Path,
    size: u64,
    sha256: &str,
    mut continue_download: impl FnMut(u64) -> bool,
) -> Result<()> {
    if size == 0 {
        return Err("模型清单必须指定文件大小".into());
    }
    let mut offset = match partial.metadata() {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(err(error)),
    };
    if offset == size && verify(partial, size, sha256).is_ok() {
        return Ok(());
    }
    if offset >= size {
        File::create(partial)
            .map_err(err)?
            .sync_all()
            .map_err(err)?;
        offset = 0;
    }

    let mut response = Response::get(url, offset).map_err(err)?;
    match response.status().map_err(err)? {
        200 => offset = 0,
        206 => {
            let range = response.content_range().map_err(err)?;
            if range != format!("bytes {offset}-{}/{size}", size - 1) {
                return Err("服务器返回的续传范围与清单不符".into());
            }
        }
        status => return Err(format!("模型服务器返回 HTTP {status}")),
    }
    let mut target = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .append(offset != 0)
        .open(partial)
        .map_err(err)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if !continue_download(offset) {
            target.sync_all().map_err(err)?;
            return Err("下载已暂停，可从当前字节继续".into());
        }
        let bytes = response.read(&mut buffer).map_err(err)?;
        if bytes == 0 {
            break;
        }
        let received = offset.checked_add(bytes as u64).ok_or("模型文件大小溢出")?;
        if received > size {
            return Err("服务器发送的模型文件超出清单大小".into());
        }
        target.write_all(&buffer[..bytes]).map_err(err)?;
        offset = received;
    }
    target.sync_all().map_err(err)?;
    drop(target);
    verify(partial, size, sha256)
}

pub(super) fn verify(path: &Path, size: u64, sha256: &str) -> Result<()> {
    let mut file = File::open(path).map_err(err)?;
    if file.metadata().map_err(err)?.len() != size {
        return Err("模型文件大小与清单不符".into());
    }
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(err)?;
    if !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(sha256) {
        return Err("模型文件 SHA-256 与清单不符".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::BufRead, net::TcpListener, thread};

    #[test]
    fn native_transfer_resumes_only_matching_ranges_and_validates_final_bytes() {
        let root =
            std::env::temp_dir().join(format!("classroom-transfer-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let partial = root.join("model.partial");
        fs::write(&partial, b"hello ").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/weights",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = String::new();
            let mut reader = io::BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.to_ascii_lowercase().contains("range: bytes=6-"));
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 6-10/11\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld").unwrap();
        });
        let digest = format!("{:x}", Sha256::digest(b"hello world"));
        download(&url, &partial, 11, &digest, |_| true).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(&partial).unwrap(), b"hello world");
        assert!(verify(&partial, 11, &"0".repeat(64)).is_err());
        fs::remove_file(partial).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
