//! Coming back from a login page in the browser.
//!
//! A phone closes an app's listening socket while the browser is in front, so
//! the page leads to an address that the system hands to the app instead. Any
//! other app may open such an address too: the caller has to check that an
//! answer belongs to the login it started.

use tokio::sync::mpsc;

/// The address that leads back to the app.
///
/// `mobile/android/app/src/main/AndroidManifest.xml` and `FlequitBridge.swift`
/// name the same scheme, and the sync server accepts exactly this address.
#[allow(dead_code)] // Only the mobile backends use it.
pub(crate) const LOGIN_REDIRECT: &str = "com.varubogu.flequit:/callback";

/// The addresses that reach the app while a login page is open.
#[derive(Debug)]
pub struct LoginReturns(mpsc::UnboundedReceiver<String>);

/// The backend's end of [`LoginReturns`]. Dropping it ends the login.
#[derive(Debug, Clone)]
pub struct LoginReturnSender(mpsc::UnboundedSender<String>);

impl LoginReturns {
    pub fn channel() -> (LoginReturnSender, Self) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (LoginReturnSender(sender), Self(receiver))
    }

    /// The next address, or `None` when the login page was closed.
    pub async fn next(&mut self) -> Option<String> {
        self.0.recv().await
    }
}

impl LoginReturnSender {
    /// Hands over an address. Nothing happens when nobody waits any more.
    pub fn send(&self, address: String) {
        let _ = self.0.send(address);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answers_arrive_until_the_page_is_closed() {
        let (sender, mut returns) = LoginReturns::channel();
        sender.send("first".into());
        sender.send("second".into());
        drop(sender);
        assert_eq!(returns.next().await.as_deref(), Some("first"));
        assert_eq!(returns.next().await.as_deref(), Some("second"));
        assert_eq!(returns.next().await, None);
    }
}
