//! Whether the app is in front, for work that should not go on behind other apps.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use flequit_platform::{LifecycleEvent, LifecycleObserver, Platform, PlatformError};

/// Follows the lifecycle of the app. Always in front where the platform reports
/// none, as on the desktop.
#[derive(Debug, Default)]
pub(super) struct Foreground {
    is_behind: AtomicBool,
    /// How often the app came back to the front.
    visits: AtomicU32,
}

impl Foreground {
    /// Follows `platform` for as long as the result lives.
    pub(super) fn follow(platform: &dyn Platform) -> Arc<Self> {
        let foreground = Arc::new(Self::default());
        let observer: Arc<dyn LifecycleObserver> = foreground.clone();
        match platform.subscribe_lifecycle(observer) {
            Ok(()) | Err(PlatformError::Unsupported(_)) => {}
            Err(error) => tracing::warn!(%error, "could not follow the lifecycle for syncing"),
        }
        foreground
    }

    pub(super) fn is_in_front(&self) -> bool {
        !self.is_behind.load(Ordering::SeqCst)
    }

    /// Changes each time the app comes back to the front.
    pub(super) fn visits(&self) -> u32 {
        self.visits.load(Ordering::SeqCst)
    }

    /// Whether the app has stayed in front since [`Self::visits`] gave `visit`.
    /// A process that was frozen meanwhile notices it this way.
    pub(super) fn has_stayed(&self, visit: u32) -> bool {
        self.is_in_front() && self.visits() == visit
    }
}

impl LifecycleObserver for Foreground {
    fn on_event(&self, event: LifecycleEvent) {
        match event {
            LifecycleEvent::Suspend => self.is_behind.store(true, Ordering::SeqCst),
            LifecycleEvent::Resume => {
                // The first one on start does not follow a suspension.
                if self.is_behind.swap(false, Ordering::SeqCst) {
                    self.visits.fetch_add(1, Ordering::SeqCst);
                }
            }
            LifecycleEvent::LowMemory => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_visit_ends_when_the_app_goes_behind() {
        let foreground = Foreground::default();
        foreground.on_event(LifecycleEvent::Resume);
        let visit = foreground.visits();
        assert_eq!(visit, 0, "starting is not coming back");
        assert!(foreground.has_stayed(visit));

        foreground.on_event(LifecycleEvent::Suspend);
        assert!(!foreground.is_in_front());
        assert!(!foreground.has_stayed(visit));

        foreground.on_event(LifecycleEvent::Resume);
        assert!(foreground.is_in_front());
        assert!(!foreground.has_stayed(visit), "it was away in between");
        assert!(foreground.has_stayed(foreground.visits()));
    }
}
