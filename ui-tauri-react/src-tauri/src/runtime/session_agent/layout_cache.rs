//! Remembers the screen layout between the daemon's once-a-second requests.
//!
//! On Cinnamon every read starts the bundled gdctl, a Python program taking
//! about 0.1 s of processor time. Muffin signals each layout change, so the
//! last answer holds until then. Used only while something watches for those
//! signals; otherwise, and on the other desktops, every request reads anew.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::models::DisplayLayout;

/// Read again after this long even without a signal, in case one was missed.
const MAX_AGE: Duration = Duration::from_secs(60);

pub(super) static LAYOUT: LayoutCache = LayoutCache::new();

pub(super) struct LayoutCache(Mutex<State>);

struct State {
    watched: bool,
    /// Counts the changes, so a read that one overtook is not kept.
    changes: u64,
    layout: Option<(Instant, DisplayLayout)>,
}

impl LayoutCache {
    const fn new() -> Self {
        Self(Mutex::new(State {
            watched: false,
            changes: 0,
            layout: None,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The remembered layout, or a new one from `read`. Errors are not kept.
    pub(super) fn get(
        &self,
        read: impl FnOnce() -> Result<DisplayLayout, String>,
    ) -> Result<DisplayLayout, String> {
        let changes = {
            let state = self.state();
            if let Some((at, layout)) = &state.layout {
                if at.elapsed() < MAX_AGE {
                    return Ok(layout.clone());
                }
            }
            state.changes
        };
        // Not under the lock: a change signalled meanwhile must get through.
        let layout = read()?;
        let mut state = self.state();
        if state.watched && state.changes == changes {
            state.layout = Some((Instant::now(), layout.clone()));
        }
        Ok(layout)
    }

    /// The layout changed, or may have.
    pub(super) fn forget(&self) {
        let mut state = self.state();
        state.changes += 1;
        state.layout = None;
    }

    /// Remembers layouts until the returned guard is dropped.
    pub(super) fn watch(&self) -> Watched<'_> {
        self.forget();
        self.state().watched = true;
        Watched(self)
    }
}

pub(super) struct Watched<'a>(&'a LayoutCache);

impl Drop for Watched<'_> {
    fn drop(&mut self) {
        self.0.state().watched = false;
        self.0.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn empty() -> Result<DisplayLayout, String> {
        Ok(DisplayLayout { displays: vec![] })
    }

    #[test]
    fn reads_again_only_after_a_change() {
        let cache = LayoutCache::new();
        let _watched = cache.watch();
        let reads = Cell::new(0);
        let get = || {
            cache.get(|| {
                reads.set(reads.get() + 1);
                empty()
            })
        };
        get().unwrap();
        get().unwrap();
        assert_eq!(reads.get(), 1);
        cache.forget();
        get().unwrap();
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn keeps_nothing_without_a_watcher() {
        let cache = LayoutCache::new();
        cache.get(empty).unwrap();
        assert!(cache.get(|| Err("read".into())).is_err());
        drop(cache.watch());
        cache.get(empty).unwrap();
        assert!(cache.get(|| Err("read".into())).is_err());
    }

    #[test]
    fn drops_a_layout_that_changed_while_it_was_read() {
        let cache = LayoutCache::new();
        let _watched = cache.watch();
        cache
            .get(|| {
                cache.forget();
                empty()
            })
            .unwrap();
        assert!(cache.get(|| Err("read".into())).is_err());
    }

    #[test]
    fn keeps_no_errors() {
        let cache = LayoutCache::new();
        let _watched = cache.watch();
        assert!(cache.get(|| Err("no answer".into())).is_err());
        assert!(cache.get(empty).is_ok());
    }
}
