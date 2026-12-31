//! Android backend.
//!
//! Everything here goes through JNI. The `JavaVM` and the `Activity` object are
//! published by `android-activity` through `ndk-context`, so this module needs
//! no initialisation call from `flequit-app` and stays independent of whichever
//! `android-activity` version the UI layer links.
//!
//! Four operations cannot be driven from Rust alone, because Android delivers
//! their results to the `Activity` rather than to the caller:
//!
//! - the Storage Access Framework picker, whose result arrives in
//!   `onActivityResult`;
//! - the login page in the browser, whose answer arrives in `onNewIntent`;
//! - the check that the device's owner is there, whose dialog answers a Java
//!   callback or `onActivityResult`;
//! - lifecycle transitions, which arrive in `onPause` / `onResume` /
//!   `onTrimMemory`.
//!
//! Scheduled reminders cannot either: they fire when this process is gone. The
//! Java side (`Reminders.java`, `ReminderReceiver.java`) keeps and shows them.
//!
//! All are bridged by `mobile/android/app/src/main/java/com/varubogu/flequit/FlequitActivity.java`,
//! which calls the `Java_com_varubogu_flequit_FlequitActivity_*` functions at the
//! bottom of this file. An APK built against a plain `NativeActivity` has no
//! such methods, so those calls fail and are reported as
//! [`PlatformError::Unsupported`].

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Utc};
use jni::objects::{Global, JByteArray, JClass, JObject, JObjectArray, JString, JValue, Reference};
use jni::signature::{RuntimeFieldSignature, RuntimeMethodSignature};
use jni::strings::JNIString;
use jni::{Env, EnvUnowned, JavaVM, Outcome};

use crate::folder_store::{folder_reference, parse_listing};
use crate::login::LOGIN_REDIRECT;
use crate::user_verification::{from_bridge_code, reason_or_name};
use crate::{
    AppPaths, Capabilities, Capability, FileFilter, FileHandle, FolderEntry, FolderStore,
    FormFactor, LifecycleEvent, LifecycleHub, LifecycleObserver, LoginReturnSender, LoginReturns,
    NotificationId, NotificationRequest, PermissionState, Platform, PlatformError, PlatformResult,
    ScheduledNotification, UserVerification,
};

/// `PackageManager.PERMISSION_GRANTED`.
const PERMISSION_GRANTED: i32 = 0;
/// `Build.VERSION_CODES.TIRAMISU`, the first release that gates notifications.
const SDK_TIRAMISU: i32 = 33;
/// `Configuration.smallestScreenWidthDp` above which Android itself calls the
/// device a tablet.
const TABLET_SMALLEST_WIDTH_DP: i32 = 600;
/// `Activity.RESULT_OK`.
const RESULT_OK: i32 = -1;
/// Size of one `InputStream.read` chunk when draining a content URI.
const READ_CHUNK: i32 = 8192;

// --- logcat ---------------------------------------------------------------

/// `ANDROID_LOG_INFO`. The level is already part of the formatted line, so one
/// priority keeps the bridge trivial and the line readable.
const ANDROID_LOG_INFO: c_int = 4;

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// Writes one formatted line to logcat under the `flequit` tag.
pub(super) fn write_to_logcat(line: &str) {
    let Ok(text) = CString::new(line) else {
        // An interior NUL means the line did not come from our formatter;
        // dropping it beats truncating at an arbitrary byte.
        return;
    };
    let tag = c"flequit";
    // SAFETY: both pointers are NUL-terminated and outlive the call, which is
    // all liblog requires of them.
    unsafe {
        __android_log_write(ANDROID_LOG_INFO, tag.as_ptr(), text.as_ptr());
    }
}

// --- JNI plumbing ---------------------------------------------------------

fn jni_error(context: &'static str, error: jni::errors::Error) -> PlatformError {
    tracing::warn!(%error, context, "jni call failed");
    PlatformError::Io {
        path: None,
        source: std::io::Error::other(format!("{context}: {error}")),
    }
}

struct JavaRuntime {
    vm: JavaVM,
    activity: Global<JObject<'static>>,
}

/// The process-wide JVM handle and Activity reference.
///
/// Resolved once: `ndk-context` publishes both before any of our code runs and
/// they stay valid for the life of the process.
fn java_runtime() -> PlatformResult<&'static JavaRuntime> {
    static RUNTIME: OnceLock<Option<JavaRuntime>> = OnceLock::new();

    RUNTIME
        .get_or_init(|| {
            let context = ndk_context::android_context();
            let vm_ptr = context.vm();
            if vm_ptr.is_null() {
                return None;
            }
            // SAFETY: android-activity publishes a valid JavaVM pointer here
            // before the first Rust frame of ours runs. `from_raw` aborts on a
            // null pointer, which the check above rules out.
            let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) };
            let activity = vm
                .attach_current_thread_for_scope(|env| {
                    // SAFETY: `context()` is the Activity's jobject. It is borrowed
                    // just long enough to promote it to a global reference.
                    let activity = unsafe { JObject::from_raw(env, context.context().cast()) };
                    env.new_global_ref(activity)
                })
                .ok()?;
            Some(JavaRuntime { vm, activity })
        })
        .as_ref()
        .ok_or(PlatformError::Unsupported("the android JNI context"))
}

