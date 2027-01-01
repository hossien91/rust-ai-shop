//! # host-android
//!
//! JNI bridge for the Android shell. The Kotlin side owns the Android
//! Keystore and a thin WebView shell; this crate exports the narrow entry
//! points the JVM calls: start the in-process HTTP bridge, hand the minted
//! bearer token to Kotlin, run the UI bootstrap, record `uiReady`, roll back
//! a UI that never reports ready, and hand workspace files to Kotlin's
//! Downloads exporter.
//! [`KeystoreSecrets`] is a [`Secrets`] source backed by the Kotlin
//! `KeystoreBridge` object; [`AndroidExportSink`] is the
//! `host::workspace::ExportSink` backed by the Kotlin `AndroidBridge` object.
//! No domain API crosses this boundary: the UI talks HTTP to `127.0.0.1:8080`
//! like any other client.
//!
//! ## Kotlin contract
//!
//! The Kotlin shell registers a class `ai.rustaishop.core.KeystoreBridge`
//! with a static method:
//!
//! ```kotlin
//! object KeystoreBridge {
//!     @JvmStatic fun readSecret(name: String): String? = ...
//! }
//! ```
//!
//! `null` means "no such secret" (`Ok(None)`); a non-null string is the
//! secret value. A Java exception surfaces as `Err(SecretError)` with a
//! value-free message — the exception text is never copied into the error,
//! following the same rule as every other secret source in this workspace.
//!
//! The Kotlin shell also registers `ai.rustaishop.core.AndroidBridge` with a
//! static export method:
//!
//! ```kotlin
//! class AndroidBridge(...) {
//!     companion object {
//!         @JvmStatic
//!         fun exportToDownloads(name: String, mime: String, bytes: ByteArray): String?
//!     }
//! }
//! ```
//!
//! `null` means the bytes were written under `Downloads/rustaishop`; a
//! non-null string is a diagnostic to return to the caller. The method is
//! total (it catches `Throwable` and never throws across JNI) and logs only
//! the sanitized file name, never file bytes or secrets.
//!
//! ## Lifecycle
//!
//! - `JNI_OnLoad` stores a cloneable handle to the `JavaVM` and caches global
//!   class references for `KeystoreBridge` and `AndroidBridge`.
//! - [`KeystoreSecrets::get`] attaches the current thread through
//!   `attach_current_thread`, calls `readSecret`, and converts the result.
//! - [`AndroidExportSink::export`] attaches the current thread, calls
//!   `exportToDownloads`, and maps `null` to the location string.
//! - Before `JNI_OnLoad` (e.g. in desktop tests) `get` fails closed with
//!   the same message shape as [`UnavailableSecrets`], never returning an
//!   empty secret by mistake; `export` likewise fails closed.

#![doc = include_str!("../README.md")]

#[cfg(target_os = "android")]
use std::sync::OnceLock;

use plugin_sdk::Secret;
use plugin_sdk::secrets::{SecretError, Secrets};

/// FQCN of the Kotlin bridge class (JNI internal name: slashes, not dots).
///
/// The Kotlin object lives in `ai.rustaishop.core` (the same package as
/// `NativeBackend`); the JNI name must match it exactly or
/// `find_class` fails on every secret lookup.
pub const KEYSTORE_BRIDGE_CLASS: &str = "ai/rustaishop/core/KeystoreBridge";
/// Method name and signature of the Kotlin read entry point.
pub const READ_SECRET_METHOD: &str = "readSecret";
pub const READ_SECRET_SIG: &str = "(Ljava/lang/String;)Ljava/lang/String;";
/// FQCN of the Kotlin class holding the static Downloads export entry point.
pub const ANDROID_BRIDGE_CLASS: &str = "ai/rustaishop/core/AndroidBridge";
/// Method name of the Kotlin export entry point.
pub const EXPORT_TO_DOWNLOADS_METHOD: &str = "exportToDownloads";
/// JNI signature of `AndroidBridge.exportToDownloads`.
pub const EXPORT_TO_DOWNLOADS_SIG: &str =
    "(Ljava/lang/String;Ljava/lang/String;[B)Ljava/lang/String;";

