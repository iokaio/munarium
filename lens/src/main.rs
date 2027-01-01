// SPDX-License-Identifier: Apache-2.0

use tokio::net::TcpListener;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().nth(1).is_some() {
        return Err("unexpected command".into());
    }
    serve()
}

#[tokio::main(flavor = "current_thread")]
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let config = munarium_lens::Config::from_env()?;
    // Check the certificate and key before binding, so a bad transport
    // setting never leaves the port open.
    let transport = munarium_lens::Transport::load(&config)?;
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::unix::{SignalKind, signal};
        (
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        )
    };
    let listener = TcpListener::bind(config.listen).await?;

    munarium_lens::serve_with_transport(listener, &config, transport, async move {
        #[cfg(unix)]
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_err() {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "shutdown signal unavailable");
        }
    })
    .await?;
    Ok(())
}
