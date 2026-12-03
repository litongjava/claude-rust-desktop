//! Bounded store access for an interactive task-panel snapshot or effect.
use super::layout;
use anyhow::Result;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

pub struct Budget {
    until: Cell<Instant>,
    furthest: Cell<usize>,
}

impl Budget {
    pub fn new(until: Instant) -> Self {
        Self {
            until: Cell::new(until),
            furthest: Cell::new(0),
        }
    }

    pub fn open(&self) -> bool {
        Instant::now() < self.until.get()
    }
}

thread_local! {
    static REQUEST: RefCell<Option<(Rc<Budget>, Rc<dyn Fn() -> bool>)>> = const { RefCell::new(None) };
}

pub fn attempt<T>(
    budget: Rc<Budget>,
    authorized: Rc<dyn Fn() -> bool>,
    body: impl FnOnce() -> Result<T>,
) -> Result<T> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REQUEST.replace(None);
        }
    }
    REQUEST.replace(Some((budget, authorized)));
    let _reset = Reset;
    checkpoint()?;
    layout::without_lifecycle_wait(body)
}

pub fn checkpoint() -> Result<()> {
    anyhow::ensure!(!expired(), "Task panel closed or request expired");
    Ok(())
}

/// A completed effect starts a fresh snapshot. Busy retries keep their progress.
pub fn begin_refresh() {
    REQUEST.with_borrow(|scope| {
        if let Some((budget, _)) = scope {
            budget.furthest.set(0);
            budget.until.set(Instant::now() + Duration::from_secs(2));
        }
    });
}

/// A retry over the same prefix cannot keep a contended record alive.
pub(crate) fn scan_progress(completed: usize) -> Result<()> {
    checkpoint()?;
    REQUEST.with_borrow(|scope| {
        if let Some((budget, _)) = scope {
            if completed > budget.furthest.get() {
                budget.furthest.set(completed);
                budget.until.set(Instant::now() + Duration::from_secs(2));
            }
        }
    });
    Ok(())
}

fn expired() -> bool {
    REQUEST.with_borrow(|scope| {
        scope
            .as_ref()
            .is_some_and(|(budget, authorized)| !budget.open() || !authorized())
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