#[cfg(target_os = "android")]
static JAVA_VM: OnceLock<jni::JavaVM> = OnceLock::new();

/// Cached JNI global reference to `KeystoreBridge`, resolved once in
/// [`JNI_OnLoad`] while the class loader is correct.
///
/// `find_class()` from a background thread (the server's accept loop) uses
/// the *system* class loader, which on Android does **not** know about app
/// classes — so every `KeystoreSecrets::get()` call failed with
/// `NoClassDefFoundError` and surfaced as "jni error while reading secret".
/// Resolving the class in `JNI_OnLoad` (where the loader is the app's) and
/// keeping a `Global` reference makes every later call independent of the
/// thread's class loader.
#[cfg(target_os = "android")]
static BRIDGE_CLASS_REF: OnceLock<jni::objects::Global<jni::objects::JClass<'static>>> =
    OnceLock::new();

/// Cached JNI global reference to `AndroidBridge`, resolved once in
/// [`JNI_OnLoad`] for the same class-loader reason as [`BRIDGE_CLASS_REF`].
///
/// The workspace export sink is reached from the server's accept loop and
/// plugin runtime threads, where `find_class()` would otherwise search the
/// system class loader and fail to see the app's Kotlin class.
#[cfg(target_os = "android")]
static EXPORT_CLASS_REF: OnceLock<jni::objects::Global<jni::objects::JClass<'static>>> =
    OnceLock::new();

/// Bearer token minted once by `startServer` and handed to Kotlin through
/// `nativeToken()`. It never leaves the process over JNI except this exact
/// string; secrets still go only through Keystore.
#[cfg(target_os = "android")]
static BRIDGE_TOKEN: OnceLock<String> = OnceLock::new();

/// Last version reported by the WebView (`android.uiReady(version)`), kept
/// for diagnostics only.
#[cfg(target_os = "android")]
static UI_READY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// A [`Secrets`] source that asks the Kotlin `KeystoreBridge` for values.
///
/// Construct it with [`KeystoreSecrets::new`] after the JVM has loaded this
/// library (`JNI_OnLoad` stores the VM). On non-Android targets, or before
/// `JNI_OnLoad`, every lookup fails closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeystoreSecrets;

impl KeystoreSecrets {
    /// A Keystore source. The JVM handle is taken from the singleton that
    /// `JNI_OnLoad` installs; nothing needs to be passed in.
    pub fn new() -> Self {
        Self
    }

    fn backend_err(message: impl Into<String>) -> SecretError {
        SecretError::Backend {
            label: "keystore",
            message: message.into(),
        }
    }
}

impl Secrets for KeystoreSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        #[cfg(not(target_os = "android"))]
        {
            let _ = name;
            Err(Self::backend_err(
                "android keystore is only available on android",
            ))
        }
        #[cfg(target_os = "android")]
        {
            let Some(vm) = JAVA_VM.get() else {
                return Err(Self::backend_err(
                    "android keystore bridge is not initialized (JNI_OnLoad has not run)",
                ));
            };
            // `attach_current_thread` runs the callback with a scoped Env and
            // restores any pending exception afterwards; the closure returns
            // the already-classified result so no JNI error type leaks out.
            match vm.attach_current_thread(|env| read_secret_via_jni(env, name)) {
                Ok(found) => Ok(found),
                Err(_) => Err(Self::backend_err("jni error while reading secret")),
            }
        }
    }

    fn source(&self) -> &'static str {
        "keystore"
    }
}

