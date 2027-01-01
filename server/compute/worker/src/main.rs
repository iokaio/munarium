// SPDX-License-Identifier: Apache-2.0
#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(2)
}

#[cfg(target_os = "linux")]
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    match std::env::args().nth(1).as_deref() {
        Some("child") => {
            let profile = std::env::args().nth(2).unwrap_or_default();
            std::process::exit(if worker::run_child(&profile).is_ok() {
                0
            } else {
                1
            })
        }
        Some(path @ ("live" | "ready")) => {
            std::process::exit(if health(path).is_ok() { 0 } else { 1 })
        }
        None | Some("serve") => {}
        _ => std::process::exit(2),
    }
    use tracing_subscriber::{filter::Targets, prelude::*};
    tracing_subscriber::registry()
        .with(Targets::new().with_target("worker", tracing::Level::INFO))
        .with(tracing_subscriber::fmt::layer().json().with_target(false))
        .init();
    if start().is_err() {
        tracing::error!("worker stopped due to configuration or service error");
        std::process::exit(1)
    }
}

#[cfg(target_os = "linux")]
fn ops() -> std::io::Result<std::net::SocketAddr> {
    let addr: std::net::SocketAddr = std::env::var("COMPUTE_OPS")
        .unwrap_or_else(|_| "127.0.0.1:9091".into())
        .parse()
        .map_err(|_| std::io::ErrorKind::InvalidInput)?;
    if !addr.ip().is_loopback() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(addr)
}

#[cfg(target_os = "linux")]
fn health(path: &str) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect(ops()?)?;
    socket.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
    write!(
        socket,
        "GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )?;
    let mut code = [0; 12];
    socket.read_exact(&mut code)?;
    if &code != b"HTTP/1.1 200" {
        return Err(std::io::ErrorKind::NotConnected.into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn start() -> Result<(), worker::Error> {
    worker::capacity::prepare_allocator()?;
    use std::env::var;
    use tokio::{
        net::TcpListener,
        signal::unix::{signal, SignalKind},
    };
    use tokio_util::sync::CancellationToken;
    let credentials = worker::Credentials {
        ca: var("COMPUTE_CA_FILE")?.into(),
        cert: var("COMPUTE_CERT_FILE")?.into(),
        key: var("COMPUTE_KEY_FILE")?.into(),
        client_name: var("COMPUTE_SERVER_NAME")?,
    };
    let large = worker::large_setting(std::env::var_os("COMPUTE_LARGE").as_deref())?;
    let bind = var("COMPUTE_BIND").unwrap_or_else(|_| "0.0.0.0:50052".into());
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(if worker::queue_configured() {
            worker::capacity::Ledger::runtime_threads()?
        } else {
            2
        })
        .enable_all()
        .build()?
        .block_on(async move {
            let stop = CancellationToken::new();
            let exit = stop.clone();
            let mut term = signal(SignalKind::terminate())?;
            let mut interrupt = signal(SignalKind::interrupt())?;
            tokio::spawn(async move {
                tokio::select! {_=term.recv()=>{},_=interrupt.recv()=>{}}
                exit.cancel();
            });
            worker::serve(
                worker::listen(bind).await?,
                TcpListener::bind(ops()?).await?,
                credentials,
                large,
                stop,
            )
            .await
        })
}
