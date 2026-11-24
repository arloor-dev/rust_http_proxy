use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;
use tokio::sync::oneshot;

static TOKIO_RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn runtime() -> &'static Runtime {
    TOKIO_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("mitm-desktop-tokio")
            .build()
            .unwrap_or_else(|err| panic!("failed to initialize tokio runtime: {err}"))
    })
}

/// Spawn a Tokio future from any thread (including GPUI's main thread) and await
/// its output inside a GPUI async task.
pub fn spawn<F, T>(future: F) -> impl Future<Output = anyhow::Result<T>>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    runtime().spawn(async move {
        let result = future.await;
        let _ = tx.send(result);
    });
    async move {
        rx.await
            .map_err(|_| anyhow::anyhow!("background task was cancelled before completing"))
    }
}