/// Runs `body` with an [`Env`] attached to the calling thread.
///
/// Background threads must attach before touching JNI. The attachment is scoped
/// to this call, so a thread that was not already attached is detached again
/// when `body` returns. On the UI thread attaching is a no-op.
///
/// A failing JNI call usually leaves a Java exception pending, which would
/// poison every later call on the same thread, so it is cleared here.
fn with_env<R>(
    context: &'static str,
    body: impl FnOnce(&mut Env<'_>, &JObject<'static>) -> jni::errors::Result<R>,
) -> PlatformResult<R> {
    let runtime = java_runtime()?;
    runtime
        .vm
        .attach_current_thread_for_scope(|env| {
            let result = body(env, runtime.activity.as_obj());
            if result.is_err() {
                env.exception_describe();
                env.exception_clear();
            }
            result
        })
        .map_err(|error| jni_error(context, error))
}

/// `jni` 0.22 takes method names as modified-UTF-8 [`JNIString`]s and signatures
/// as a parsed [`RuntimeMethodSignature`], not plain `&str`.
fn java_call<'local, 'obj, O>(
    env: &mut Env<'local>,
    obj: O,
    name: &str,
    signature: &str,
    args: &[JValue<'_>],
) -> jni::errors::Result<jni::JValueOwned<'local>>
where
    O: AsRef<JObject<'obj>>,
{
    let name = JNIString::new(name);
    let signature = RuntimeMethodSignature::from_str(signature)?;
    env.call_method(obj, &name, signature.method_signature(), args)
}

fn java_call_static<'local>(
    env: &mut Env<'local>,
    class: &str,
    name: &str,
    signature: &str,
    args: &[JValue<'_>],
) -> jni::errors::Result<jni::JValueOwned<'local>> {
    let class = JNIString::new(class);
    let name = JNIString::new(name);
    let signature = RuntimeMethodSignature::from_str(signature)?;
    env.call_static_method(&class, &name, signature.method_signature(), args)
}

fn java_new<'local>(
    env: &mut Env<'local>,
    class: &str,
    signature: &str,
    args: &[JValue<'_>],
) -> jni::errors::Result<JObject<'local>> {
    let class = JNIString::new(class);
    let signature = RuntimeMethodSignature::from_str(signature)?;
    env.new_object(&class, signature.method_signature(), args)
}

fn java_field<'local, 'obj, O>(
    env: &mut Env<'local>,
    obj: O,
    name: &str,
    signature: &str,
) -> jni::errors::Result<jni::JValueOwned<'local>>
where
    O: AsRef<JObject<'obj>>,
{
    let name = JNIString::new(name);
    let signature = RuntimeFieldSignature::from_str(signature)?;
    env.get_field(obj, &name, signature.field_signature())
}

fn java_static_field<'local>(
    env: &mut Env<'local>,
    class: &str,
    name: &str,
    signature: &str,
) -> jni::errors::Result<jni::JValueOwned<'local>> {
    let class = JNIString::new(class);
    let name = JNIString::new(name);
    let signature = RuntimeFieldSignature::from_str(signature)?;
    env.get_static_field(&class, &name, signature.field_signature())
}

fn java_string<'local>(env: &mut Env<'local>, value: &str) -> jni::errors::Result<JString<'local>> {
    env.new_string(value)
}

fn java_string_array<'local, 'value>(
    env: &mut Env<'local>,
    values: impl ExactSizeIterator<Item = &'value str>,
) -> jni::errors::Result<JObjectArray<'local>> {
    let element_class = JNIString::new("java/lang/String");
    let array = env.new_object_array(values.len() as i32, &element_class, JObject::null())?;
    for (index, value) in values.enumerate() {
        let value = java_string(env, value)?;
        array.set_element(env, index, &value)?;
    }
    Ok(array)
}

fn scheduled_id(request: &NotificationRequest, scheduled_at: &DateTime<Utc>) -> NotificationId {
    NotificationId::scheduled(request.payload.as_deref().unwrap_or_default(), scheduled_at)
}

fn notification_manager<'local>(
    env: &mut Env<'local>,
    activity: &JObject<'_>,
) -> jni::errors::Result<JObject<'local>> {
    let service_name = java_string(env, "notification")?;
    java_call(
        env,
        activity,
        "getSystemService",
        "(Ljava/lang/String;)Ljava/lang/Object;",
        &[JValue::Object(&service_name)],
    )?
    .l()
}

/// Opens an `InputStream` / `OutputStream` for a SAF content URI.
fn content_resolver_stream<'local>(
    env: &mut Env<'local>,
    activity: &JObject<'_>,
    reference: &str,
    method: &'static str,
    signature: &'static str,
    mode: Option<&str>,
) -> jni::errors::Result<JObject<'local>> {
    let resolver = java_call(
        env,
        activity,
        "getContentResolver",
        "()Landroid/content/ContentResolver;",
        &[],
    )?
    .l()?;
    let reference = java_string(env, reference)?;
    let uri = java_call_static(
        env,
        "android/net/Uri",
        "parse",
        "(Ljava/lang/String;)Landroid/net/Uri;",
        &[JValue::Object(&reference)],
    )?
    .l()?;

    match mode {
        Some(mode) => {
            let mode = java_string(env, mode)?;
            java_call(
                env,
                &resolver,
                method,
                signature,
                &[JValue::Object(&uri), JValue::Object(&mode)],
            )?
            .l()
        }
        None => java_call(env, &resolver, method, signature, &[JValue::Object(&uri)])?.l(),
    }
}

