use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::watch,
    time::Instant,
};

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub idle: Duration,
    pub after_close: Duration,
}

pub(crate) const LIMITS: Limits = Limits {
    idle: Duration::from_secs(3600),
    after_close: Duration::from_secs(30),
};

async fn copy<R, W>(
    mut reader: R,
    mut writer: W,
    activity: watch::Sender<Instant>,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let length = reader.read(&mut buffer).await?;
        activity.send_replace(Instant::now());
        if length == 0 {
            return writer.shutdown().await;
        }
        writer.write_all(&buffer[..length]).await?;
        activity.send_replace(Instant::now());
    }
}

pub(crate) async fn relay<H, G>(host: H, guest: G, limits: Limits) -> io::Result<()>
where
    H: AsyncRead + AsyncWrite + Unpin,
    G: AsyncRead + AsyncWrite + Unpin,
{
    let (host_read, host_write) = tokio::io::split(host);
    let (guest_read, guest_write) = tokio::io::split(guest);
    let (activity, mut changes) = watch::channel(Instant::now());
    let upload = copy(host_read, guest_write, activity.clone());
    let download = copy(guest_read, host_write, activity);
    tokio::pin!(upload, download);
    let (mut uploaded, mut downloaded) = (false, false);
    while !(uploaded && downloaded) {
        let limit = if uploaded || downloaded {
            limits.after_close
        } else {
            limits.idle
        };
        let expires = *changes.borrow_and_update() + limit;
        tokio::select! {
            result = &mut upload, if !uploaded => { result?; uploaded = true; }
            result = &mut download, if !downloaded => { result?; downloaded = true; }
            _ = changes.changed() => {}
            () = tokio::time::sleep_until(expires) => return Ok(()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        time::Instant,
    };

    const TEST: Limits = Limits {
        idle: Duration::from_secs(600),
        after_close: Duration::from_secs(10),
    };

    fn start() -> (
        DuplexStream,
        DuplexStream,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let (host, host_end) = duplex(64 * 1024);
        let (guest, guest_end) = duplex(64 * 1024);
        (host, guest, tokio::spawn(relay(host_end, guest_end, TEST)))
    }

    async fn ended_after(
        task: tokio::task::JoinHandle<io::Result<()>>,
        since: Instant,
    ) -> Duration {
        tokio::time::timeout(Duration::from_secs(24 * 3600), task)
            .await
            .expect("tunnel never ended")
            .unwrap()
            .unwrap();
        since.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn silent_server_after_the_host_closes_ends_the_tunnel() {
        let (mut host, _server, task) = start();
        host.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
        host.shutdown().await.unwrap();
        let since = Instant::now();
        assert_eq!(ended_after(task, since).await, TEST.after_close);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_host_after_the_server_closes_ends_the_tunnel() {
        let (_host, mut server, task) = start();
        server.shutdown().await.unwrap();
        let since = Instant::now();
        assert_eq!(ended_after(task, since).await, TEST.after_close);
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_open_tunnel_lasts_until_the_idle_limit() {
        let (mut host, mut server, task) = start();
        tokio::time::sleep(TEST.idle - Duration::from_secs(1)).await;
        host.write_all(b"ping").await.unwrap();
        let mut buffer = [0u8; 4];
        server.read_exact(&mut buffer).await.unwrap();
        let since = Instant::now();
        assert_eq!(ended_after(task, since).await, TEST.idle);
        assert_eq!(server.read(&mut buffer).await.unwrap(), 0);
        assert_eq!(host.read(&mut buffer).await.unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn the_close_starts_its_own_window_after_a_long_quiet_spell() {
        let (mut host, mut server, task) = start();
        tokio::time::sleep(TEST.after_close * 5).await;
        host.shutdown().await.unwrap();
        tokio::time::sleep(TEST.after_close - Duration::from_secs(1)).await;
        server.write_all(b"goodbye").await.unwrap();
        server.shutdown().await.unwrap();
        let mut answer = Vec::new();
        host.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"goodbye");
        let since = Instant::now();
        assert_eq!(ended_after(task, since).await, Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_that_keeps_arriving_after_the_close_is_passed_on_in_full() {
        let (mut host, mut server, task) = start();
        host.shutdown().await.unwrap();
        let sending = tokio::spawn(async move {
            for _ in 0..10 {
                tokio::time::sleep(TEST.after_close - Duration::from_secs(1)).await;
                server.write_all(b"chunk").await.unwrap();
            }
            server.shutdown().await.unwrap();
        });
        let mut answer = Vec::new();
        host.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"chunk".repeat(10));
        sending.await.unwrap();
        let since = Instant::now();
        assert_eq!(ended_after(task, since).await, Duration::ZERO);
    }

    #[tokio::test]
    async fn real_sockets_carry_an_answer_sent_after_the_host_half_closes() {
        let limits = Limits {
            idle: Duration::from_secs(30),
            after_close: Duration::from_secs(5),
        };
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            socket.read_to_end(&mut request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            socket.write_all(&request).await.unwrap();
            socket.write_all(b" back").await.unwrap();
        });
        let (mut host, host_end) = tokio::net::UnixStream::pair().unwrap();
        let tcp = tokio::net::TcpStream::connect(address).await.unwrap();
        let task = tokio::spawn(relay(host_end, tcp, limits));
        host.write_all(b"there and").await.unwrap();
        host.shutdown().await.unwrap();
        let mut answer = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), host.read_to_end(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer, b"there and back");
        server.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn real_sockets_free_the_tunnel_when_the_server_ignores_the_close() {
        let limits = Limits {
            idle: Duration::from_secs(30),
            after_close: Duration::from_millis(200),
        };
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut rest = Vec::new();
            socket.read_to_end(&mut rest).await.unwrap();
            socket
        });
        let (host, host_end) = tokio::net::UnixStream::pair().unwrap();
        let tcp = tokio::net::TcpStream::connect(address).await.unwrap();
        let task = tokio::spawn(relay(host_end, tcp, limits));
        drop(host);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("tunnel held its slot")
            .unwrap()
            .unwrap();
        let mut socket = server.await.unwrap();
        let mut rest = Vec::new();
        assert_eq!(socket.read_to_end(&mut rest).await.unwrap(), 0);
    }
}