/// An export sink that hands workspace files to the Kotlin
/// `AndroidBridge.exportToDownloads` method.
///
/// On success the destination is `Downloads/rustaishop/<name>` (Kotlin may
/// sanitize the display name), and the returned location is
/// `Download/rustaishop/<name>` for the requested name. On failure the
/// diagnostic from Kotlin is returned unchanged (apart from a JNI-level
/// error, which becomes a value-free message here). On non-Android targets the
/// inherent [`AndroidExportSink::export`] method fails closed; the
/// `host::workspace::ExportSink` trait is only implemented where the `host`
/// dependency exists (Android).
#[derive(Debug, Clone, Copy, Default)]
pub struct AndroidExportSink;

impl AndroidExportSink {
    /// An export sink that routes through `JNI_OnLoad`'s cached class ref.
    pub fn new() -> Self {
        Self
    }

    /// Export `bytes` as `name` with `mime`.
    ///
    /// Returns the Downloads location on success or a human-readable error.
    /// This method never panics, including when the JVM or class reference is
    /// not initialized.
    pub fn export(&self, name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
        #[cfg(not(target_os = "android"))]
        {
            let _ = (name, mime, bytes);
            Err("android export bridge is only available on android".to_string())
        }
        #[cfg(target_os = "android")]
        {
            let Some(vm) = JAVA_VM.get() else {
                return Err(
                    "android export bridge is not initialized (JNI_OnLoad has not run)".to_string(),
                );
            };
            // `attach_current_thread` runs the callback with a scoped Env and
            // restores any pending exception afterwards. The callback returns
            // `Result<(), String>` so a Kotlin diagnostic is not confused with
            // a JNI failure.
            match vm.attach_current_thread(|env| export_via_jni(env, name, mime, bytes)) {
                Ok(Ok(())) => Ok(format!("Download/rustaishop/{name}")),
                Ok(Err(message)) => Err(message),
                Err(_) => Err("jni error while exporting file".to_string()),
            }
        }
    }
}

#[cfg(target_os = "android")]
impl host::workspace::ExportSink for AndroidExportSink {
    fn export(&self, name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
        AndroidExportSink::export(self, name, mime, bytes)
    }
}