// --- activity result bridge -----------------------------------------------

type ResultSender = tokio::sync::oneshot::Sender<Option<FileHandle>>;

fn pending_requests() -> &'static Mutex<HashMap<i32, ResultSender>> {
    static PENDING: OnceLock<Mutex<HashMap<i32, ResultSender>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Request codes only have to be unique among the few picks in flight at once,
/// and Android rejects codes that do not fit in 16 bits.
fn next_request_code() -> i32 {
    static NEXT: AtomicI32 = AtomicI32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed) & 0xffff
}

fn lifecycle_hub() -> &'static LifecycleHub {
    static HUB: OnceLock<LifecycleHub> = OnceLock::new();
    HUB.get_or_init(LifecycleHub::new)
}

/// Who waits for the answer of a login page. The answer is of no use to a
/// process that did not open the page, so nothing is kept without one.
fn login_in_progress() -> std::sync::MutexGuard<'static, Option<LoginReturnSender>> {
    static LOGIN: Mutex<Option<LoginReturnSender>> = Mutex::new(None);
    LOGIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

type VerificationSender = tokio::sync::oneshot::Sender<i32>;

/// Who waits for the answer of the owner check. Replacing it drops an earlier
/// one, whose dialog the system closes when the next opens.
fn pending_verification() -> std::sync::MutexGuard<'static, Option<VerificationSender>> {
    static PENDING: Mutex<Option<VerificationSender>> = Mutex::new(None);
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the device has a PIN, pattern or password. `false` for an APK built
/// against a plain `NativeActivity`.
fn can_verify_user() -> bool {
    with_env("ask for the screen lock", |env, activity| {
        java_call(env, activity, "canVerifyUser", "()Z", &[])?.z()
    })
    .unwrap_or(false)
}

// --- backend --------------------------------------------------------------

pub struct AndroidPlatform {
    capabilities: Capabilities,
    paths: AppPaths,
    form_factor: FormFactor,
}

impl AndroidPlatform {
    pub fn new() -> PlatformResult<Self> {
        let paths = AppPaths::rooted_at(files_dir()?);
        paths.ensure_all_exist()?;

        Ok(Self {
            capabilities: Capabilities::from_supported(
                [
                    Capability::LocalNotification,
                    Capability::FilePicker,
                    Capability::FolderPicker,
                    Capability::BackgroundSync,
                    Capability::CredentialStore,
                    Capability::BrowserLogin,
                ]
                .into_iter()
                .chain(can_verify_user().then_some(Capability::OsAuthentication)),
            ),
            paths,
            // A device we cannot measure is treated as the smaller class, so the
            // layout errs towards fitting rather than overflowing.
            form_factor: form_factor().unwrap_or(FormFactor::Phone),
        })
    }

    /// Opens the SAF picker and waits for `onActivityResult`.
    async fn request_document(
        method: &'static str,
        argument: Option<String>,
    ) -> PlatformResult<Option<FileHandle>> {
        let request_code = next_request_code();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        pending_requests()
            .lock()
            .expect("pending requests poisoned")
            .insert(request_code, sender);

        let started = with_env("start document picker", |env, activity| {
            let request_code = JValue::Int(request_code);
            match &argument {
                Some(argument) => {
                    let argument = java_string(env, argument)?;
                    java_call(
                        env,
                        activity,
                        method,
                        "(Ljava/lang/String;I)V",
                        &[JValue::Object(&argument), request_code],
                    )?
                }
                None => java_call(env, activity, method, "(I)V", &[request_code])?,
            };
            Ok(())
        });

        if started.is_err() {
            pending_requests()
                .lock()
                .expect("pending requests poisoned")
                .remove(&request_code);
            // The method is missing when the APK uses a plain NativeActivity.
            return Err(PlatformError::Unsupported(
                "the android document picker bridge",
            ));
        }

        // The sender is dropped without a value when the activity is recreated
        // mid-pick, which is indistinguishable from the user cancelling.
        Ok(receiver.await.unwrap_or(None))
    }
}

