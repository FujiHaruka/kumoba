use base64::{Engine, engine::general_purpose::STANDARD};
use kumoba_protocol::{MAX_DATA, Request, Response, UploadInput, VERSION, receive, send};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub(crate) struct VsockAddress(libc::sockaddr_vm);

impl VsockAddress {
    pub(crate) fn new(cid: u32, port: u32) -> Self {
        let mut address: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        #[cfg(target_os = "macos")]
        {
            address.svm_len =
                u8::try_from(size_of::<libc::sockaddr_vm>()).expect("sockaddr_vm fits u8");
        }
        address.svm_family =
            libc::sa_family_t::try_from(libc::AF_VSOCK).expect("AF_VSOCK fits sa_family_t");
        address.svm_cid = cid;
        address.svm_port = port;
        Self(address)
    }

    pub(crate) fn as_ptr(&self) -> *const libc::sockaddr {
        std::ptr::from_ref(&self.0).cast()
    }

    pub(crate) fn size(&self) -> libc::socklen_t {
        libc::socklen_t::try_from(size_of_val(&self.0)).expect("sockaddr_vm fits socklen_t")
    }
}

pub(crate) fn pid_of(child: &tokio::process::Child) -> io::Result<libc::pid_t> {
    let id = child
        .id()
        .ok_or_else(|| io::Error::other("child exited before its process id was read"))?;
    libc::pid_t::try_from(id).map_err(io::Error::other)
}

pub(crate) async fn serve(
    stream: &mut UnixStream,
    desktop: std::sync::Arc<tokio::sync::Mutex<crate::desktop::Desktop>>,
) -> io::Result<bool> {
    loop {
        let request: Request = receive(stream).await?;
        match request {
            Request::Hello => {
                reply(
                    stream,
                    &Response::Hello {
                        version: VERSION,
                        arch: std::env::consts::ARCH.into(),
                        desktop: crate::desktop::available(),
                        desktop_startup_timeout: true,
                        shell: true,
                        os: std::env::consts::OS.into(),
                        clock: true,
                        upload: true,
                    },
                )
                .await?;
            }
            Request::Exec(mut request) => {
                desktop.lock().await.inherit_environment(&mut request.env);
                crate::execute::exec(stream, request).await?;
            }
            Request::Shell(mut request) => {
                desktop
                    .lock()
                    .await
                    .inherit_environment(&mut request.exec.env);
                crate::shell::run(stream, request).await?;
                return Ok(false);
            }
            Request::Read { path, max_bytes } => {
                let response = match read_file(&path, max_bytes).await {
                    Ok(data) => Response::Data(STANDARD.encode(data)),
                    Err(e) => Response::Error(e.to_string()),
                };
                reply(stream, &response).await?;
            }
            Request::Write { path, data } => {
                let response = match write_file(&path, &data).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::Error(e.to_string()),
                };
                reply(stream, &response).await?;
            }
            Request::Connect { port } => {
                if port == 0 {
                    reply(stream, &Response::Error("invalid port".into())).await?;
                    return Ok(false);
                }
                match tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
                )
                .await
                {
                    Ok(Ok(mut tcp)) => {
                        reply(stream, &Response::Connected).await?;
                        crate::tunnel::relay(stream, &mut tcp, crate::tunnel::LIMITS).await?;
                    }
                    other => {
                        reply(
                            stream,
                            &Response::Error(format!("guest port connection failed: {other:?}")),
                        )
                        .await?;
                    }
                }
                return Ok(false);
            }
            Request::Desktop(request) => {
                let response = match desktop.lock().await.request(request).await {
                    Ok(response) => response,
                    Err(error) => Response::Error(error.to_string()),
                };
                reply(stream, &response).await?;
            }
            Request::Shutdown => {
                return Ok(true);
            }
            Request::SetClock { unix_micros } => {
                let response = match set_clock(unix_micros) {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::Error(e.to_string()),
                };
                reply(stream, &response).await?;
            }
            Request::ReadAt {
                path,
                offset,
                len,
                user,
            } => {
                let response = match owner_of(user.as_deref()) {
                    Err(e) => Response::Error(e.to_string()),
                    Ok(owner) => match crate::files::read_at(&path, offset, len, owner).await {
                        Ok((data, size)) => Response::Chunk {
                            data: STANDARD.encode(data),
                            size,
                        },
                        Err(e) => Response::Error(e.to_string()),
                    },
                };
                reply(stream, &response).await?;
            }
            Request::WriteAt {
                path,
                offset,
                data,
                truncate,
                user,
            } => {
                let response = match owner_of(user.as_deref()) {
                    Ok(owner) => {
                        match crate::files::write_at(&path, offset, &data, truncate, owner).await {
                            Ok(()) => Response::Ok,
                            Err(e) => Response::Error(e.to_string()),
                        }
                    }
                    Err(e) => Response::Error(e.to_string()),
                };
                reply(stream, &response).await?;
            }
            Request::Upload { path, user } => {
                upload(stream, &path, user.as_deref(), UPLOAD_IDLE).await?;
                return Ok(false);
            }
            Request::List { path, user } => {
                let response = match owner_of(user.as_deref())
                    .and_then(|owner| crate::files::list(&path, owner))
                {
                    Ok(entries) => Response::Entries(entries),
                    Err(e) => Response::Error(e.to_string()),
                };
                reply(stream, &response).await?;
            }
        }
    }
}

