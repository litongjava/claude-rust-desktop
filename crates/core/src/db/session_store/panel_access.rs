//! Bounded store access for an interactive task-panel snapshot or effect.
use super::layout;
use anyhow::Result;
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

thread_local! {
    static REQUEST: RefCell<Option<(Arc<AtomicBool>, Instant)>> = const { RefCell::new(None) };
}

pub fn attempt<T>(
    closed: &Arc<AtomicBool>,
    until: Instant,
    body: impl FnOnce() -> Result<T>,
) -> Result<T> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REQUEST.replace(None);
        }
    }
    REQUEST.replace(Some((closed.clone(), until)));
    let _reset = Reset;
    checkpoint()?;
    layout::without_lifecycle_wait(body)
}

pub fn checkpoint() -> Result<()> {
    anyhow::ensure!(!expired(), "Task panel closed or request expired");
    Ok(())
}

fn expired() -> bool {
    REQUEST.with_borrow(|scope| {
        scope.as_ref().is_some_and(|(closed, until)| {
            closed.load(Ordering::Acquire) || Instant::now() >= *until
        })
    })
}

pub(crate) fn active() -> bool {
    REQUEST.with_borrow(Option::is_some)
}

#[derive(Debug, thiserror::Error)]
#[error("Task store busy")]
pub(super) struct Busy;

pub fn busy(error: &anyhow::Error) -> bool {
    error.is::<layout::LifecycleBusy>()
        || error.is::<Busy>()
        || error
            .downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error_code())
            .is_some_and(|code| {
                matches!(
                    code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
            })
}

pub(crate) fn bound_connection(conn: &rusqlite::Connection) -> Result<()> {
    if active() {
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.progress_handler(1000, Some(expired));
    }
    Ok(())
}
