//! The app lock: hides everything until the system has recognised the device's owner.
//!
//! Locks at startup and when the user comes back after [`LOCK_AFTER`]. It only
//! covers the screen; the data on the device is as readable as before. So a
//! device that lost its PIN or password opens the app rather than shut its owner out.
//!
//! Design: `docs/ja/develop/design/data/authentication.md`

use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, TimeDelta, Utc};
use flequit_platform::runtime::Handle;
use flequit_platform::{Capability, Platform, PlatformResult, UserVerification};
use slint::{ComponentHandle, Weak};

use super::report_error;
use crate::bindings::{Actions, AppState, AppWindow, I18n, SettingsState};
use crate::viewmodels::settings::SettingsViewModel;

/// How long the user may be away before the app locks.
const LOCK_AFTER: TimeDelta = TimeDelta::minutes(5);

/// Whether the app is locked, and since when the user is away.
///
/// Uses the time of day: the clocks that only run forward stand still while
/// some systems sleep.
#[derive(Debug, Default)]
pub(super) struct LockState {
    is_locked: bool,
    /// The system's dialog is open for the lock screen.
    is_asking: bool,
    left_at: Option<DateTime<Utc>>,
}

impl LockState {
    fn lock(&mut self) {
        self.is_locked = true;
        self.left_at = None;
    }

    fn leave(&mut self, now: DateTime<Utc>) {
        // While locked, it is the system's dialog that takes the focus away.
        if !self.is_locked {
            self.left_at.get_or_insert(now);
        }
    }

    /// Returns whether the app locks now.
    fn come_back(&mut self, now: DateTime<Utc>, is_enabled: bool) -> bool {
        let Some(left_at) = self.left_at.take() else {
            return false;
        };
        let away = now - left_at;
        // A clock that was set back says nothing about the time away.
        let locks = is_enabled && !(TimeDelta::zero()..LOCK_AFTER).contains(&away);
        if locks {
            self.lock();
        }
        locks
    }

    /// Returns whether to open the dialog: not when it is open already.
    fn start_asking(&mut self) -> bool {
        let starts = self.is_locked && !self.is_asking;
        self.is_asking |= starts;
        starts
    }

    fn finish_asking(&mut self, opens: bool) {
        self.is_asking = false;
        if opens {
            *self = Self::default();
        }
    }
}

/// Whether the answer opens a locked app.
fn opens(answer: &PlatformResult<UserVerification>) -> bool {
    matches!(
        answer,
        Ok(UserVerification::Verified | UserVerification::NotSetUp)
    )
}

/// A handle on the lock of one window. Clones work on the same lock.
#[derive(Clone)]
pub struct AppLock {
    state: Arc<Mutex<LockState>>,
    settings: Arc<SettingsViewModel>,
    platform: Arc<dyn Platform>,
    runtime: Handle,
    weak: Weak<AppWindow>,
}

impl AppLock {
    pub(super) fn new(
        state: Arc<Mutex<LockState>>,
        settings: Arc<SettingsViewModel>,
        platform: Arc<dyn Platform>,
        runtime: Handle,
        weak: Weak<AppWindow>,
    ) -> Self {
        Self {
            state,
            settings,
            platform,
            runtime,
            weak,
        }
    }

    pub(super) fn bind(&self, window: &AppWindow) {
        let actions = window.global::<Actions>();
        let lock = self.clone();
        actions.on_unlock(move || lock.ask());
        let lock = self.clone();
        actions.on_update_app_lock(move |is_on| lock.change_setting(is_on));
    }

    /// Locks before the first frame when the user has turned the lock on.
    pub fn lock_at_start(&self, window: &AppWindow) {
        if self.is_enabled() {
            self.state().lock();
            window.global::<AppState>().set_locked(true);
        }
    }

    /// The app went to the background or its window lost the focus. May be
    /// called from any thread, and more than once.
    pub fn leave(&self) {
        self.state().leave(Utc::now());
    }

    /// The counterpart of [`Self::leave`]. Locks after too long a time away.
    pub fn come_back(&self) {
        let is_enabled = self.is_enabled();
        if !self.state().come_back(Utc::now(), is_enabled) {
            return;
        }
        tracing::info!("locking after a while away");
        // At once where possible, so that no frame shows the content.
        match self.weak.upgrade() {
            Some(window) => window.global::<AppState>().set_locked(true),
            None => self.post(|window| window.global::<AppState>().set_locked(true)),
        }
    }

    fn is_enabled(&self) -> bool {
        self.platform
            .capabilities()
            .has(Capability::OsAuthentication)
            && self.settings.app_lock()
    }

