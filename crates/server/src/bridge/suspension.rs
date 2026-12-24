//! Keeps the Bridge of the mobile app reachable. A phone suspends an app in the
//! background and takes its listening socket away without telling it, so after
//! the return every request of the page would fail until the app is restarted.

use std::{
    future::Future,
    net::SocketAddr,
    time::{Duration, SystemTime},
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const TICK: Duration = Duration::from_secs(1);

/// Serves `app`, and listens on the same address again when that is needed.
/// Responses in progress are not interrupted.
pub(super) async fn serve(listener: TcpListener, app: axum::Router) -> std::io::Result<()> {
    serve_until(listener, app, unreachable_after_suspension).await
}

async fn serve_until<F: Future<Output = ()>>(
    mut listener: TcpListener,
    app: axum::Router,
    lost: impl Fn(SocketAddr) -> F,
) -> std::io::Result<()> {
    let address = listener.local_addr()?;
    loop {
        // The old listener is dropped here, which frees the address.
        tokio::select! {
            result = async { axum::serve(listener, app.clone()).await } => return result,
            () = lost(address) => {}
        }
        listener = loop {
            match TcpListener::bind(address).await {
                Ok(listener) => break listener,
                Err(error) => {
                    tracing::warn!(
                        module = "Bridge",
                        "Cannot listen on {address} again yet: {error}"
                    );
                    tokio::time::sleep(TICK / 4).await;
                }
            }
        };
        tracing::warn!(
            module = "Bridge",
            "Listening on {address} again after the app was suspended"
        );
    }
}

/// Returns once the app was suspended and `address` no longer answers.
async fn unreachable_after_suspension(address: SocketAddr) {
    loop {
        let before = SystemTime::now();
        tokio::time::sleep(TICK).await;
        // Nothing runs while suspended, so a tick then takes much longer.
        let suspended = before.elapsed().is_ok_and(|passed| passed > TICK * 3);
        if suspended && !answers(address).await {
            return;
        }
    }
}

async fn answers(address: SocketAddr) -> bool {
    let ask = async {
        let mut stream = TcpStream::connect(address).await?;
        stream.write_all(b"GET /health HTTP/1.0\r\n\r\n").await?;
        stream.read_u8().await
    };
    tokio::time::timeout(TICK, ask)
        .await
        .is_ok_and(|answer| answer.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn a_lost_listener_is_replaced_without_ending_a_response() {
        let (lost, finish) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let wait = finish.clone();
        let app = axum::Router::new()
            .route("/health", axum::routing::get(|| async { "ok" }))
            .route(
                "/slow",
                axum::routing::get(move || async move {
                    wait.notified().await;
                    "finished"
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let signal = lost.clone();
        let server = tokio::spawn(serve_until(listener, app, move |_| {
            let signal = signal.clone();
            async move { signal.notified().await }
        }));
        let mut slow = TcpStream::connect(address).await.unwrap();
        slow.write_all(b"GET /slow HTTP/1.0\r\n\r\n").await.unwrap();
        assert!(answers(address).await);

        lost.notify_one();
        tokio::time::sleep(TICK / 5).await;
        assert!(answers(address).await);
        finish.notify_one();
        let mut response = String::new();
        slow.read_to_string(&mut response).await.unwrap();
        assert!(response.ends_with("finished"), "{response}");

        server.abort();
        let _ = server.await;
        assert!(!answers(address).await);
    }
}
