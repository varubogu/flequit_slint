//! Asking the system to check that the device's owner is there.
//!
//! The check is the system's own: Windows Hello, Touch ID / Face ID or the
//! fingerprint reader, with the device's PIN or password as the way out. The
//! app never sees any of them.

/// What came of [`crate::Platform::verify_user`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserVerification {
    /// The system recognised the device's owner.
    Verified,
    /// The user closed the dialog or was not recognised.
    Refused,
    /// There is nothing to check against any more, because the owner removed
    /// the PIN or password from the device.
    NotSetUp,
}

/// The dialogs refuse to open without a reason, so this stands in for an empty one.
#[allow(dead_code)] // Linux and the browser have no such dialog.
pub(crate) fn reason_or_name(reason: &str) -> &str {
    if reason.trim().is_empty() {
        "Flequit"
    } else {
        reason
    }
}

/// Codes the Java and Swift bridges answer with.
#[allow(dead_code)] // Only the mobile backends use it.
pub(crate) fn from_bridge_code(code: i32) -> crate::PlatformResult<UserVerification> {
    match code {
        0 => Ok(UserVerification::Verified),
        1 => Ok(UserVerification::Refused),
        2 => Ok(UserVerification::NotSetUp),
        // The bridge has logged the reason.
        _ => Err(crate::PlatformError::UserVerification(format!(
            "the bridge answered with code {code}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_bridge_code_never_counts_as_verified() {
        assert!(matches!(
            from_bridge_code(0),
            Ok(UserVerification::Verified)
        ));
        assert!(matches!(from_bridge_code(1), Ok(UserVerification::Refused)));
        assert!(matches!(
            from_bridge_code(2),
            Ok(UserVerification::NotSetUp)
        ));
        assert!(from_bridge_code(3).is_err());
        assert!(from_bridge_code(-1).is_err());
    }
}