    /// Opens the system's dialog for the lock screen.
    fn ask(&self) {
        let Some(window) = self.weak.upgrade() else {
            return;
        };
        if !self.state().start_asking() {
            return;
        }
        let app_state = window.global::<AppState>();
        app_state.set_unlocking(true);
        app_state.set_unlock_failed(false);
        let reason = window.global::<I18n>().invoke_unlock_reason();
        let lock = self.clone();
        self.runtime.spawn(async move {
            let answer = lock.platform.verify_user(&reason).await;
            let opens = opens(&answer);
            let has_failed = answer
                .inspect_err(|error| tracing::warn!(%error, "could not ask who is there"))
                .is_err();
            // Before the window hears of it: coming back from the dialog must
            // not count as coming back to an unlocked app.
            lock.state().finish_asking(opens);
            lock.post(move |window| {
                let app_state = window.global::<AppState>();
                app_state.set_unlocking(false);
                app_state.set_unlock_failed(has_failed);
                app_state.set_locked(!opens);
            });
        });
    }

    /// Turns the lock on or off once the system has recognised the owner.
    ///
    /// Asked for turning it on too, so nobody locks themselves out with a
    /// dialog that does not work.
    fn change_setting(&self, is_on: bool) {
        let Some(window) = self.weak.upgrade() else {
            return;
        };
        let settings = window.global::<SettingsState>();
        if settings.get_app_lock_busy() {
            return;
        }
        settings.set_app_lock_busy(true);
        let reason = window.global::<I18n>().invoke_app_lock_change_reason();
        let lock = self.clone();
        self.runtime.spawn(async move {
            let answer = lock.platform.verify_user(&reason).await;
            let is_verified = match answer {
                Ok(UserVerification::Verified) => true,
                Ok(UserVerification::Refused) => false,
                Ok(UserVerification::NotSetUp) => {
                    report_error(&lock.weak, "app-lock.not-set-up");
                    false
                }
                Err(error) => {
                    tracing::warn!(%error, "could not ask who is there");
                    report_error(&lock.weak, "app-lock.failed");
                    false
                }
            };
            let view_model = Arc::clone(&lock.settings);
            lock.post(move |window| {
                window.global::<SettingsState>().set_app_lock_busy(false);
                if is_verified {
                    view_model.set_app_lock(&window, is_on);
                }
            });
        });
    }

    fn state(&self) -> MutexGuard<'_, LockState> {
        self.state.lock().expect("app lock state poisoned")
    }

    fn post(&self, update: impl FnOnce(AppWindow) + Send + 'static) {
        if let Err(error) = self.weak.upgrade_in_event_loop(update) {
            tracing::error!(%error, "could not show the state of the app lock");
        }
    }
}

#[cfg(test)]
mod tests {
    use flequit_platform::PlatformError;

    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::minutes(minute)
    }

    #[test]
    fn a_long_time_away_locks_and_a_short_one_does_not() {
        let mut state = LockState::default();
        state.leave(at(0));
        assert!(!state.come_back(at(4), true));
        // The time away starts over.
        state.leave(at(4));
        // Another window event of the same absence.
        state.leave(at(8));
        assert!(state.come_back(at(9), true));
        assert!(state.is_locked);
        // Only the change is reported.
        assert!(!state.come_back(at(60), true));
    }

    #[test]
    fn a_clock_set_back_locks() {
        let mut state = LockState::default();
        state.leave(at(10));
        assert!(state.come_back(at(9), true));
    }

    #[test]
    fn nothing_locks_while_the_lock_is_off() {
        let mut state = LockState::default();
        state.leave(at(0));
        assert!(!state.come_back(at(60), false));
        assert!(!state.is_locked);
    }

    #[test]
    fn the_dialog_opens_once_and_again_after_a_refusal() {
        let mut state = LockState::default();
        assert!(!state.start_asking(), "nothing to unlock");
        state.lock();
        assert!(state.start_asking());
        assert!(!state.start_asking());
        state.finish_asking(false);
        assert!(state.is_locked);
        assert!(state.start_asking());
        state.finish_asking(true);
        assert!(!state.is_locked);
    }

    #[test]
    fn a_slow_dialog_does_not_lock_again() {
        let mut state = LockState::default();
        state.lock();
        assert!(state.start_asking());
        // The dialog takes the focus, and gives it back after the answer.
        state.leave(at(0));
        state.finish_asking(true);
        assert!(!state.come_back(at(60), true));
    }

    #[test]
    fn only_an_owner_or_a_device_without_a_lock_opens_the_app() {
        assert!(opens(&Ok(UserVerification::Verified)));
        assert!(opens(&Ok(UserVerification::NotSetUp)));
        assert!(!opens(&Ok(UserVerification::Refused)));
        assert!(!opens(&Err(PlatformError::UserVerification("busy".into()))));
    }
}
