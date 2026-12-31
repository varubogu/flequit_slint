//! The entry points for `web/start.js`: [`connect`], then [`Session::open`].
//! [`is_unsafe_to_leave`] is asked when the page is about to close, [`reconnect`]
//! is called when the network is back.

use std::cell::RefCell;
use std::sync::Arc;

use flequit_infrastructure_web::{
    AccessToken, BrowserTransport, Login, WebIdentity, WebRepositories,
};
use flequit_model::types::id_types::UserId;
use flequit_platform::SystemLogWriter;
use flequit_platform::runtime::Handle;
use slint::ComponentHandle;
use wasm_bindgen::prelude::{JsError, wasm_bindgen};

use crate::Page;

thread_local! {
    /// Kept here because [`Session::open`] does not return in a browser.
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

/// Someone's data, read from the server and ready to be shown.
#[wasm_bindgen]
pub struct Session {
    repositories: WebRepositories,
}

/// Reads everything `user` can see on `server`, and keeps exchanging changes with
/// it from then on. `root` is the user's signing root in hex. The token stays in
/// memory; `login` gives a new one when it has expired, and signs out.
///
/// Fails with the reason when the server cannot be reached or turns the token
/// down.
#[wasm_bindgen]
pub async fn connect(
    server: String,
    token: String,
    user: String,
    root: String,
    email: String,
    login: Login,
) -> Result<Session, JsError> {
    // Turns a Rust panic into a readable JS stack trace instead of the
    // "unreachable executed" the browser would otherwise show.
    console_error_panic_hook::set_once();
    init_logging();
    let identity = WebIdentity {
        user_id: UserId::try_from_str(&user).map_err(|error| JsError::new(&error.to_string()))?,
        root,
        server_url: server.clone(),
        email,
    };
    let transport = BrowserTransport::new(&server, AccessToken::new(token), login);
    let (repositories, link) = flequit_infrastructure_web::connect(identity, transport);
    link.load().await?;
    wasm_bindgen_futures::spawn_local(link.run());
    Ok(Session { repositories })
}

#[wasm_bindgen]
impl Session {
    /// Opens the window and runs the event loop. This does not return: winit
    /// hands control back to the browser by throwing. Must not be called from
    /// `async` Rust code, which would not survive that.
    ///
    /// `font` adds the characters Slint's built-in font lacks: a browser build
    /// cannot use the fonts of the device.
    pub fn open(self, language: &str, font: Vec<u8>) -> Result<(), JsError> {
        let platform = flequit_platform::current()?;
        let page = Page::open(self.repositories, platform, Handle::default(), language)?;
        add_font(font);
        let window = page.window().clone_strong();
        PAGE.set(Some(page));
        window.run()?;
        Ok(())
    }
}

/// Whether closing the page now would lose changes. Also ends an undo offer, so
/// it is only to be called when the page may be about to close.
#[wasm_bindgen]
pub fn is_unsafe_to_leave() -> bool {
    PAGE.with_borrow(|page| page.as_ref().is_some_and(Page::is_unsafe_to_leave))
}

/// To be called when the device is on a network again.
#[wasm_bindgen]
pub fn reconnect() {
    PAGE.with_borrow(|page| {
        if let Some(page) = page {
            page.reconnect();
        }
    });
}

/// Logs to the developer console, which adds the time itself.
fn init_logging() {
    let Some(writer) = SystemLogWriter::current() else {
        return;
    };
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || writer.clone());
    // Set already when connecting again after a failure.
    let _ = subscriber.try_init();
}

/// Uses `font` for Japanese, after the built-in one.
fn add_font(font: Vec<u8>) {
    use slint::fontique_010::{fontique, shared_collection};

    let mut collection = shared_collection();
    let fonts = collection.register_fonts(fontique::Blob::new(Arc::new(font)), None);
    for script in ["Hira", "Kana", "Hani", "Zyyy"] {
        collection.append_fallbacks(
            fontique::FallbackKey::new(fontique::Script::from_str_unchecked(script), None),
            fonts.iter().map(|(family, _)| *family),
        );
    }
}
