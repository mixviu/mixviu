use std::time::Duration;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
pub(crate) struct Shutdown {
    pub stop: CancellationToken,
    pub cancel: CancellationToken,
    pub tasks: TaskTracker,
    pub listeners: std::sync::Arc<std::sync::Mutex<Vec<daemon::listen::ListenerSetControl>>>,
}

impl Shutdown {
    pub async fn finish(&self) {
        self.stop.cancel();
        let controls = self.listeners.lock().unwrap().clone();
        for control in controls {
            for listener in control.status() {
                let _ = control.disable(&listener.id, None).await;
            }
        }
        self.tasks.close();
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, self.tasks.wait()).await;
        // Streams, SSE and upgraded sockets must not extend the drain.
        self.cancel.cancel();
    }
}

pub(crate) fn signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {},
            _ = interrupt.recv() => {},
        }
    })
}

pub(crate) struct AbortTask<T>(pub tokio::task::JoinHandle<T>);
impl<T> Drop for AbortTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use std::sync::Arc;

    #[tokio::test]
    async fn shutdown_stops_intake_and_drains_slow_request() {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let app = Router::new().route(
            "/",
            get({
                let started = started.clone();
                let release = release.clone();
                move || {
                    let (started, release) = (started.clone(), release.clone());
                    async move {
                        started.notify_one();
                        release.notified().await;
                        "finished"
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Shutdown::default();
        let serving = tokio::spawn(crate::serve_listener_until(listener, app, shutdown.clone()));
        let request = tokio::spawn(async move {
            reqwest::get(format!("http://{addr}/"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        shutdown.stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(tokio::net::TcpStream::connect(addr).await.is_err());
        let drain = tokio::spawn({
            let shutdown = shutdown.clone();
            async move { shutdown.finish().await }
        });
        assert!(!request.is_finished());
        release.notify_one();
        assert_eq!(request.await.unwrap(), "finished");
        tokio::time::timeout(Duration::from_secs(1), drain)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn stalled_request_is_cut_at_drain_bound() {
        let started = Arc::new(tokio::sync::Notify::new());
        let app = Router::new().route(
            "/",
            get({
                let started = started.clone();
                move || {
                    let started = started.clone();
                    async move {
                        started.notify_one();
                        std::future::pending::<&'static str>().await
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Shutdown::default();
        let serving = tokio::spawn(crate::serve_listener_until(listener, app, shutdown.clone()));
        let request = tokio::spawn(async move { reqwest::get(format!("http://{addr}/")).await });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let before = tokio::time::Instant::now();
        shutdown.finish().await;
        assert!(before.elapsed() >= DRAIN_TIMEOUT);
        assert!(before.elapsed() < DRAIN_TIMEOUT + Duration::from_secs(2));
        assert!(
            tokio::time::timeout(Duration::from_secs(1), request)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        serving.await.unwrap().unwrap();
    }
}
