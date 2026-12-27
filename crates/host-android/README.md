# host-android

JNI bridge for the Android shell (phase 6, Rust side).

The Kotlin shell owns the Android Keystore. This crate exports the JNI
entry points and implements `KeystoreSecrets`, a `plugin_sdk::Secrets`
source backed by the Kotlin `KeystoreBridge` object:

```kotlin
package ai.rustaishop.hostandroid

object KeystoreBridge {
    @JvmStatic fun readSecret(name: String): String? = /* Keystore lookup */
}
```

`null` means "no such secret". Java exceptions surface as value-free
`SecretError`s — no secret value ever reaches an error message or log.

Build: `cargo build -p host-android --target aarch64-linux-android`
(produces `libhost_android.so` for the APK).