const UPLOAD_IDLE: Duration = Duration::from_secs(120);

async fn upload(
    stream: &mut UnixStream,
    path: &str,
    user: Option<&str>,
    idle: Duration,
) -> io::Result<()> {
    let begun = match owner_of(user) {
        Ok(owner) => crate::files::Upload::begin(path, owner).await,
        Err(error) => Err(error),
    };
    let mut upload = match begun {
        Ok(upload) => upload,
        Err(error) => return reply(stream, &Response::Error(error.to_string())).await,
    };
    reply(stream, &Response::Ok).await?;
    loop {
        let Ok(input) = tokio::time::timeout(idle, receive::<_, UploadInput>(stream)).await else {
            return Ok(());
        };
        match input? {
            UploadInput::Data(data) => {
                if let Err(error) = upload.write(&data).await {
                    return reply(stream, &Response::Error(error.to_string())).await;
                }
                reply(stream, &Response::Ok).await?;
            }
            UploadInput::Commit => {
                let response = match upload.commit().await {
                    Ok(()) => Response::Ok,
                    Err(error) => Response::Error(error.to_string()),
                };
                return reply(stream, &response).await;
            }
        }
    }
}

fn owner_of(user: Option<&str>) -> io::Result<Option<crate::files::Account>> {
    user.map(crate::files::resolve_user)
        .transpose()
        .map(|user| user.map(|user| user.account))
}

fn path_valid(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.contains('\0')
        && !path.split('/').any(|s| s == "..")
}

async fn read_file(path: &str, max: usize) -> io::Result<Vec<u8>> {
    if !path_valid(path) || max > MAX_DATA {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file request",
        ));
    }
    let file = crate::files::open_regular(
        std::fs::OpenOptions::new().read(true),
        libc::O_NOFOLLOW,
        path,
    )?;
    let mut data = Vec::new();
    tokio::fs::File::from_std(file)
        .take((max + 1) as u64)
        .read_to_end(&mut data)
        .await?;
    if data.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds transfer limit",
        ));
    }
    Ok(data)
}

async fn write_file(path: &str, encoded: &str) -> io::Result<()> {
    if !path_valid(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid guest path",
        ));
    }
    let data = STANDARD.decode(encoded).map_err(io::Error::other)?;
    if data.len() > MAX_DATA {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file exceeds transfer limit",
        ));
    }
    let path = std::path::Path::new(path);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("file has no parent"))?;
    let tmp = tempfile::Builder::new()
        .prefix(".sandbox-write-")
        .tempfile_in(parent)?;
    let mut file = tokio::fs::File::from_std(tmp.as_file().try_clone()?);
    file.write_all(&data).await?;
    file.sync_all().await?;
    std::fs::set_permissions(
        tmp.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )?;
    tokio::fs::rename(tmp.path(), path).await?;
    std::fs::File::open(parent)?.sync_all()
}

