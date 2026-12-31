package ai.rustaishop.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Android Keystore bridge — the Kotlin side of the JNI contract in
 * `crates/host-android` (`ai.rustaishop.hostandroid.KeystoreBridge.readSecret`).
 *
 * Secrets (bridge bearer token, shop keys) are encrypted with an
 * AES-GCM key that never leaves the Keystore; ciphertext is stored in
 * app-private prefs. Values are never logged and never put in UI state.
 */
object KeystoreBridge {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val KEY_ALIAS = "rustaishop_secrets_v1"
    private const val PREFS = "keystore_secrets"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val GCM_TAG_BITS = 128

    @JvmStatic
    fun readSecret(name: String): String? {
        // Called from Rust via JNI: needs a Context-free path, so it reads
        // the in-memory cache populated by writeSecret/readSecretWithContext.
        return cache[name]
    }

    fun readSecretWithContext(context: Context, name: String): String? {
        cache[name]?.let { return it }
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val encoded = prefs.getString(name, null) ?: return null
        val plain = decrypt(encoded) ?: return null
        cache[name] = plain
        return plain
    }

    /**
     * Decrypt every stored secret into the in-memory cache.
     *
     * JNI reaches [readSecret], which is Context-free and can only see the
     * cache — so a secret written on a previous run would be invisible to the
     * Rust side until something called [readSecretWithContext] for that exact
     * name. Warming the whole cache at startup removes that ordering
     * requirement without hardcoding which names the plugins ask for.
     */
    fun warm(context: Context) {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        for ((name, value) in prefs.all) {
            if (name in cache) continue
            val encoded = value as? String ?: continue
            decrypt(encoded)?.let { cache[name] = it }
        }
    }

    fun writeSecret(context: Context, name: String, value: String) {
        cache[name] = value
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        val iv = cipher.iv
        val ct = cipher.doFinal(value.toByteArray(Charsets.UTF_8))
        val encoded = Base64.encodeToString(iv + byteArrayOf(0) + ct, Base64.NO_WRAP)
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(name, encoded).apply()
    }

    /**
     * Remove a secret from the encrypted prefs and the in-memory cache, so
     * the next `readSecret` sees it as absent immediately. Returns false when
     * the remove could not be committed; the cached value is then kept.
     */
    fun deleteSecret(context: Context, name: String): Boolean {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (!prefs.contains(name)) {
            cache.remove(name)
            return true
        }
        val removed = prefs.edit().remove(name).commit()
        if (removed) cache.remove(name)
        return removed
    }

    fun hasSecret(context: Context, name: String): Boolean =
        runCatching { !readSecretWithContext(context, name).isNullOrBlank() }.getOrDefault(false)

    private fun decrypt(encoded: String): String? = runCatching {
        val bytes = Base64.decode(encoded, Base64.NO_WRAP)
        val sep = bytes.indexOf(0)
        if (sep < 0) return null
        val iv = bytes.copyOfRange(0, sep)
        val ct = bytes.copyOfRange(sep + 1, bytes.size)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, secretKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
        String(cipher.doFinal(ct), Charsets.UTF_8)
    }.getOrNull()

    private fun secretKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        gen.init(spec)
        return gen.generateKey()
    }

    private val cache = mutableMapOf<String, String>()
}
