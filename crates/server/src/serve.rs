use crate::app::{AppState, router};
use crate::archive;
use crate::storage::spawn_background;
use std::future::{Future, IntoFuture};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub async fn serve_then_drain(
    listener: TcpListener,
    state: AppState,
    stop: impl Future<Output = ()> + Send + 'static,
    drain: Duration,
) -> std::io::Result<()> {
    let shutdown = state.mcp_stream_cancellation();
    if let Some(storage) = state.storage.clone() {
        spawn_background(
            state.database.clone(),
            storage,
            state.clock.clone(),
            shutdown.clone(),
        );
    }
    if let Some(archive) = state.archive.clone() {
        archive::spawn(
            archive,
            state.database.clone(),
            state.storage.clone(),
            state.clock.clone(),
            shutdown.clone(),
        );
    }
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