fn set_clock(unix_micros: u64) -> io::Result<()> {
    let time = libc::timeval {
        tv_sec: (unix_micros / 1_000_000)
            .try_into()
            .map_err(io::Error::other)?,
        tv_usec: (unix_micros % 1_000_000)
            .try_into()
            .map_err(io::Error::other)?,
    };
    if unsafe { libc::settimeofday(&raw const time, std::ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) async fn reply(stream: &mut UnixStream, response: &Response) -> io::Result<()> {
    send(stream, response).await?;
    let ack = tokio::time::timeout(Duration::from_secs(3), stream.read_u8()).await??;
    if ack != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response acknowledgement",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn initgroups_gid(gid: u32) -> libc::c_int {
    gid.cast_signed()
}

#[cfg(target_os = "linux")]
pub(crate) fn initgroups_gid(gid: u32) -> libc::gid_t {
    gid
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn exchange(host: &mut UnixStream, input: &UploadInput) -> Response {
        send(host, input).await.unwrap();
        let response = receive::<_, Response>(host).await.unwrap();
        host.write_u8(1).await.unwrap();
        response
    }

    async fn started(path: &std::path::Path) -> (UnixStream, tokio::task::JoinHandle<()>) {
        let (mut host, mut guest) = UnixStream::pair().unwrap();
        let target = path.to_str().unwrap().to_string();
        let server = tokio::spawn(async move {
            let _ = upload(&mut guest, &target, None, UPLOAD_IDLE).await;
        });
        assert!(matches!(
            receive::<_, Response>(&mut host).await.unwrap(),
            Response::Ok
        ));
        host.write_u8(1).await.unwrap();
        (host, server)
    }

    #[tokio::test]
    async fn upload_over_the_wire_replaces_the_file_on_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"original config").unwrap();
        let (mut host, server) = started(&path).await;
        for part in [&b"new "[..], b"config"] {
            let reply = exchange(&mut host, &UploadInput::Data(STANDARD.encode(part))).await;
            assert!(matches!(reply, Response::Ok));
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"original config");
        assert!(matches!(
            exchange(&mut host, &UploadInput::Commit).await,
            Response::Ok
        ));
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new config");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn dropped_upload_connection_keeps_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"original config").unwrap();
        let (mut host, server) = started(&path).await;
        let chunk = STANDARD.encode(vec![1u8; MAX_DATA]);
        for _ in 0..2 {
            let reply = exchange(&mut host, &UploadInput::Data(chunk.clone())).await;
            assert!(matches!(reply, Response::Ok));
        }
        drop(host);
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"original config");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn silent_upload_is_abandoned_and_its_staging_file_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"original config").unwrap();
        let (mut host, mut guest) = UnixStream::pair().unwrap();
        let target = path.to_str().unwrap().to_string();
        let server = tokio::spawn(async move {
            upload(&mut guest, &target, None, Duration::from_millis(200)).await
        });
        assert!(matches!(
            receive::<_, Response>(&mut host).await.unwrap(),
            Response::Ok
        ));
        host.write_u8(1).await.unwrap();
        let reply = exchange(&mut host, &UploadInput::Data(STANDARD.encode(b"partial"))).await;
        assert!(matches!(reply, Response::Ok));
        let finished = tokio::time::timeout(Duration::from_secs(5), server).await;
        assert!(finished.is_ok(), "upload still holds its connection");
        assert_eq!(std::fs::read(&path).unwrap(), b"original config");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let mut rest = Vec::new();
        assert_eq!(host.read_to_end(&mut rest).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn refused_upload_reports_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (mut host, mut guest) = UnixStream::pair().unwrap();
        let pipe = dir.path().join("pipe");
        let c_path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) }, 0);
        let target = pipe.to_str().unwrap().to_string();
        let server =
            tokio::spawn(async move { upload(&mut guest, &target, None, UPLOAD_IDLE).await });
        let reply = receive::<_, Response>(&mut host).await.unwrap();
        host.write_u8(1).await.unwrap();
        server.await.unwrap().unwrap();
        assert!(
            matches!(reply, Response::Error(message) if message == "only regular files are supported")
        );
    }

    #[tokio::test]
    async fn whole_file_read_takes_only_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(
            read_file(file.to_str().unwrap(), 16).await.unwrap(),
            b"hello"
        );
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_file(link.to_str().unwrap(), 16).await.is_err());
        let socket = dir.path().join("agent.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(
            read_file(socket.to_str().unwrap(), 16)
                .await
                .unwrap_err()
                .to_string(),
            "only regular files are supported"
        );
    }
}