/// The actual JNI export call, executed inside an attached thread scope.
///
/// Kotlin returns `null` on success (mapped to `Ok(Ok(()))`) or a non-null
/// diagnostic string (mapped to `Ok(Err(message))`). JNI failures stay in the
/// outer `Err` so the caller can keep the two cases distinct.
#[cfg(target_os = "android")]
fn export_via_jni(
    env: &mut jni::Env,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<Result<(), String>, jni::errors::Error> {
    use jni::objects::{JObject, JString};
    use jni::{JValue, jni_sig, jni_str};

    let java_name: JString = env.new_string(name)?;
    let java_mime: JString = env.new_string(mime)?;
    let java_bytes = env.byte_array_from_slice(bytes)?;
    let class = EXPORT_CLASS_REF.get().ok_or_else(|| {
        jni::errors::Error::NoSuchMethod(
            "AndroidBridge class not cached (JNI_OnLoad not run?)".into(),
        )
    })?;
    let result = env.call_static_method(
        class,
        jni_str!("exportToDownloads"),
        jni_sig!("(Ljava/lang/String;Ljava/lang/String;[B)Ljava/lang/String;"),
        &[
            JValue::Object(&java_name),
            JValue::Object(&java_mime),
            JValue::Object(&java_bytes),
        ],
    )?;
    let object: JObject = result.l()?;
    if object.is_null() {
        return Ok(Ok(()));
    }
    let java_string: JString = env.cast_local::<JString>(object)?;
    if java_string.is_null() {
        return Ok(Ok(()));
    }
    let chars = java_string.mutf8_chars(env)?;
    let message = String::from_utf8_lossy(chars.to_bytes()).into_owned();
    Ok(Err(message))
}

/// The actual JNI call, executed inside an attached thread scope.
///
/// Uses the class reference cached by [`JNI_OnLoad`] so `find_class()` is
/// never called from the server's background thread (which would use the
/// wrong class loader and fail with NoClassDefFoundError).
#[cfg(target_os = "android")]
fn read_secret_via_jni(
    env: &mut jni::Env,
    name: &str,
) -> Result<Option<Secret>, jni::errors::Error> {
    use jni::objects::{JObject, JString};
    use jni::{JValue, jni_sig, jni_str};

    // Build the name argument.
    let java_name: JString = env.new_string(name)?;
    // Use the class reference cached in JNI_OnLoad.
    let class = BRIDGE_CLASS_REF.get().ok_or_else(|| {
        jni::errors::Error::NoSuchMethod(
            "KeystoreBridge class not cached (JNI_OnLoad not run?)".into(),
        )
    })?;
    // Call readSecret(name) -> String?
    let result = env.call_static_method(
        class,
        jni_str!("readSecret"),
        jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
        &[JValue::Object(&java_name)],
    )?;
    // Kotlin null -> no such secret.
    let object: JObject = result.l()?;
    if object.is_null() {
        return Ok(None);
    }
    // Cast to JString and read it as modified UTF-8.
    let java_string: JString = env.cast_local::<JString>(object)?;
    if java_string.is_null() {
        return Ok(None);
    }
    let chars = java_string.mutf8_chars(env)?;
    // MUTF8Chars borrows the env; copy to owned bytes before returning.
    Ok(Some(Secret::new(chars.to_bytes().to_vec())))
}

/// Entry point the JVM calls when this library is loaded
/// (`System.loadLibrary`). Stores the VM singleton and caches the Kotlin
/// classes the server's background threads call, so later
/// [`KeystoreSecrets::get`] and [`AndroidExportSink::export`] calls can attach
/// threads without resolving app classes through the system class loader.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn JNI_OnLoad(
    vm: *mut jni::sys::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jni::sys::jint {
    use jni::sys::JNI_VERSION_1_6;
    // SAFETY: the JVM passes a valid JavaVM pointer here by contract.
    let vm = unsafe { jni::JavaVM::from_raw(vm) };

    // Resolve the KeystoreBridge class while the class loader is correct
    // (JNI_OnLoad runs on the thread that called System.loadLibrary, which
    // has the app's class loader).  `find_class()` from the server's own
    // background thread would use the *system* class loader and fail with
    // NoClassDefFoundError on every secret lookup.
    let class_result = vm.attach_current_thread(|env| {
        use jni::objects::JClass;
        let local_class: JClass =
            env.find_class(jni::jni_str!("ai/rustaishop/core/KeystoreBridge"))?;
        env.new_global_ref(local_class)
    });
    if let Ok(global_class) = class_result {
        let _ = BRIDGE_CLASS_REF.set(global_class);
    }

    // Cache AndroidBridge for the same reason: the workspace export sink is
    // called from the server's background threads, not from JNI_OnLoad's.
    let export_class_result = vm.attach_current_thread(|env| {
        use jni::objects::JClass;
        let local_class: JClass =
            env.find_class(jni::jni_str!("ai/rustaishop/core/AndroidBridge"))?;
        env.new_global_ref(local_class)
    });
    if let Ok(global_class) = export_class_result {
        let _ = EXPORT_CLASS_REF.set(global_class);
    }

    let _ = JAVA_VM.set(vm);
    JNI_VERSION_1_6
}

/// Entry point the Kotlin shell calls (`NativeBackend.startServer`): mint a
/// bearer token, load **every** plugin bundle under `plugins_dir`, boot the
/// updatable core from `core_dir` and run [`host::serve::Server`] on
/// `127.0.0.1:port` in a background thread, so the WebView reaches `/ui/*`,
/// `/health`, `/tools`, `/call`, `/v1/chat/completions` and the plugins' own
/// routes with no external backend binary on the device.
///
/// Loading all bundles (rather than one named plugin) is what makes chat work
/// on the device: the store plugin provides `store.*` while the model provider
/// provides `model.chat` / `proxy.models`, and [`host::serve::PluginRouter`]
/// sends each tool to the plugin that lists it. Shipping only one of them
/// leaves `/v1/chat/completions` answering `502` for a tool nobody implements.
///
/// Returns `null` once the accept loop is spawned. On failure it returns a
/// diagnostic string instead of staying silent — which step failed, with the
/// underlying error — so the shell can show it rather than the client timing
/// out later with a bare `ConnectException`.
///
/// The plugins are loaded on the calling thread, but a broken bundle only
/// costs the app that plugin: [`host::serve::PluginRouter::load_all`] records
/// it as failed (visible on `GET /plugins` and in `host.log.jsonl`) and keeps
/// every healthy bundle. The server also comes up with zero bridges, so the
/// shell can install or repair plugins through the bridge's `/plugins/...`
/// routes without a restart. Only a data directory or builtins failure — where
/// no plugin could ever run — is an error from this call.
///
/// The token is generated here with the OS CSPRNG and exposed to Kotlin via
/// `nativeToken()`; the static UI under `ui_dir` is served on `/ui/*` with a
/// strict CSP, while API routes stay bearer-protected. A missing or broken
/// core is reported as an error string naming the core, never as an empty
/// server. The device workspace lives next to the data directory
/// (`<files_dir>/workspace`, since `data_dir` is `<files_dir>/data`); plugins
/// attach to it with the [`AndroidExportSink`], so files they export land in
/// the shared Downloads collection under `rustaishop/`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_startServer(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
    j_plugins_dir: jni::sys::jstring,
    j_data_dir: jni::sys::jstring,
    j_ui_dir: jni::sys::jstring,
    j_core_dir: jni::sys::jstring,
    port: jni::sys::jint,
) -> jni::sys::jstring {
    // The JVM hands a native method its own JNIEnv: `EnvUnowned::with_env` is
    // the jni crate's sanctioned way to borrow it for this call (the main
    // thread is already attached; re-attaching would also work but needlessly
    // hides which call actually failed).
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let outcome = unowned.with_env(
        |env| -> jni::errors::Result<(String, String, String, String)> {
            Ok((
                jstring_to_owned(env, j_plugins_dir)?,
                jstring_to_owned(env, j_data_dir)?,
                jstring_to_owned(env, j_ui_dir)?,
                jstring_to_owned(env, j_core_dir)?,
            ))
        },
    );

    let (plugins_dir, data_dir, ui_dir, core_dir) = match outcome.into_outcome() {
        jni::Outcome::Ok(tuple) => tuple,
        jni::Outcome::Err(err) => {
            return error_to_jstring(
                raw_env,
                &format!("failed to read startServer arguments: {err:?}"),
            );
        }
        jni::Outcome::Panic(_) => {
            return error_to_jstring(raw_env, "panicked reading startServer arguments");
        }
    };

    let plugins_path = std::path::Path::new(&plugins_dir);
    let data_path = std::path::Path::new(&data_dir);
    let ui_path = std::path::Path::new(&ui_dir);
    let core_path = std::path::Path::new(&core_dir);
    let token = match BRIDGE_TOKEN.get() {
        Some(existing) => existing.clone(),
        None => match host::serve::generate_token() {
            Ok(token) => {
                let _ = BRIDGE_TOKEN.set(token.clone());
                BRIDGE_TOKEN.get().cloned().unwrap_or(token)
            }
            Err(error) => return error_to_jstring(raw_env, &error),
        },
    };
    // Secrets come from the Kotlin Keystore, not the environment: a phone has
    // no `AISHOP_SECRET_*` variables, so the default source would fail every
    // lookup closed and plugins such as model-openai could never read a key.
    // The workspace sits beside the data directory (`<filesDir>/workspace`
    // because Kotlin passes `<filesDir>/data`); create it before loading so
    // plugins can open it even on a fresh install.
    let workspace_path = data_path.parent().unwrap_or(data_path).join("workspace");
    if let Err(error) = std::fs::create_dir_all(&workspace_path) {
        return error_to_jstring(
            raw_env,
            &format!(
                "creating workspace at {}: {error}",
                workspace_path.display()
            ),
        );
    }
    // Files produced in the workspace are exported through Kotlin: its
    // MediaStore/legacy-Downloads writer is the only code that can reach the
    // user's shared Downloads folder from this process.
    let export_sink: std::sync::Arc<dyn host::workspace::ExportSink> =
        std::sync::Arc::new(AndroidExportSink::new());
    // Process execution on Android uses the native backend: commands run in
    // the app's UID/SELinux domain (the platform's toybox applets) while
    // exec-mgr still enforces timeouts, output caps, process groups, policy
    // and the audit log.
    let executor = match exec_mgr::ExecConfig::native_only(Some(workspace_path.clone())).build() {
        Ok(manager) => Some(std::sync::Arc::new(manager)),
        Err(error) => {
            eprintln!("rust-ai-shop: native execution unavailable: {error}");
            None
        }
    };
    let (router, skipped) = match host::serve::PluginRouter::load_all_with_ui_and_executor(
        plugins_path,
        data_path,
        ui_path,
        &workspace_path,
        std::sync::Arc::new(KeystoreSecrets::new()),
        Some(export_sink),
        executor,
    ) {
        Ok(loaded) => loaded,
        Err(err) => {
            return error_to_jstring(
                raw_env,
                &format!("loading plugins from {}: {err}", plugins_path.display()),
            );
        }
    };
    // A skipped bundle costs the app that plugin, not the app. The router
    // already recorded each one in host.log.jsonl (the لاگ‌ها row reads it);
    // mirror it to stderr so logcat shows the same reason.
    for note in &skipped {
        eprintln!("rust-ai-shop: plugin not loaded: {note}");
    }
    let backend: std::sync::Arc<dyn host::serve::ToolBackend> = std::sync::Arc::new(router);
    let roots = host::core_host::CoreRoots::new(core_path, data_path, plugins_path, ui_path);
    let core = match host::serve::boot_core(
        backend,
        roots,
        &token,
        "android",
        host::bootstrap::DEFAULT_CATALOG_URL,
    ) {
        Ok(core) => core,
        Err(error) => {
            eprintln!("rust-ai-shop: {error}");
            return error_to_jstring(raw_env, &error);
        }
    };
    let server = host::serve::Server::new(core);
    let addr = format!("127.0.0.1:{}", port.clamp(1, 65_535));
    std::thread::spawn(move || {
        let _ = server.run(&addr);
    });
    // Success: a null jstring.
    std::ptr::null_mut()
}