fn files_dir() -> PlatformResult<PathBuf> {
    with_env("resolve files dir", |env, activity| {
        let dir = java_call(env, activity, "getFilesDir", "()Ljava/io/File;", &[])?.l()?;
        let path = java_call(env, &dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?;
        let path = env.cast_local::<JString>(path)?;
        Ok(PathBuf::from(path.try_to_string(env)?))
    })
}

fn form_factor() -> PlatformResult<FormFactor> {
    let smallest_width = with_env("read screen configuration", |env, activity| {
        let resources = java_call(
            env,
            activity,
            "getResources",
            "()Landroid/content/res/Resources;",
            &[],
        )?
        .l()?;
        let configuration = java_call(
            env,
            &resources,
            "getConfiguration",
            "()Landroid/content/res/Configuration;",
            &[],
        )?
        .l()?;
        java_field(env, &configuration, "smallestScreenWidthDp", "I")?.i()
    })?;

    Ok(if smallest_width >= TABLET_SMALLEST_WIDTH_DP {
        FormFactor::Tablet
    } else {
        FormFactor::Phone
    })
}

fn sdk_int() -> PlatformResult<i32> {
    with_env("read sdk level", |env, _activity| {
        java_static_field(env, "android/os/Build$VERSION", "SDK_INT", "I")?.i()
    })
}

#[async_trait::async_trait]
impl Platform for AndroidPlatform {
    fn read_secret(&self, name: &str) -> PlatformResult<Option<Vec<u8>>> {
        let path = secret_path(name)?;
        let sealed = match std::fs::read(&path) {
            Ok(sealed) => sealed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(PlatformError::Io {
                    path: Some(path),
                    source,
                });
            }
        };
        if sealed.len() < GCM_IV_LEN {
            return Err(PlatformError::CredentialStore(
                "a stored secret is truncated".into(),
            ));
        }
        let (iv, ciphertext) = sealed.split_at(GCM_IV_LEN);
        keystore_decrypt(iv, ciphertext).map(Some)
    }

    fn write_secret(&self, name: &str, secret: &[u8]) -> PlatformResult<()> {
        let path = secret_path(name)?;
        let (iv, ciphertext) = keystore_encrypt(secret)?;
        let mut sealed = iv;
        sealed.extend_from_slice(&ciphertext);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| PlatformError::Io {
                path: Some(dir.to_path_buf()),
                source,
            })?;
        }
        std::fs::write(&path, sealed).map_err(|source| PlatformError::Io {
            path: Some(path),
            source,
        })
    }

    fn delete_secret(&self, name: &str) -> PlatformResult<()> {
        let path = secret_path(name)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(PlatformError::Io {
                path: Some(path),
                source,
            }),
        }
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn form_factor(&self) -> FormFactor {
        self.form_factor
    }

    fn paths(&self) -> &AppPaths {
        &self.paths
    }

    fn subscribe_lifecycle(&self, observer: Arc<dyn LifecycleObserver>) -> PlatformResult<()> {
        lifecycle_hub().subscribe(&observer);
        Ok(())
    }

    async fn notification_permission(&self) -> PlatformResult<PermissionState> {
        // `areNotificationsEnabled` covers both the runtime permission and the
        // user switching notifications off in settings, which a permission check
        // alone would miss.
        let enabled = with_env("read notification permission", |env, activity| {
            let manager = notification_manager(env, activity)?;
            java_call(env, &manager, "areNotificationsEnabled", "()Z", &[])?.z()
        })?;
        if enabled {
            return Ok(PermissionState::Granted);
        }

        // Before API 33 there is nothing to grant, so "off" means the user
        // turned it off rather than never having been asked.
        if sdk_int().unwrap_or(0) < SDK_TIRAMISU {
            return Ok(PermissionState::Denied);
        }

        let permission = with_env("check notification permission", |env, activity| {
            let permission = java_string(env, "android.permission.POST_NOTIFICATIONS")?;
            java_call(
                env,
                activity,
                "checkSelfPermission",
                "(Ljava/lang/String;)I",
                &[JValue::Object(&permission)],
            )?
            .i()
        })?;

        // Granted-but-disabled means the user revoked it in settings; only a
        // permission that was never granted is still worth asking for.
        Ok(if permission == PERMISSION_GRANTED {
            PermissionState::Denied
        } else {
            PermissionState::NotDetermined
        })
    }

    async fn request_notification_permission(&self) -> PlatformResult<PermissionState> {
        if sdk_int()? < SDK_TIRAMISU {
            return self.notification_permission().await;
        }

        with_env("request notification permission", |env, activity| {
            let permission = java_string(env, "android.permission.POST_NOTIFICATIONS")?;
            let element_class = JNIString::new("java/lang/String");
            let permissions = env.new_object_array(1, &element_class, JObject::null())?;
            permissions.set_element(env, 0, &permission)?;
            java_call(
                env,
                activity,
                "requestPermissions",
                "([Ljava/lang/String;I)V",
                &[
                    JValue::Object(&permissions),
                    JValue::Int(next_request_code()),
                ],
            )?;
            Ok(())
        })?;

        // Android answers through `onRequestPermissionsResult` on the activity,
        // not to this call. Report the state as it stands and let the caller
        // re-query once the dialog is gone.
        self.notification_permission().await
    }

    async fn notify(&self, request: NotificationRequest) -> PlatformResult<NotificationId> {
        let id = NotificationId(request.payload.clone().unwrap_or_default());
        with_env("post notification", |env, activity| {
            let tag = java_string(env, &id.0)?;
            let title = java_string(env, &request.title)?;
            let body = java_string(env, &request.body)?;
            java_call(
                env,
                activity,
                "showReminder",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(&tag),
                    JValue::Object(&title),
                    JValue::Object(&body),
                ],
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    async fn schedule_notification(
        &self,
        request: NotificationRequest,
        scheduled_at: DateTime<Utc>,
    ) -> PlatformResult<NotificationId> {
        // `AlarmManager` owns the timer, so the reminder still fires after
        // Android has killed the process.
        let id = scheduled_id(&request, &scheduled_at);
        with_env("schedule notification", |env, activity| {
            let tag = java_string(env, &id.0)?;
            let title = java_string(env, &request.title)?;
            let body = java_string(env, &request.body)?;
            java_call(
                env,
                activity,
                "scheduleReminder",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)V",
                &[
                    JValue::Object(&tag),
                    JValue::Object(&title),
                    JValue::Object(&body),
                    JValue::Long(scheduled_at.timestamp_millis()),
                ],
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    async fn replace_scheduled_notifications(
        &self,
        notifications: Vec<ScheduledNotification>,
    ) -> PlatformResult<()> {
        let ids: Vec<NotificationId> = notifications
            .iter()
            .map(|notification| scheduled_id(&notification.request, &notification.scheduled_at))
            .collect();
        let times: Vec<i64> = notifications
            .iter()
            .map(|notification| notification.scheduled_at.timestamp_millis())
            .collect();
        with_env("replace scheduled notifications", |env, activity| {
            let ids = java_string_array(env, ids.iter().map(|id| id.0.as_str()))?;
            let titles = java_string_array(
                env,
                notifications.iter().map(|each| each.request.title.as_str()),
            )?;
            let bodies = java_string_array(
                env,
                notifications.iter().map(|each| each.request.body.as_str()),
            )?;
            let at_millis = env.new_long_array(times.len())?;
            at_millis.set_region(env, 0, &times)?;
            java_call(
                env,
                activity,
                "replaceReminders",
                "([Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[J)V",
                &[
                    JValue::Object(&ids),
                    JValue::Object(&titles),
                    JValue::Object(&bodies),
                    JValue::Object(&at_millis),
                ],
            )?;
            Ok(())
        })
    }

    async fn cancel_notification(&self, id: &NotificationId) -> PlatformResult<()> {
        with_env("cancel notification", |env, activity| {
            let tag = java_string(env, &id.0)?;
            java_call(
                env,
                activity,
                "cancelReminder",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&tag)],
            )?;
            Ok(())
        })
    }

    async fn pick_file(&self, filter: Option<FileFilter>) -> PlatformResult<Option<FileHandle>> {
        // SAF filters on MIME types, not extensions. Anything we cannot map is
        // widened to */* rather than silently hiding the user's file.
        let mime = filter
            .as_ref()
            .and_then(|f| f.extensions.first())
            .map(|extension| match extension.as_str() {
                "json" => "application/json",
                "txt" | "md" => "text/plain",
                _ => "*/*",
            })
            .unwrap_or("*/*");

        Self::request_document("pickDocument", Some(mime.to_string())).await
    }

    async fn save_file(&self, suggested_name: &str) -> PlatformResult<Option<FileHandle>> {
        Self::request_document("createDocument", Some(suggested_name.to_string())).await
    }

    async fn pick_folder(&self) -> PlatformResult<Option<PathBuf>> {
        let picked = Self::request_document("pickFolder", None).await?;
        Ok(picked.and_then(|handle| match handle {
            FileHandle::Opaque { reference, .. } => Some(PathBuf::from(reference)),
            FileHandle::Path(_) => None,
        }))
    }

    fn folder_store(&self) -> Option<Arc<dyn FolderStore>> {
        Some(Arc::new(DocumentTrees))
    }

    fn folder_name(&self, folder: &Path) -> String {
        let name = folder_call(folder, None, |env, activity, tree, _| {
            let name = java_call(
                env,
                activity,
                "folderName",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(tree)],
            )?
            .l()?;
            if name.is_null() {
                return Ok(None);
            }
            let name = env.cast_local::<JString>(name)?;
            Ok(Some(name.try_to_string(env)?))
        });
        match name {
            Ok(Some(name)) if !name.is_empty() => name,
            _ => folder.to_string_lossy().into_owned(),
        }
    }

    async fn read_file(&self, handle: &FileHandle) -> PlatformResult<Vec<u8>> {
        let FileHandle::Opaque { reference, .. } = handle else {
            let path = handle
                .as_path()
                .expect("a non-opaque handle carries a path");
            return std::fs::read(path).map_err(|source| PlatformError::Io {
                path: Some(path.to_path_buf()),
                source,
            });
        };

        with_env("read content uri", |env, activity| {
            let stream = content_resolver_stream(
                env,
                activity,
                reference,
                "openInputStream",
                "(Landroid/net/Uri;)Ljava/io/InputStream;",
                None,
            )?;

            let mut contents = Vec::new();
            let chunk = env.new_byte_array(READ_CHUNK as usize)?;
            loop {
                let read =
                    java_call(env, &stream, "read", "([B)I", &[JValue::Object(&chunk)])?.i()?;
                if read <= 0 {
                    break;
                }
                let mut buffer = vec![0i8; read as usize];
                chunk.get_region(env, 0, &mut buffer)?;
                contents.extend(buffer.into_iter().map(|byte| byte as u8));
            }
            java_call(env, &stream, "close", "()V", &[])?;
            Ok(contents)
        })
    }

    async fn write_file(&self, handle: &FileHandle, contents: &[u8]) -> PlatformResult<()> {
        let FileHandle::Opaque { reference, .. } = handle else {
            let path = handle
                .as_path()
                .expect("a non-opaque handle carries a path");
            return std::fs::write(path, contents).map_err(|source| PlatformError::Io {
                path: Some(path.to_path_buf()),
                source,
            });
        };

        with_env("write content uri", |env, activity| {
            // "wt" truncates; without it a shorter document would keep the tail
            // of whatever was there before.
            let stream = content_resolver_stream(
                env,
                activity,
                reference,
                "openOutputStream",
                "(Landroid/net/Uri;Ljava/lang/String;)Ljava/io/OutputStream;",
                Some("wt"),
            )?;
            let bytes: JByteArray<'_> = env.byte_array_from_slice(contents)?;
            java_call(env, &stream, "write", "([B)V", &[JValue::Object(&bytes)])?;
            java_call(env, &stream, "flush", "()V", &[])?;
            java_call(env, &stream, "close", "()V", &[])?;
            Ok(())
        })
    }

    fn login_redirect(&self) -> Option<&'static str> {
        Some(LOGIN_REDIRECT)
    }

    fn open_login(&self, page: &str) -> PlatformResult<LoginReturns> {
        let (sender, returns) = LoginReturns::channel();
        // The browser does not tell when the page is closed, so the sender stays
        // until the next login.
        *login_in_progress() = Some(sender);
        self.open_url(page)?;
        Ok(returns)
    }

    async fn verify_user(&self, reason: &str) -> PlatformResult<UserVerification> {
        let (sender, answer) = tokio::sync::oneshot::channel();
        *pending_verification() = Some(sender);
        with_env("verify the user", |env, activity| {
            let reason = java_string(env, reason_or_name(reason))?;
            java_call(
                env,
                activity,
                "verifyUser",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&reason)],
            )?;
            Ok(())
        })?;
        match answer.await {
            Ok(code) => from_bridge_code(code),
            // A later check took its place.
            Err(_) => Ok(UserVerification::Refused),
        }
    }

    fn device_name(&self) -> Option<String> {
        with_env("read the device model", |env, _activity| {
            let model =
                java_static_field(env, "android/os/Build", "MODEL", "Ljava/lang/String;")?.l()?;
            env.cast_local::<JString>(model)?.try_to_string(env)
        })
        .ok()
    }

    fn open_url(&self, url: &str) -> PlatformResult<()> {
        with_env("start view intent", |env, activity| {
            let target = java_string(env, url)?;
            let uri = java_call_static(
                env,
                "android/net/Uri",
                "parse",
                "(Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(&target)],
            )?
            .l()?;
            let action = java_string(env, "android.intent.action.VIEW")?;
            let intent = java_new(
                env,
                "android/content/Intent",
                "(Ljava/lang/String;Landroid/net/Uri;)V",
                &[JValue::Object(&action), JValue::Object(&uri)],
            )?;
            // FLAG_ACTIVITY_NEW_TASK: the browser must not join our task, or
            // backing out of it would land the user inside Flequit's history.
            let flag =
                java_static_field(env, "android/content/Intent", "FLAG_ACTIVITY_NEW_TASK", "I")?
                    .i()?;
            java_call(
                env,
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(flag)],
            )?;
            java_call(
                env,
                activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        })
    }

    fn open_path(&self, path: &Path) -> PlatformResult<()> {
        // Handing out a file:// URI for a sandboxed path throws
        // FileUriExposedException on API 24+; doing it properly needs a
        // FileProvider, which the app does not declare.
        let _ = path;
        Err(PlatformError::Unsupported(
            "opening sandboxed paths on android",
        ))
    }

    fn delete_permanently(&self, path: &Path) -> PlatformResult<()> {
        // No OS trash on Android; delete outright.
        std::fs::remove_file(path).map_err(|source| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    }
}

