// SPDX-License-Identifier: Apache-2.0
//! A TCP relay in front of PostgreSQL that can go silent. PostgreSQL then
//! sees what it sees of a client that vanished behind a proxy: an open
//! connection and no more statements.
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The address with settings such as `idle_session_timeout=3s`, as an operator
/// can put them into the connection string.
pub fn with_settings(url: &str, settings: &[&str]) -> String {
    let mut url = url.to_string();
    for setting in settings {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&format!("options=-c%20{}", setting.replace('=', "%3D")));
    }
    url
}

pub struct Relay {
    url: String,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Shared {
    refusing: AtomicBool,
    lines: Mutex<Vec<Arc<Line>>>,
}

#[derive(Default)]
struct Line {
    silent: AtomicBool,
    marked: AtomicBool,
}

impl Relay {
    /// Connections that send `marker` in a statement can be silenced alone.
    pub async fn start(database: &str, marker: &'static str) -> Self {
        let options: sqlx::postgres::PgConnectOptions = database.parse().unwrap();
        let target = (options.get_host().to_string(), options.get_port());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = database.replacen(
            &format!("@{}:{}/", target.0, target.1),
            &format!("@127.0.0.1:{port}/"),
            1,
        );
        assert_ne!(url, database, "the test database URL needs a host and port");
        let shared = Arc::new(Shared::default());
        let accepting = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                let (client, _) = listener.accept().await.unwrap();
                if accepting.refusing.load(SeqCst) {
                    continue;
                }
                let line = Arc::new(Line::default());
                accepting.lines.lock().unwrap().push(line.clone());
                let server = TcpStream::connect(target.clone()).await.unwrap();
                tokio::spawn(carry(client, server, line, marker));
            }
        });
        Self { url, shared, task }
    }

    /// The address of the database behind this relay.
    pub fn url(&self, settings: &[&str]) -> String {
        with_settings(&self.url, settings)
    }

    /// Carry nothing more on the present connections, but close none.
    pub fn silence(&self, marked_only: bool) {
        for line in self.shared.lines.lock().unwrap().iter() {
            if !marked_only || line.marked.load(SeqCst) {
                line.silent.store(true, SeqCst);
            }
        }
    }

    /// Close every new connection at once, or accept them again.
    #[allow(dead_code)]
    pub fn refuse(&self, refuse: bool) {
        self.shared.refusing.store(refuse, SeqCst);
    }

    #[allow(dead_code)]
    pub fn marked(&self) -> bool {
        let lines = self.shared.lines.lock().unwrap();
        lines.iter().any(|line| line.marked.load(SeqCst))
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn carry(client: TcpStream, server: TcpStream, line: Arc<Line>, marker: &str) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let requests = async {
        let mut data = vec![0; 65536];
        while let Ok(count @ 1..) = from_client.read(&mut data).await {
            let sent = &data[..count];
            if sent
                .windows(marker.len())
                .any(|part| part == marker.as_bytes())
            {
                line.marked.store(true, SeqCst);
            }
            if !line.silent.load(SeqCst) && to_server.write_all(sent).await.is_err() {
                break;
            }
        }
    };
    let replies = async {
        let mut data = vec![0; 65536];
        while let Ok(count @ 1..) = from_server.read(&mut data).await {
            if !line.silent.load(SeqCst) && to_client.write_all(&data[..count]).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = requests => {}, _ = replies => {} }
    if line.silent.load(SeqCst) {
        // Neither side may learn that the other one has gone.
        std::future::pending::<()>().await;
    }
}
