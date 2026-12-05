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
    fn get(
        url: &Url,
        offset: u64,
        validator: Option<&str>,
        token: Option<&str>,
    ) -> io::Result<Self> {
        let mut url = url.clone();
        let mut bearer = token.filter(|_| {
            url.scheme() == "https"
                && url.host_str() == Some("huggingface.co")
                && url.port_or_known_default() == Some(443)
        });
        for _ in 0..8 {
            let mut headers = format!("Range: bytes={offset}-\r\nAccept-Encoding: identity\r\n");
            if let Some(validator) = validator {
                headers.push_str(&format!("If-Range: {validator}\r\n"));
            }
            if let Some(token) = bearer {
                headers.push_str(&format!("Authorization: Bearer {token}\r\n"));
            }
            let response = Self::request(&url, "GET", &headers, &[])?;
            if !matches!(response.status()?, 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let next = url
                .join(&response.header(WINHTTP_QUERY_LOCATION)?)
                .map_err(|_| invalid("模型下载重定向地址无效"))?;
            if next.scheme() != "https" {
                return Err(invalid("模型下载拒绝不安全的重定向"));
            }
            // The Hub may redirect to a signed CDN URL. Never forward the bearer there.
            bearer = None;
            url = next;
        }
        Err(invalid("模型下载重定向次数过多"))
    }

    fn request(url: &Url, verb: &str, headers: &str, body: &[u8]) -> io::Result<Self> {
        let host = url
            .host_str()
            .ok_or_else(|| invalid("Model URL requires a host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| invalid("Model URL requires a port"))?;
        let secure = url.scheme() == "https";
        let loopback = url.scheme() == "http" && host == "127.0.0.1";
        if !(secure || loopback)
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
        let verb = wide(verb);
        let headers = wide(headers);
        let proxy = if loopback {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        // All strings are terminated and remain live for these synchronous calls.
        unsafe {
            let session = Handle::new(WinHttpOpen(agent.as_ptr(), proxy, null(), null(), 0))?;
            check(WinHttpSetTimeouts(
                session.0,
                10_000,
                15_000,
                15_000,
                if loopback { 90_000 } else { 30_000 },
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
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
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
                if body.is_empty() {
                    null()
                } else {
                    body.as_ptr().cast()
                },
                body.len() as u32,
                body.len() as u32,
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

    fn header(&self, query: u32) -> io::Result<String> {
        let mut output = [0u16; 8192];
        let mut bytes = std::mem::size_of_val(&output) as u32;
        // The buffer size is reported in bytes; this query writes UTF-16 text.
        check(unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                query,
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
        String::from_utf16(&output[..end]).map_err(|_| invalid("模型服务器响应头无效"))
    }
}

pub(super) fn ollama_model_request(
    port: u16,
    pull: bool,
    body: &[u8],
) -> io::Result<(u32, impl Read)> {
    let endpoint = if pull { "pull" } else { "show" };
    let url = Url::parse(&format!("http://127.0.0.1:{port}/api/{endpoint}"))
        .map_err(|_| invalid("Ollama 本机地址无效"))?;
    let response = Response::request(&url, "POST", "Content-Type: application/json\r\n", body)?;
    Ok((response.status()?, response))
}

pub(super) fn check_gated_access(url: &Url, token: &str) -> Result<()> {
    let response = Response::get(url, 0, None, Some(token)).map_err(err)?;
    match response.status().map_err(err)? {
        200 | 206 => Ok(()),
        401 | 403 => {
            Err("Hugging Face 拒绝访问，请接受模型条款或更换有权限的只读令牌后重试".into())
        }
        status => Err(format!("无法确认 Hugging Face 下载权限（HTTP {status}）")),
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

fn strong_validator(value: &str) -> bool {
    value.len() <= 256
        && value.len() >= 2
        && value.starts_with('"')
        && value.ends_with('"')
        && value[1..value.len() - 1]
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"')
}

/// Download to a caller-owned staging file. Completion requires the exact size
/// and SHA-256 listed in the externally reviewed manifest.
pub(super) fn download(
    url: &Url,
    partial: &Path,
    size: u64,
    sha256: &str,
    resume: Option<&Path>,
    token: Option<&str>,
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

    let previous = if offset > 0 {
        resume.and_then(|path| {
            let mut value = String::new();
            File::open(path)
                .ok()?
                .take(257)
                .read_to_string(&mut value)
                .ok()?;
            strong_validator(&value).then_some(value)
        })
    } else {
        None
    };
    let mut response = Response::get(url, offset, previous.as_deref(), token).map_err(err)?;
    let mut validator = response
        .header(WINHTTP_QUERY_ETAG)
        .ok()
        .filter(|tag| strong_validator(tag));
    if response.status().map_err(err)? == 206
        && previous
            .as_ref()
            .is_some_and(|tag| validator.as_ref() != Some(tag))
    {
        // An origin that ignored If-Range cannot safely extend the old partial file.
        response = Response::get(url, 0, None, token).map_err(err)?;
        validator = response
            .header(WINHTTP_QUERY_ETAG)
            .ok()
            .filter(|tag| strong_validator(tag));
        offset = 0;
    }
    match response.status().map_err(err)? {
        200 => offset = 0,
        206 => {
            let range = response.header(WINHTTP_QUERY_CONTENT_RANGE).map_err(err)?;
            if range != format!("bytes {offset}-{}/{size}", size - 1) {
                return Err("服务器返回的续传范围与清单不符".into());
            }
        }
        401 | 403 if token.is_some() => {
            return Err("Hugging Face 拒绝访问，请接受模型条款或更换有权限的只读令牌后重试".into())
        }
        429 => return Err("模型来源暂时限流，请稍后继续下载".into()),
        status => return Err(format!("模型服务器返回 HTTP {status}")),
    }
    let mut target = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .append(offset != 0)
        .open(partial)
        .map_err(err)?;
    if let Some(path) = resume {
        let mut stored = File::create(path).map_err(err)?;
        stored
            .write_all(validator.as_deref().unwrap_or_default().as_bytes())
            .map_err(err)?;
        stored.sync_all().map_err(err)?;
    }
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
        let resume = root.join("validator");
        fs::write(&resume, r#""revision-1""#).unwrap();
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
            assert!(request
                .to_ascii_lowercase()
                .contains("if-range: \"revision-1\""));
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nETag: \"revision-1\"\r\nContent-Range: bytes 6-10/11\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld").unwrap();
        });
        let digest = format!("{:x}", Sha256::digest(b"hello world"));
        download(&url, &partial, 11, &digest, Some(&resume), None, |_| true).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(&partial).unwrap(), b"hello world");
        assert!(verify(&partial, 11, &"0".repeat(64)).is_err());
        fs::remove_file(partial).unwrap();
        fs::remove_file(resume).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