/// Return the bearer token minted by `startServer`, or `null` before it ran.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_nativeToken(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
) -> jni::sys::jstring {
    let Some(token) = BRIDGE_TOKEN.get() else {
        return std::ptr::null_mut();
    };
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    match unowned.with_env(|env| env.new_string(token)).into_outcome() {
        jni::Outcome::Ok(s) => s.into_raw(),
        _ => std::ptr::null_mut(),
    }
}

/// Record the UI version reported by the WebView (`android.uiReady`).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_nativeUiReady(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
    j_version: jni::sys::jstring,
) {
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let version = unowned.with_env(|env| jstring_to_owned(env, j_version));
    if let jni::Outcome::Ok(version) = version.into_outcome() {
        if let Ok(mut slot) = UI_READY.lock() {
            *slot = Some(version.clone());
        }
        eprintln!("rust-ai-shop: uiReady version={version}");
    }
}

/// Fetch catalog v2, verify and install `ui.zip` into `ui_dir`.
///
/// Returns `null` on success (including when `current/index.html` already exists)
/// and a diagnostic string on any failure. An empty `catalog_url` selects
/// [`host::bootstrap::DEFAULT_CATALOG_URL`].
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_nativeBootEnsureUi(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
    j_ui_dir: jni::sys::jstring,
    j_catalog_url: jni::sys::jstring,
) -> jni::sys::jstring {
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let outcome = unowned.with_env(|env| -> jni::errors::Result<(String, String)> {
        Ok((
            jstring_to_owned(env, j_ui_dir)?,
            jstring_to_owned(env, j_catalog_url)?,
        ))
    });
    let (ui_dir, catalog_url) = match outcome.into_outcome() {
        jni::Outcome::Ok(tuple) => tuple,
        jni::Outcome::Err(err) => {
            return error_to_jstring(
                raw_env,
                &format!("failed to read bootEnsureUi arguments: {err:?}"),
            );
        }
        jni::Outcome::Panic(_) => {
            return error_to_jstring(raw_env, "panicked reading bootEnsureUi arguments");
        }
    };
    match host::bootstrap::ensure_ui(std::path::Path::new(&ui_dir), &catalog_url) {
        Ok(installed) => {
            eprintln!(
                "rust-ai-shop: ui {} (version {})",
                if installed.already_installed {
                    "already installed"
                } else {
                    "installed"
                },
                installed.version
            );
            std::ptr::null_mut()
        }
        Err(error) => {
            let message = format!("installing ui: {error}");
            eprintln!("rust-ai-shop: {message}");
            error_to_jstring(raw_env, &message)
        }
    }
}

