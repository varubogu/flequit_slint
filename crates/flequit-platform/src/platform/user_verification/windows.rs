//! Windows Hello: face, fingerprint or PIN.

use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, HSTRING, factory};
use windows_future::IAsyncOperation;

use crate::user_verification::reason_or_name;
use crate::{PlatformError, PlatformResult, UserVerification};

pub(in crate::platform) fn is_set_up() -> bool {
    // On a thread of its own: waiting would block the message queue of a thread
    // that already has a window.
    let availability = std::thread::spawn(|| UserConsentVerifier::CheckAvailabilityAsync()?.join())
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
    match availability {
        // Busy with another app is only for now.
        Ok(availability) => {
            availability == UserConsentVerifierAvailability::Available
                || availability == UserConsentVerifierAvailability::DeviceBusy
        }
        Err(error) => {
            tracing::warn!(%error, "could not ask whether Windows Hello is set up");
            false
        }
    }
}

/// Shows the dialog and blocks until it is answered.
pub(in crate::platform) fn verify(reason: &str) -> PlatformResult<UserVerification> {
    let result = request(&HSTRING::from(reason_or_name(reason)))
        .map_err(|error| PlatformError::UserVerification(error.to_string()))?;
    match result {
        UserConsentVerificationResult::Verified => Ok(UserVerification::Verified),
        UserConsentVerificationResult::Canceled
        | UserConsentVerificationResult::RetriesExhausted => Ok(UserVerification::Refused),
        UserConsentVerificationResult::DeviceNotPresent
        | UserConsentVerificationResult::NotConfiguredForUser
        | UserConsentVerificationResult::DisabledByPolicy => Ok(UserVerification::NotSetUp),
        other => Err(PlatformError::UserVerification(format!(
            "Windows Hello answered with {}",
            other.0
        ))),
    }
}

fn request(reason: &HSTRING) -> windows::core::Result<UserConsentVerificationResult> {
    let Some(window) = own_window() else {
        return UserConsentVerifier::RequestVerificationAsync(reason)?.join();
    };
    // A dialog without an owner can open behind the app.
    let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
    // SAFETY: the window belongs to this process, and the system answers with an
    // error when it is gone by now.
    let operation: IAsyncOperation<UserConsentVerificationResult> =
        unsafe { interop.RequestVerificationForWindowAsync(window, reason)? };
    operation.join()
}

/// The app's window, or `None` while it is not on the screen.
fn own_window() -> Option<HWND> {
    unsafe extern "system" fn visit(window: HWND, found: LPARAM) -> BOOL {
        let mut process = 0;
        // SAFETY: the system passes a window that exists during the call.
        let is_shown = unsafe {
            GetWindowThreadProcessId(window, Some(&mut process));
            IsWindowVisible(window).as_bool()
        };
        if !is_shown || process != std::process::id() {
            return TRUE;
        }
        // SAFETY: `found` is the address `own_window` passes, which outlives
        // the enumeration.
        unsafe { *(found.0 as *mut Option<HWND>) = Some(window) };
        BOOL(0)
    }

    let mut found: Option<HWND> = None;
    // SAFETY: `visit` runs only during this call and gets a pointer that is
    // valid for all of it. Stopping early is reported as an error, which says
    // nothing.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}