// --- picked folders --------------------------------------------------------

/// Folders picked with `ACTION_OPEN_DOCUMENT_TREE`. `SyncFolders.java` does the
/// work: finding one document takes several queries, too many to spell in JNI.
struct DocumentTrees;

/// Runs `body` with the folder and the path in it as Java strings.
fn folder_call<R>(
    folder: &Path,
    path: Option<&str>,
    body: impl FnOnce(
        &mut Env<'_>,
        &JObject<'static>,
        &JString<'_>,
        &JString<'_>,
    ) -> jni::errors::Result<R>,
) -> PlatformResult<R> {
    let tree = folder_reference(folder)?;
    with_env("use a picked folder", |env, activity| {
        let tree = java_string(env, tree)?;
        let path = java_string(env, path.unwrap_or_default())?;
        body(env, activity, &tree, &path)
    })
}

impl FolderStore for DocumentTrees {
    fn list(&self, folder: &Path, path: &str) -> PlatformResult<Vec<FolderEntry>> {
        folder_call(folder, Some(path), |env, activity, tree, path| {
            let listing = java_call(
                env,
                activity,
                "listFolder",
                "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(tree), JValue::Object(path)],
            )?
            .l()?;
            let listing = env.cast_local::<JString>(listing)?;
            Ok(parse_listing(&listing.try_to_string(env)?))
        })
    }

