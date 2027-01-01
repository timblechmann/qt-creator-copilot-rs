//! A scripted HTTP server: every request is handed to the test, which decides
//! when and how to answer it.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

pub struct Conn {
    pub method: String,
    pub path: String,
    head: String,
    pub body: String,
    socket: TcpStream,
}

impl Conn {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap()
    }

    pub async fn reply(mut self, status: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = self.socket.write_all(response.as_bytes()).await;
        let _ = self.socket.shutdown().await;
    }

    pub async fn ok(self, body: serde_json::Value) {
        self.reply("200 OK", &body.to_string()).await;
    }

    pub async fn start_stream(&mut self) {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                    Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        self.socket.write_all(head.as_bytes()).await.unwrap();
    }

    pub async fn chunk(&mut self, bytes: &[u8]) {
        let mut data = format!("{:x}\r\n", bytes.len()).into_bytes();
        data.extend_from_slice(bytes);
        data.extend_from_slice(b"\r\n");
        self.socket.write_all(&data).await.unwrap();
        self.socket.flush().await.unwrap();
    }

    pub async fn end_stream(mut self) {
        let _ = self.socket.write_all(b"0\r\n\r\n").await;
        let _ = self.socket.shutdown().await;
    }

    /// Streams the given choices as finished completions and ends the response.
    pub async fn complete(mut self, choices: &[&str]) {
        self.start_stream().await;
        for (index, text) in choices.iter().enumerate() {
            self.chunk(event(index, text, true).as_bytes()).await;
        }
        self.chunk(b"data: [DONE]\n\n").await;
        self.end_stream().await;
    }

    /// Returns once the client has closed the connection.
    pub async fn closed(mut self) {
        let mut buffer = [0u8; 64];
        while matches!(self.socket.read(&mut buffer).await, Ok(n) if n > 0) {}
    }
}

pub fn event(index: usize, text: &str, finished: bool) -> String {
    let reason = if finished { Some("stop") } else { None };
    let value = serde_json::json!({
        "choices": [{"index": index, "text": text, "finish_reason": reason}]
    });
    format!("data: {value}\n\n")
}

pub struct MockServer {
    pub url: String,
    requests: mpsc::UnboundedReceiver<Conn>,
}

impl MockServer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(conn) = read_request(socket).await {
                        let _ = tx.send(conn);
                    }
                });
            }
        });
        Self { url, requests }
    }

    pub async fn next(&mut self) -> Conn {
        self.requests.recv().await.unwrap()
    }
}

async fn read_request(mut socket: TcpStream) -> Option<Conn> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                let body = String::from_utf8_lossy(&data[end + 4..end + 4 + length]).into_owned();
                let mut first = head.split_whitespace();
                return Some(Conn {
                    method: first.next()?.to_string(),
                    path: first.next()?.to_string(),
                    head,
                    body,
                    socket,
                });
            }
        }
        let n = socket.read(&mut buffer).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
    }
}

pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("qtc-copilot-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        // Resolve symbolic links, as the temporary directory of macOS is behind
        // one. On Windows that yields a `\\?\` path, which Git does not accept.
        if cfg!(windows) {
            Self(path)
        } else {
            Self(std::fs::canonicalize(path).unwrap())
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    pub fn git(&self, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