/// Fetch catalog v2, verify and install `core.zip` into `core_dir`.
///
/// Returns `null` on success (including when a live core is already
/// installed) and a diagnostic string on any failure. An empty `catalog_url`
/// selects [`host::bootstrap::DEFAULT_CATALOG_URL`].
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_nativeBootEnsureCore(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
    j_core_dir: jni::sys::jstring,
    j_catalog_url: jni::sys::jstring,
) -> jni::sys::jstring {
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let outcome = unowned.with_env(|env| -> jni::errors::Result<(String, String)> {
        Ok((
            jstring_to_owned(env, j_core_dir)?,
            jstring_to_owned(env, j_catalog_url)?,
        ))
    });
    let (core_dir, catalog_url) = match outcome.into_outcome() {
        jni::Outcome::Ok(tuple) => tuple,
        jni::Outcome::Err(err) => {
            return error_to_jstring(
                raw_env,
                &format!("failed to read bootEnsureCore arguments: {err:?}"),
            );
        }
        jni::Outcome::Panic(_) => {
            return error_to_jstring(raw_env, "panicked reading bootEnsureCore arguments");
        }
    };
    match host::bootstrap::ensure_core(std::path::Path::new(&core_dir), &catalog_url) {
        Ok(installed) => {
            eprintln!(
                "rust-ai-shop: core {} (version {})",
                if installed.already_installed {
                    "already installed"
                } else {
                    "installed"
                },
                installed.version
            );
            std::ptr::null_mut()
        }
        Err(error) => {
            let message = format!("installing core: {error}");
            eprintln!("rust-ai-shop: {message}");
            error_to_jstring(raw_env, &message)
        }
    }
}