    fn read(&self, folder: &Path, path: &str) -> PlatformResult<Option<Vec<u8>>> {
        folder_call(folder, Some(path), |env, activity, tree, path| {
            let contents = java_call(
                env,
                activity,
                "readFolderFile",
                "(Ljava/lang/String;Ljava/lang/String;)[B",
                &[JValue::Object(tree), JValue::Object(path)],
            )?
            .l()?;
            if contents.is_null() {
                return Ok(None);
            }
            let contents = env.cast_local::<JByteArray>(contents)?;
            byte_array_to_vec(env, &contents).map(Some)
        })
    }

    fn write(&self, folder: &Path, path: &str, contents: &[u8]) -> PlatformResult<()> {
        folder_call(folder, Some(path), |env, activity, tree, path| {
            let contents = env.byte_array_from_slice(contents)?;
            java_call(
                env,
                activity,
                "writeFolderFile",
                "(Ljava/lang/String;Ljava/lang/String;[B)V",
                &[
                    JValue::Object(tree),
                    JValue::Object(path),
                    JValue::Object(&contents),
                ],
            )?;
            Ok(())
        })
    }

    fn remove(&self, folder: &Path, path: &str) -> PlatformResult<()> {
        folder_call(folder, Some(path), |env, activity, tree, path| {
            java_call(
                env,
                activity,
                "removeFolderFile",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(tree), JValue::Object(path)],
            )?;
            Ok(())
        })
    }
}

