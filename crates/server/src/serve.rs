use crate::app::{AppState, router};
use std::future::{Future, IntoFuture};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Serves until `stop` completes, then drains for at most `drain`.
///
/// Open MCP streams never end by themselves, so `stop` also cancels the state's shutdown token.
/// Connections still open when the drain time runs out are dropped and the call returns `Ok`.
pub async fn serve(
    listener: TcpListener,
    state: AppState,
    stop: impl Future<Output = ()> + Send + 'static,
    drain: Duration,
) -> std::io::Result<()> {
    let shutdown = state.shutdown_token();
    let app = router(state);
    let signalled = shutdown.clone();
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            stop.await;
            signalled.cancel();
        })
        .into_future();
    tokio::select! {
        result = server => result,
        () = drain_deadline(shutdown, drain) => {
            tracing::warn!(?drain, "open connections did not finish in time, exiting anyway");
            Ok(())
        }
    }
}

async fn drain_deadline(shutdown: CancellationToken, drain: Duration) {
    shutdown.cancelled().await;
    tokio::time::sleep(drain).await;
}
