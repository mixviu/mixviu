use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
pub(crate) struct Shutdown {
    pub stop: CancellationToken,
    pub cancel: CancellationToken,
}

/// Detached pumps must close their channels when their owning future is dropped.
pub(crate) struct AbortTask<T>(pub tokio::task::JoinHandle<T>);

impl<T> Drop for AbortTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
