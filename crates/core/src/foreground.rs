//! Only a foreground frontend installs a process-local admission policy.
use std::{cell::Cell, future::Future, io, sync::OnceLock};

pub static ADMITTED: OnceLock<fn(u64) -> bool> = OnceLock::new();
tokio::task_local! { pub static SCOPE: Cell<u64>; }

pub fn scope() -> u64 {
    SCOPE.try_with(Cell::get).unwrap_or_default()
}

/// Capture before spawning. A detached task cannot acquire a later scope.
pub fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    SCOPE.scope(Cell::new(scope()), future)
}

#[derive(Debug, thiserror::Error)]
#[error("Foreground admission is closed")]
struct Stopped;

pub fn refused(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|cause| cause.get_ref().is_some_and(|inner| inner.is::<Stopped>()))
}

pub fn check() -> io::Result<()> {
    if ADMITTED.get().is_none_or(|allowed| allowed(scope())) {
        Ok(())
    } else {
        Err(io::Error::other(Stopped))
    }
}

pub fn launch<T, E: From<io::Error>>(start: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    check()?;
    start()
}

pub async fn send(request: reqwest::RequestBuilder) -> anyhow::Result<reqwest::Response> {
    check()?;
    Ok(request.send().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static OPEN: AtomicU64 = AtomicU64::new(0);

    // The installed policy is process-wide. Give each test its own process
    // and verify the child actually ran the exact test.
    fn isolated(name: &str) -> bool {
        const CHILD: &str = "DCL_TEST_FOREGROUND_BOUNDARY";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("foreground::tests::{name}")])
            .env(CHILD, name)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        false
    }

    fn install() {
        ADMITTED
            .set(|scope| OPEN.load(Ordering::SeqCst) == scope)
            .unwrap();
    }

    #[tokio::test]
    async fn provider_dispatch_requires_current_scope() {
        if !isolated("provider_dispatch_requires_current_scope") {
            return;
        }
        use std::sync::Arc;
        let hits = Arc::new(AtomicU64::new(0));
        let seen = hits.clone();
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                "ok"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let request = || send(client.post(&url));
        request().await.unwrap(); // Worker process without an installed owner.
        install();
        let pending = request();
        OPEN.store(u64::MAX, Ordering::SeqCst);
        assert!(pending.await.is_err());
        OPEN.store(1, Ordering::SeqCst);
        assert!(request().await.is_err()); // An older task after rearm.
        SCOPE.scope(1.into(), request()).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn job_launch_requires_current_scope() {
        if !isolated("job_launch_requires_current_scope") {
            return;
        }
        let starts = Cell::new(0);
        let start = || {
            launch(|| {
                starts.set(starts.get() + 1);
                Ok::<_, io::Error>(())
            })
        };
        start().unwrap(); // A worker owns its own process.
        install();
        OPEN.store(u64::MAX, Ordering::SeqCst);
        assert!(start().is_err());
        OPEN.store(1, Ordering::SeqCst);
        assert!(start().is_err());
        SCOPE.sync_scope(1.into(), start).unwrap();
        assert_eq!(starts.get(), 2);
    }
}
