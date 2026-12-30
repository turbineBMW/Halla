//! One shared tokio runtime; the GTK thread hands futures to it.
use std::{future::Future, sync::OnceLock};

fn handle() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("tokio runtime"))
}
pub fn block_on<F: Future>(f: F) -> F::Output { handle().block_on(f) }
pub fn spawn<F: Future<Output = ()> + Send + 'static>(f: F) -> tokio::task::JoinHandle<()> { handle().spawn(f) }

/// Run `f` on tokio and await its result from the GTK thread.
pub async fn run<T: Send + 'static>(f: impl Future<Output = T> + Send + 'static) -> T {
    handle().spawn(f).await.expect("background task")
}