/// Restore the previous UI into `current` after the WebView's `uiReady`
/// watchdog fires.
///
/// Returns `null` on success and a diagnostic string on failure. The native
/// store keeps the broken `current` as `candidate` and bumps the reload
/// counter, so the shell can reload the WebView onto the restored UI.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_ai_rustaishop_core_NativeBackend_nativeRollbackUi(
    raw_env: *mut jni::sys::JNIEnv,
    _instance: jni::sys::jobject,
    j_ui_dir: jni::sys::jstring,
) -> jni::sys::jstring {
    // SAFETY: `raw_env` is the live JNIEnv of this native call.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let outcome = unowned.with_env(|env| jstring_to_owned(env, j_ui_dir));
    let ui_dir = match outcome.into_outcome() {
        jni::Outcome::Ok(dir) => dir,
        jni::Outcome::Err(err) => {
            return error_to_jstring(
                raw_env,
                &format!("failed to read rollbackUi argument: {err:?}"),
            );
        }
        jni::Outcome::Panic(_) => {
            return error_to_jstring(raw_env, "panicked reading rollbackUi argument");
        }
    };
    match host::ui_store::rollback(std::path::Path::new(&ui_dir)) {
        Ok(status) => {
            eprintln!(
                "rust-ai-shop: ui rolled back to version {}",
                status
                    .get("status")
                    .and_then(|value| value.get("version"))
                    .and_then(|value| value.as_u64())
                    .unwrap_or_default()
            );
            std::ptr::null_mut()
        }
        Err(error) => {
            let message = format!("rolling back ui: {error}");
            eprintln!("rust-ai-shop: {message}");
            error_to_jstring(raw_env, &message)
        }
    }
}