// --- JNI exports called by FlequitActivity --------------------------------

/// Delivers a document picker result.
///
/// `uri` is null when the user cancelled or the activity was recreated.
///
/// # Safety
///
/// Called by the JVM with a valid [`EnvUnowned`] for the calling thread and with
/// arguments matching `FlequitActivity`'s `native` declaration.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_varubogu_flequit_FlequitActivity_nativeOnActivityResult(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    request_code: i32,
    result_code: i32,
    uri: JString<'_>,
    display_name: JString<'_>,
) {
    let Some(sender) = pending_requests()
        .lock()
        .expect("pending requests poisoned")
        .remove(&request_code)
    else {
        tracing::debug!(request_code, "activity result for an unknown request");
        return;
    };

    let handle = if result_code == RESULT_OK && !uri.is_null() {
        // The name is cosmetic and the Java side may not have been able to
        // query it, so the URI stands in for it. A conversion failure is the
        // same as a cancel: the picker has no value to hand back.
        match env
            .with_env(|env| -> jni::errors::Result<Option<FileHandle>> {
                let name = if display_name.is_null() {
                    None
                } else {
                    display_name.try_to_string(env).ok()
                };
                let Ok(reference) = uri.try_to_string(env) else {
                    return Ok(None);
                };
                Ok(Some(FileHandle::Opaque {
                    display_name: name.unwrap_or_else(|| reference.clone()),
                    reference,
                }))
            })
            .into_outcome()
        {
            Outcome::Ok(handle) => handle,
            Outcome::Err(_) => None,
            Outcome::Panic(payload) => std::panic::resume_unwind(payload),
        }
    } else {
        None
    };

    // The receiver is gone when the awaiting task was cancelled; nothing to do.
    let _ = sender.send(handle);
}

/// Delivers the address a login page led to.
///
/// Any app can send one, so the address is neither trusted nor logged here.
///
/// # Safety
///
/// Called by the JVM with a valid [`EnvUnowned`] for the calling thread and with
/// arguments matching `FlequitActivity`'s `native` declaration.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_varubogu_flequit_FlequitActivity_nativeOnLoginReturn(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    address: JString<'_>,
) {
    let address = env
        .with_env(|env| -> jni::errors::Result<String> { address.try_to_string(env) })
        .into_outcome();
    let Outcome::Ok(address) = address else {
        tracing::warn!("could not read the address a login page led to");
        return;
    };
    match login_in_progress().as_ref() {
        Some(sender) => sender.send(address),
        None => tracing::info!("nobody waits for a login"),
    }
}

/// Delivers the answer of the owner check, a code [`from_bridge_code`] knows.
///
/// # Safety
///
/// Called by the JVM with arguments matching `FlequitActivity`'s `native`
/// declaration.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_varubogu_flequit_FlequitActivity_nativeOnUserVerified(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    result: i32,
) {
    match pending_verification().take() {
        // The receiver is gone when the awaiting task was cancelled; nothing to do.
        Some(sender) => drop(sender.send(result)),
        None => tracing::debug!("nobody waits for the owner check"),
    }
}

/// Delivers a lifecycle transition observed by the activity.
///
/// # Safety
///
/// Called by the JVM with arguments matching `FlequitActivity`'s `native`
/// declaration; `event` is one of the codes [`LifecycleEvent::from_code`] knows.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_varubogu_flequit_FlequitActivity_nativeOnLifecycleEvent(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    event: i32,
) {
    match LifecycleEvent::from_code(event) {
        Some(event) => lifecycle_hub().dispatch(event),
        None => tracing::warn!(event, "unknown lifecycle code from the android bridge"),
    }
}

// --- Credential store -------------------------------------------------------
//
// Each secret is sealed with AES-GCM under one key that lives in the Android
// Keystore (it never leaves the secure hardware or the keystore daemon), and the
// IV plus ciphertext is kept in the app's private files directory. A copied
// file is useless without this device's keystore key.

/// Alias of the Keystore key that seals every Flequit secret.
const KEYSTORE_ALIAS: &str = "com.varubogu.flequit.secrets";
/// Length of the GCM IV the Keystore generates.
const GCM_IV_LEN: usize = 12;
const CIPHER_ENCRYPT_MODE: i32 = 1;
const CIPHER_DECRYPT_MODE: i32 = 2;
/// `KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT`.
const KEY_PURPOSES: i32 = 3;

/// Where the sealed secret `name` is kept. Names are restricted so they cannot
/// escape the directory.
fn secret_path(name: &str) -> PlatformResult<PathBuf> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(PlatformError::CredentialStore(format!(
            "unsupported secret name {name:?}"
        )));
    }
    Ok(files_dir()?.join("secrets").join(format!("{name}.sealed")))
}

fn keystore_error(error: PlatformError) -> PlatformError {
    PlatformError::CredentialStore(error.to_string())
}

fn byte_array_to_vec(env: &mut Env<'_>, array: &JByteArray<'_>) -> jni::errors::Result<Vec<u8>> {
    let len = array.len(env)?;
    let mut buffer = vec![0i8; len];
    array.get_region(env, 0, &mut buffer)?;
    Ok(buffer.into_iter().map(|byte| byte as u8).collect())
}

