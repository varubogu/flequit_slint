//! Linux has no dialog for this that every desktop environment provides.

use crate::{PlatformError, PlatformResult, UserVerification};

pub(in crate::platform) fn is_set_up() -> bool {
    false
}

pub(in crate::platform) fn verify(_reason: &str) -> PlatformResult<UserVerification> {
    Err(PlatformError::Unsupported("verifying the user"))
}