/// Build a `jstring` carrying `message` so the Kotlin shell can surface why
/// the bridge did not start. Returns null if even that fails.
#[cfg(target_os = "android")]
fn error_to_jstring(raw_env: *mut jni::sys::JNIEnv, message: &str) -> jni::sys::jstring {
    // SAFETY: same live JNIEnv as the caller.
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    match unowned
        .with_env(|env| env.new_string(message))
        .into_outcome()
    {
        jni::Outcome::Ok(s) => s.into_raw(),
        _ => std::ptr::null_mut(),
    }
}

/// Read a `jstring` argument into an owned `String`.
///
/// A null argument is [`jni::errors::Error::NullPtr`], so the caller can tell
/// "the shell passed nothing" apart from a conversion failure.
#[cfg(target_os = "android")]
fn jstring_to_owned(env: &mut jni::Env, raw: jni::sys::jstring) -> jni::errors::Result<String> {
    use jni::objects::{JObject, JString};

    if raw.is_null() {
        return Err(jni::errors::Error::NullPtr("jstring argument is null"));
    }
    // SAFETY: `raw` is a live argument the JVM passed to this call.
    let object = unsafe { JObject::from_raw(env, raw as jni::sys::jobject) };
    let string: JString = env.cast_local::<JString>(object)?;
    let chars = string.mutf8_chars(env)?;
    // MUTF8Chars borrows `env`; copy to owned bytes before returning.
    Ok(String::from_utf8_lossy(chars.to_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_label_is_keystore() {
        assert_eq!(KeystoreSecrets::new().source(), "keystore");
    }

    #[test]
    fn class_and_signature_match_the_kotlin_contract() {
        // The Kotlin object is `object KeystoreBridge` in package
        // `ai.rustaishop.core` — the same package as NativeBackend. A name
        // that does not match makes find_class fail on every lookup, so the
        // app silently gets no secrets at all.
        assert_eq!(KEYSTORE_BRIDGE_CLASS, "ai/rustaishop/core/KeystoreBridge");
        assert_eq!(READ_SECRET_METHOD, "readSecret");
        assert_eq!(READ_SECRET_SIG, "(Ljava/lang/String;)Ljava/lang/String;");
    }

    #[test]
    fn export_constants_match_the_kotlin_contract() {
        // AndroidBridge.exportToDownloads is a @JvmStatic companion method on
        // the class in `ai.rustaishop.core`; the JNI name and signature must
        // match or NoSuchMethodError surfaces only on a real device.
        assert_eq!(ANDROID_BRIDGE_CLASS, "ai/rustaishop/core/AndroidBridge");
        assert_eq!(EXPORT_TO_DOWNLOADS_METHOD, "exportToDownloads");
        assert_eq!(
            EXPORT_TO_DOWNLOADS_SIG,
            "(Ljava/lang/String;Ljava/lang/String;[B)Ljava/lang/String;"
        );
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn get_fails_closed_off_android_without_leaking_values() {
        let error = KeystoreSecrets::new()
            .get("openai_api_key")
            .unwrap_err()
            .to_string();
        assert!(error.contains("keystore"), "{error}");
        assert!(error.contains("only available on android"), "{error}");
        assert!(!error.contains("openai_api_key"), "{error}");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn export_fails_closed_off_android() {
        let error = AndroidExportSink::new()
            .export("report.txt", "text/plain", b"hello")
            .unwrap_err();
        assert!(error.contains("only available on android"), "{error}");
    }
}