/// The Keystore key, created on first use.
fn keystore_key<'local>(env: &mut Env<'local>) -> jni::errors::Result<JObject<'local>> {
    let provider = java_string(env, "AndroidKeyStore")?;
    let keystore = java_call_static(
        env,
        "java/security/KeyStore",
        "getInstance",
        "(Ljava/lang/String;)Ljava/security/KeyStore;",
        &[JValue::Object(&provider)],
    )?
    .l()?;
    java_call(
        env,
        &keystore,
        "load",
        "(Ljava/security/KeyStore$LoadStoreParameter;)V",
        &[JValue::Object(&JObject::null())],
    )?;
    let alias = java_string(env, KEYSTORE_ALIAS)?;
    let exists = java_call(
        env,
        &keystore,
        "containsAlias",
        "(Ljava/lang/String;)Z",
        &[JValue::Object(&alias)],
    )?
    .z()?;
    if !exists {
        let algorithm = java_string(env, "AES")?;
        let generator = java_call_static(
            env,
            "javax/crypto/KeyGenerator",
            "getInstance",
            "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
            &[JValue::Object(&algorithm), JValue::Object(&provider)],
        )?
        .l()?;
        let builder = java_new(
            env,
            "android/security/keystore/KeyGenParameterSpec$Builder",
            "(Ljava/lang/String;I)V",
            &[JValue::Object(&alias), JValue::Int(KEY_PURPOSES)],
        )?;
        let gcm = java_string(env, "GCM")?;
        let modes = env.new_object_array(1, JNIString::new("java/lang/String"), &gcm)?;
        java_call(
            env,
            &builder,
            "setBlockModes",
            "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
            &[JValue::Object(&modes)],
        )?;
        let no_padding = java_string(env, "NoPadding")?;
        let paddings = env.new_object_array(1, JNIString::new("java/lang/String"), &no_padding)?;
        java_call(
            env,
            &builder,
            "setEncryptionPaddings",
            "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
            &[JValue::Object(&paddings)],
        )?;
        let spec = java_call(
            env,
            &builder,
            "build",
            "()Landroid/security/keystore/KeyGenParameterSpec;",
            &[],
        )?
        .l()?;
        java_call(
            env,
            &generator,
            "init",
            "(Ljava/security/spec/AlgorithmParameterSpec;)V",
            &[JValue::Object(&spec)],
        )?;
        java_call(
            env,
            &generator,
            "generateKey",
            "()Ljavax/crypto/SecretKey;",
            &[],
        )?;
    }
    java_call(
        env,
        &keystore,
        "getKey",
        "(Ljava/lang/String;[C)Ljava/security/Key;",
        &[JValue::Object(&alias), JValue::Object(&JObject::null())],
    )?
    .l()
}

fn keystore_encrypt(plaintext: &[u8]) -> PlatformResult<(Vec<u8>, Vec<u8>)> {
    with_env(
        "seal a secret with the android keystore",
        |env, _activity| {
            let key = keystore_key(env)?;
            let cipher = new_cipher(env)?;
            java_call(
                env,
                &cipher,
                "init",
                "(ILjava/security/Key;)V",
                &[JValue::Int(CIPHER_ENCRYPT_MODE), JValue::Object(&key)],
            )?;
            let input = env.byte_array_from_slice(plaintext)?;
            let sealed =
                java_call(env, &cipher, "doFinal", "([B)[B", &[JValue::Object(&input)])?.l()?;
            let sealed = env.cast_local::<JByteArray>(sealed)?;
            let iv = java_call(env, &cipher, "getIV", "()[B", &[])?.l()?;
            let iv = env.cast_local::<JByteArray>(iv)?;
            Ok((
                byte_array_to_vec(env, &iv)?,
                byte_array_to_vec(env, &sealed)?,
            ))
        },
    )
    .map_err(keystore_error)
}

fn keystore_decrypt(iv: &[u8], input: &[u8]) -> PlatformResult<Vec<u8>> {
    with_env(
        "open a secret with the android keystore",
        |env, _activity| {
            let key = keystore_key(env)?;
            let cipher = new_cipher(env)?;
            let iv = env.byte_array_from_slice(iv)?;
            let spec = java_new(
                env,
                "javax/crypto/spec/GCMParameterSpec",
                "(I[B)V",
                &[JValue::Int(128), JValue::Object(&iv)],
            )?;
            java_call(
                env,
                &cipher,
                "init",
                "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
                &[
                    JValue::Int(CIPHER_DECRYPT_MODE),
                    JValue::Object(&key),
                    JValue::Object(&spec),
                ],
            )?;
            let data = env.byte_array_from_slice(input)?;
            let plain =
                java_call(env, &cipher, "doFinal", "([B)[B", &[JValue::Object(&data)])?.l()?;
            let plain = env.cast_local::<JByteArray>(plain)?;
            byte_array_to_vec(env, &plain)
        },
    )
    .map_err(keystore_error)
}

fn new_cipher<'local>(env: &mut Env<'local>) -> jni::errors::Result<JObject<'local>> {
    let transformation = java_string(env, "AES/GCM/NoPadding")?;
    java_call_static(
        env,
        "javax/crypto/Cipher",
        "getInstance",
        "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
        &[JValue::Object(&transformation)],
    )?
    .l()
}
