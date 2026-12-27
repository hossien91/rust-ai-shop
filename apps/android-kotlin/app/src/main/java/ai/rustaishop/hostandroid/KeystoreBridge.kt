package ai.rustaishop.hostandroid

/**
 * JNI-facing façade expected by `crates/host-android`:
 *
 * - Rust (`lib.rs`) resolves `ai/rustaishop/hostandroid/KeystoreBridge`
 *   via `FindClass` and calls the static method
 *   `readSecret(Ljava/lang/String;)Ljava/lang/String;`.
 * - The real implementation (AES-GCM Keystore + in-memory cache) lives in
 *   `ai.rustaishop.core.KeystoreBridge`. This object only forwards, so
 *   both sides share one cache and one crypto path — no duplication.
 *
 * FQCN note (the mismatch this file fixes): before it existed, only
 * `ai.rustaishop.core.KeystoreBridge` was present, so Rust's `FindClass`
 * failed and every secret read surfaced as
 * `SecretError::Backend("jni error while reading secret")` (fail-closed).
 * Keep this FQCN in sync with `KEYSTORE_BRIDGE_CLASS` in host-android.
 */
object KeystoreBridge {

    /** JNI entry point. `null` means "no such secret". Cache-only; see core object. */
    @JvmStatic
    fun readSecret(name: String): String? = ai.rustaishop.core.KeystoreBridge.readSecret(name)
}
