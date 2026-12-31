//! Touch ID, or the login password, through the LocalAuthentication framework.

use std::sync::mpsc;

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_foundation::{NSError, NSString};
use objc2_local_authentication::{LAContext, LAPolicy};

use crate::user_verification::reason_or_name;
use crate::{PlatformError, PlatformResult, UserVerification};

/// Touch ID, falling back to the password of the user's macOS account.
const POLICY: LAPolicy = LAPolicy::DeviceOwnerAuthentication;

// `LAError` codes. The constants of the framework are typed as an error enum;
// these are its documented values.
const AUTHENTICATION_FAILED: isize = -1;
const USER_CANCEL: isize = -2;
const USER_FALLBACK: isize = -3;
const SYSTEM_CANCEL: isize = -4;
const PASSCODE_NOT_SET: isize = -5;
const APP_CANCEL: isize = -9;

pub(in crate::platform) fn is_set_up() -> bool {
    // SAFETY: a fresh context, used on this thread only.
    unsafe { LAContext::new().canEvaluatePolicy_error(POLICY) }.is_ok()
}

/// Shows the dialog and blocks until it is answered.
pub(in crate::platform) fn verify(reason: &str) -> PlatformResult<UserVerification> {
    let (sender, receiver) = mpsc::channel();
    let reply = RcBlock::new(move |is_verified: Bool, error: *mut NSError| {
        // SAFETY: the framework passes null or an error that outlives the call.
        let error = unsafe { error.as_ref() }
            .map(|error| (error.code(), error.localizedDescription().to_string()));
        // The receiver waits below for as long as the dialog is open.
        let _ = sender.send((is_verified.as_bool(), error));
    });
    // Kept until the answer is there: releasing the context closes the dialog.
    // SAFETY: a fresh context, used on this thread only.
    let context = unsafe { LAContext::new() };
    // SAFETY: the reason is not empty, which the framework answers with an
    // exception, and the block only touches what it owns.
    unsafe {
        context.evaluatePolicy_localizedReason_reply(
            POLICY,
            &NSString::from_str(reason_or_name(reason)),
            &reply,
        );
    }
    // The block holds the only sender, so a framework that drops it unanswered
    // must not leave this thread waiting.
    drop(reply);
    let answer = receiver.recv();
    drop(context);

    match answer {
        Ok((true, _)) => Ok(UserVerification::Verified),
        Ok((false, Some((PASSCODE_NOT_SET, _)))) => Ok(UserVerification::NotSetUp),
        Ok((
            false,
            Some((
                AUTHENTICATION_FAILED | USER_CANCEL | USER_FALLBACK | SYSTEM_CANCEL | APP_CANCEL,
                _,
            )),
        )) => Ok(UserVerification::Refused),
        Ok((false, error)) => Err(PlatformError::UserVerification(
            error.map_or_else(|| "no reason given".to_string(), |(_, text)| text),
        )),
        Err(_) => Err(PlatformError::UserVerification(
            "the dialog went away unanswered".to_string(),
        )),
    }
}
