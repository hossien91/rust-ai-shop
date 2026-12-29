package ai.rustaishop.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.KeystoreBridge
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Frame B of `design/screens/05-settings-full.html`: the shop connection.
 *
 * Saving is real — `store.configure` takes the base URL and the two keys go
 * straight into the Keystore entry the plugin reads from, so they never
 * cross the local HTTP bridge. Reading is real too, through `store.settings`,
 * which reports each secret only as present or absent.
 *
 * Two controls in the mockup have no backend: `تست اتصال` (no plugin exposes
 * a connection check) and the profile picker (there is no multi-store
 * profile concept). Both are drawn disabled with the reason printed rather
 * than wired to nothing.
 */
@Composable
fun StoreSettingsScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var saving by remember { mutableStateOf(false) }
    var testing by remember { mutableStateOf(false) }
    var testResult by remember { mutableStateOf<String?>(null) }

    var storeId by remember { mutableStateOf<String?>(null) }
    var baseUrl by remember { mutableStateOf("") }
    var keySet by remember { mutableStateOf(false) }
    var secretSet by remember { mutableStateOf(false) }
    var keyEntry by remember { mutableStateOf("wc_consumer_key") }
    var secretEntry by remember { mutableStateOf("wc_consumer_secret") }
    var keyField by remember { mutableStateOf("") }
    var secretField by remember { mutableStateOf("") }

    // WordPress credentials for wp/v2 media uploads (Application Password).
    var wpUsernameSet by remember { mutableStateOf(false) }
    var wpAppPasswordSet by remember { mutableStateOf(false) }
    var wpUsernameEntry by remember { mutableStateOf("wp_username") }
    var wpAppPasswordEntry by remember { mutableStateOf("wp_app_password") }
    var wpUsernameField by remember { mutableStateOf("") }
    var wpPasswordField by remember { mutableStateOf("") }

    LaunchedEffect(Unit) {
        // The plugin id is resolved from the roles it provides rather than
        // hardcoded, so renaming the bundle does not silently break this
        // page into writing keys for nothing.
        val id = when (val result = client.plugins()) {
            is CallResult.Ok -> result.value.plugins.firstOrNull { "store" in it.roles }?.id
            is CallResult.Error -> null
            is CallResult.ApprovalRequired -> null
        }
        storeId = id
        if (id == null) {
            errorFa = "افزونهٔ فروشگاه بارگذاری نشده است."
            loading = false
            return@LaunchedEffect
        }
        when (val result = client.call(
            tool = "store.settings",
            input = buildJsonObject {},
            serializer = JsonObject.serializer(),
            plugin = id,
        )) {
            is CallResult.Ok -> {
                val config = result.value.jsonObject
                baseUrl = config["base_url"]?.jsonPrimitive?.contentOrNull ?: ""
                keySet = config["consumer_key_set"]?.jsonPrimitive?.contentOrNull == "true"
                secretSet = config["consumer_secret_set"]?.jsonPrimitive?.contentOrNull == "true"
                wpUsernameSet = config["wp_username_set"]?.jsonPrimitive?.contentOrNull == "true"
                wpAppPasswordSet = config["wp_app_password_set"]?.jsonPrimitive?.contentOrNull == "true"
                config["secrets"]?.jsonObject?.get("consumer_key")?.jsonPrimitive?.contentOrNull
                    ?.let { keyEntry = it }
                config["secrets"]?.jsonObject?.get("consumer_secret")?.jsonPrimitive?.contentOrNull
                    ?.let { secretEntry = it }
                config["secrets"]?.jsonObject?.get("wp_username")?.jsonPrimitive?.contentOrNull
                    ?.let { wpUsernameEntry = it }
                config["secrets"]?.jsonObject?.get("wp_app_password")?.jsonPrimitive?.contentOrNull
                    ?.let { wpAppPasswordEntry = it }
                loading = false
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
        }
    }

    fun testConnection() {
        val id = storeId ?: return
        scope.launch {
            testing = true
            testResult = null
            when (val result = client.call(
                tool = "store.test_connection",
                input = buildJsonObject {},
                serializer = JsonObject.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    val config = result.value.jsonObject
                    val connected = config["connected"]?.jsonPrimitive?.contentOrNull == "true"
                    if (connected) {
                        val storeName = config["store_name"]?.jsonPrimitive?.contentOrNull ?: ""
                        val wcVersion = config["wc_version"]?.jsonPrimitive?.contentOrNull ?: ""
                        val wpReady = config["wp_media_ready"]?.jsonPrimitive?.contentOrNull == "true"
                        val wpNote = if (!wpReady) "\n⚠️ برای آپلود عکس: نام کاربری و رمز برنامه وردپرس را وارد کنید." else ""
                        testResult = "✅ اتصال برقرار شد${if (storeName.isNotEmpty()) " — $storeName" else ""}${if (wcVersion.isNotEmpty()) " (WooCommerce $wcVersion)" else ""}$wpNote"
                    } else {
                        val error = config["error"]?.jsonPrimitive?.contentOrNull ?: "خطای ناشناخته"
                        testResult = "❌ $error"
                    }
                    testing = false
                }
                is CallResult.Error -> {
                    testing = false
                    testResult = "❌ ${result.messageFa}"
                }
                is CallResult.ApprovalRequired -> testing = false
            }
        }
    }

    fun save() {
        val id = storeId ?: return
        scope.launch {
            saving = true
            noticeFa = null
            if (baseUrl.isBlank()) {
                saving = false
                noticeFa = "آدرس سایت را وارد کنید."
                return@launch
            }
            when (val result = client.call(
                tool = "store.configure",
                input = buildJsonObject { put("base_url", baseUrl.trim()) },
                serializer = JsonObject.serializer(),
                plugin = id,
            )) {
                is CallResult.Error -> {
                    saving = false
                    noticeFa = result.messageFa
                    return@launch
                }
                else -> Unit
            }
            // The keys go straight to the Keystore entry the plugin reads;
            // they are never put in a request body.
            runCatching {
                if (keyField.isNotBlank()) {
                    KeystoreBridge.writeSecret(context, keyEntry, keyField.trim())
                    keySet = true
                    keyField = ""
                }
                if (secretField.isNotBlank()) {
                    KeystoreBridge.writeSecret(context, secretEntry, secretField.trim())
                    secretSet = true
                    secretField = ""
                }
                if (wpUsernameField.isNotBlank()) {
                    KeystoreBridge.writeSecret(context, wpUsernameEntry, wpUsernameField.trim())
                    wpUsernameSet = true
                    wpUsernameField = ""
                }
                if (wpPasswordField.isNotBlank()) {
                    KeystoreBridge.writeSecret(context, wpAppPasswordEntry, wpPasswordField.trim())
                    wpAppPasswordSet = true
                    wpPasswordField = ""
                }
            }.onFailure {
                saving = false
                noticeFa = "ذخیرهٔ کلیدها در Keystore ناموفق بود."
                return@launch
            }
            saving = false
            noticeFa = "ذخیره شد."
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        if (loading) {
            Text(
                "در حال خواندن…",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )
            return@Column
        }

        OutlinedTextField(
            value = baseUrl,
            onValueChange = { baseUrl = it },
            label = { Text("آدرس سایت (فقط HTTPS)") },
            placeholder = { Text("https://shop.example.com") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = androidx.compose.foundation.shape.RoundedCornerShape(12.dp),
        )

        OutlinedTextField(
            value = keyField,
            onValueChange = { keyField = it },
            label = {
                Text(
                    if (keySet) "Consumer Key — تنظیم‌شده" else "Consumer Key",
                )
            },
            placeholder = { Text("••••••••") },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = androidx.compose.foundation.shape.RoundedCornerShape(12.dp),
        )
        Text(
            "فقط داخل Keystore ذخیره می‌شود؛ از مسیر سرور عبور نمی‌کند.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 2.dp),
        )

        OutlinedTextField(
            value = secretField,
            onValueChange = { secretField = it },
            label = {
                Text(
                    if (secretSet) "Consumer Secret — تنظیم‌شده" else "Consumer Secret",
                )
            },
            placeholder = { Text("••••••••") },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = androidx.compose.foundation.shape.RoundedCornerShape(12.dp),
        )

        // WordPress credentials for wp/v2 media uploads.
        OutlinedTextField(
            value = wpUsernameField,
            onValueChange = { wpUsernameField = it },
            label = {
                Text(
                    if (wpUsernameSet) "نام کاربری وردپرس — تنظیم‌شده" else "نام کاربری وردپرس (برای آپلود عکس)",
                )
            },
            placeholder = { Text("admin") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = androidx.compose.foundation.shape.RoundedCornerShape(12.dp),
        )
        OutlinedTextField(
            value = wpPasswordField,
            onValueChange = { wpPasswordField = it },
            label = {
                Text(
                    if (wpAppPasswordSet) "رمز برنامه وردپرس — تنظیم‌شده" else "رمز برنامه وردپرس (Application Password)",
                )
            },
            placeholder = { Text("xxxx xxxx xxxx xxxx xxxx xxxx") },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = androidx.compose.foundation.shape.RoundedCornerShape(12.dp),
        )
        Text(
            "برای آپلود عکس محصول لازم است. در پیشخوان وردپرس: کاربران ← نمایه ← رمزهای برنامه.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 2.dp),
        )

        SectionRow(title = "جزئیات اتصال", modifier = Modifier.padding(top = 16.dp))
        KvRow(label = "نسخهٔ API", value = "wc/v3")
        KvRow(label = "پروفایل فروشگاه", value = "تک‌فروشگاهی")
        KvRow(label = "آپلود عکس (رسانه)", value = if (wpUsernameSet && wpAppPasswordSet) "آماده ✅" else "نیاز به رمز برنامه ⚠️")

        errorFa?.let { message ->
            Text(
                message,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )
        }
        noticeFa?.let { message ->
            Text(
                message,
                style = MaterialTheme.typography.bodySmall,
                color = ShopPrimaryDark,
                modifier = Modifier.padding(top = 8.dp),
            )
        }

        // Test connection button - now enabled!
        PrimaryButton(
            text = if (testing) "در حال تست…" else "تست اتصال",
            modifier = Modifier.padding(top = 14.dp),
            enabled = !testing && storeId != null && baseUrl.isNotBlank(),
            onClick = { testConnection() },
        )
        testResult?.let { result ->
            Text(
                result,
                style = MaterialTheme.typography.bodySmall,
                color = if (result.startsWith("✅")) ShopPrimaryDark else MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 6.dp),
            )
        }

        PrimaryButton(
            text = if (saving) "در حال ذخیره…" else "ذخیره",
            modifier = Modifier.padding(top = 10.dp),
            enabled = !saving && storeId != null,
            onClick = { save() },
        )

        Note(
            text = "🔐 ترافیک HTTP مسدود است (فقط HTTPS). هر پروفایل فروشگاه secret جدا دارد که فقط در Keystore می‌ماند.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}
