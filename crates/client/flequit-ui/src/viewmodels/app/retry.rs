//! What "Retry" on the error strip does.
//!
//! A write that did not get through takes the user's input back off the screen,
//! so the strip offers to run it again with the same values. The offer stands
//! only where that can end differently ([`UiError::is_retryable`]), and only
//! until the next write starts: run after a newer one, it could undo it.

use std::fmt;
use std::sync::{Arc, Mutex};

use flequit_platform::runtime::Handle;
use slint::{ComponentHandle, Weak};

use super::{SharedState, report_error, show_error};
use crate::UiError;
use crate::adapters::datetime::DisplayTimezone;
use crate::bindings::{AppState, AppWindow};

/// What running a write again needs, besides what the write captured.
pub(super) struct Context<'a> {
    pub weak: &'a Weak<AppWindow>,
    pub state: &'a Arc<Mutex<SharedState>>,
    pub runtime: &'a Handle,
    pub timezone: DisplayTimezone,
}

// dyn justified: each write captures its own values, so the set of closures is
// open, and only the last one is kept.
type Again = Box<dyn FnOnce(&Context) + Send>;

pub(super) enum Offer {
    /// Reading everything again; what is shown may be out of date.
    Reload,
    Write(Again),
}

/// Tells a write apart from the ones that started after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ticket(u64);

#[derive(Default)]
pub(super) struct RetrySlot {
    latest: u64,
    offer: Option<Offer>,
}

impl fmt::Debug for RetrySlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetrySlot")
            .field("latest", &self.latest)
            .field("has_offer", &self.offer.is_some())
            .finish()
    }
}

impl RetrySlot {
    /// Starts a write. Says whether that took an offer back.
    fn begin(&mut self) -> (Ticket, bool) {
        self.latest = self.latest.wrapping_add(1);
        (Ticket(self.latest), self.offer.take().is_some())
    }

    /// Offers to run the write of `ticket` again, unless a newer one started.
    fn offer(&mut self, ticket: Ticket, again: Again) -> bool {
        let is_latest = ticket.0 == self.latest;
        if is_latest {
            self.offer = Some(Offer::Write(again));
        }
        is_latest
    }

    pub(super) fn offer_reload(&mut self) {
        self.offer = Some(Offer::Reload);
    }

    pub(super) fn take(&mut self) -> Option<Offer> {
        self.offer.take()
    }
}

/// To be called when a write starts, from any thread.
pub(super) fn begin(weak: &Weak<AppWindow>, state: &Arc<Mutex<SharedState>>) -> Ticket {
    let (ticket, had_offer) = state.lock().expect("shared state poisoned").retry.begin();
    if had_offer {
        let posted = weak.upgrade_in_event_loop(|window| {
            window.global::<AppState>().set_error_retryable(false);
        });
        if let Err(error) = posted {
            tracing::error!(%error, "could not take back the offer to retry");
        }
    }
    ticket
}

/// Shows that the write of `ticket` failed. `again` runs it once more.
pub(super) fn report_failed_write(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    ticket: Ticket,
    error: &UiError,
    code: &'static str,
    again: impl FnOnce(&Context) + Send + 'static,
) {
    if !error.is_retryable() {
        return report_error(weak, code);
    }
    let state = Arc::clone(state);
    let posted = weak.upgrade_in_event_loop(move |window| {
        let is_offered = state
            .lock()
            .expect("shared state poisoned")
            .retry
            .offer(ticket, Box::new(again));
        show_error(&window, code, is_offered);
    });
    if let Err(error) = posted {
        tracing::error!(%error, code, "could not deliver an error to the UI thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_write_is_offered_again() {
        let mut slot = RetrySlot::default();
        let (first, _) = slot.begin();
        let (second, had_offer) = slot.begin();
        assert!(!had_offer);

        assert!(!slot.offer(first, Box::new(|_| {})));
        assert!(slot.take().is_none());
        assert!(slot.offer(second, Box::new(|_| {})));
        assert!(matches!(slot.take(), Some(Offer::Write(_))));
        assert!(slot.take().is_none(), "an offer is good for one retry");
    }

    #[test]
    fn a_new_write_takes_the_offer_back() {
        let mut slot = RetrySlot::default();
        let (ticket, _) = slot.begin();
        assert!(slot.offer(ticket, Box::new(|_| {})));
        let (_, had_offer) = slot.begin();
        assert!(had_offer);
        assert!(slot.take().is_none());
    }
}
