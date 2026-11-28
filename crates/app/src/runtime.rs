use std::fmt;
use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::{Builder, Handle, Runtime};

static TOKIO_RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Error returned when a background Tokio task panics or its result channel is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    TaskDropped,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TaskDropped => write!(f, "background task panicked or was cancelled"),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Initialize the background multi-thread Tokio runtime used for all database and storage I/O.
pub fn init_tokio_runtime() -> &'static Runtime {
    TOKIO_RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("queryn-tokio")
            .enable_all()
            .build()
            .expect("failed to start background tokio runtime")
    })
}

/// Get a handle to the background Tokio runtime.
pub fn tokio_handle() -> Handle {
    init_tokio_runtime().handle().clone()
}

/// Spawn an async future onto the background Tokio runtime and await its result from GPUI's
/// executor without panicking if the task aborts.
pub async fn try_run_on_tokio<F, T>(future: F) -> Result<T, RuntimeError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio_handle().spawn(async move {
        let result = future.await;
        let _ = tx.send(result);
    });
    rx.await.map_err(|_| {
        tracing::error!("tokio background task panicked or dropped before sending a result");
        RuntimeError::TaskDropped
    })
}

/// Spawn a fallible async future onto the background Tokio runtime, flattening task panics into
/// `Err(String)` so the UI thread never panics.
pub async fn run_on_tokio<F, T, E>(future: F) -> Result<T, String>
where
    F: Future<Output = Result<T, E>> + Send + 'static,
    T: Send + 'static,
    E: fmt::Display + Send + 'static,
{
    match try_run_on_tokio(future).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Run a blocking operation on Tokio's blocking thread pool without panicking if the task aborts.
pub async fn try_run_blocking<F, T>(f: F) -> Result<T, RuntimeError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio_handle().spawn_blocking(move || {
        let result = f();
        let _ = tx.send(result);
    });
    rx.await.map_err(|_| {
        tracing::error!("tokio blocking task panicked or dropped before sending a result");
        RuntimeError::TaskDropped
    })
}

/// Run a fallible blocking operation (SQLite / OS keychain) on Tokio's blocking thread pool,
/// flattening task panics into `Err(String)` so the UI thread never panics.
pub async fn run_blocking<F, T, E>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: fmt::Display + Send + 'static,
{
    match try_run_blocking(f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panicking_tokio_task_returns_error_instead_of_panicking_caller() {
        let rt = init_tokio_runtime();
        let async_res: Result<(), RuntimeError> = rt.block_on(try_run_on_tokio(async {
            panic!("simulated async panic");
        }));
        assert_eq!(async_res, Err(RuntimeError::TaskDropped));

        let blocking_res: Result<(), RuntimeError> = rt.block_on(try_run_blocking(|| {
            panic!("simulated blocking panic");
        }));
        assert_eq!(blocking_res, Err(RuntimeError::TaskDropped));
    }
}
