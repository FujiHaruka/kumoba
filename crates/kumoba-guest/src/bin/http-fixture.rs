use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};

fn main() -> std::io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:8080")?;
    std::fs::write("/workspace/http-ready", b"ready")?;
    for stream in listener.incoming() {
        let mut stream = stream?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut request = [0u8; 2048];
        let Ok(read) = stream.read(&mut request) else {
            continue;
        };
        let until_close = request[..read].starts_with(b"GET /until-close ");
        let body = std::fs::read("/workspace/index.html")?;
        if until_close {
            stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\n")?;
        } else {
            write!(
                stream,
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )?;
        }
        stream.write_all(&body)?;
    }
    Ok(())
}
