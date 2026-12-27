package ai.rustaishop.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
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
 * Frame C of `design/screens/05-settings-full.html`: the session's default
 * model and the turn parameters.
 *
 * Both halves are real. The model list is the live `/v1/models` catalog and
 * picking a row switches the session through the same call the composer
 * uses; the parameters go to `model.configure`, which `model.chat` then
 * applies to any request that does not set its own — so an explicit value
 * inside a request still wins.
 *
 * The provider list and "add provider" stay in the quick-settings drawer,
 * which is what the mockup's note says.
 */
@Composable
fun ProviderSettingsScreen(
    client: ApiClient,
    models: List<String>,
    selectedModel: String?,
    onSelectModel: (String) -> Unit,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var pluginId by remember { mutableStateOf<String?>(null) }
    var temperature by remember { mutableStateOf("") }
    var maxTokens by remember { mutableStateOf("") }
    var saving by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        // The parameters belong to whichever plugin holds the `model` role,
        // so read the choice first and then pin every call to it.
        val selected = when (val state = client.providers()) {
            is CallResult.Ok -> state.value.selection["model"]
                ?: state.value.roles["model"]?.firstOrNull()
            is CallResult.Error -> null
            is CallResult.ApprovalRequired -> null
        }
        pluginId = selected
        if (selected == null) {
            errorFa = "افزونه‌ای با نقش model بارگذاری نشده است."
            loading = false
            return@LaunchedEffect
        }
        when (val result = client.call(
            tool = "model.configure",
            input = buildJsonObject {},
            serializer = JsonObject.serializer(),
            plugin = selected,
        )) {
            is CallResult.Ok -> {
                val config = result.value.jsonObject
                temperature = config["temperature"]?.jsonPrimitive?.contentOrNull ?: ""
                maxTokens = config["max_tokens"]?.jsonPrimitive?.contentOrNull ?: ""
                loading = false
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
        }
    }

    fun save() {
        val target = pluginId ?: return
        scope.launch {
            saving = true
            noticeFa = null
            val input = buildJsonObject {
                temperature.trim().toDoubleOrNull()?.let { put("temperature", it) }
                maxTokens.trim().toIntOrNull()?.let { put("max_tokens", it) }
            }
            when (val result = client.call(
                tool = "model.configure",
                input = input,
                serializer = JsonObject.serializer(),
                plugin = target,
            )) {
                is CallResult.Error -> {
                    saving = false
                    noticeFa = result.messageFa
                }
                else -> {
                    saving = false
                    noticeFa = "ذخیره شد."
                }
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(
            title = "مدل پیش‌فرض این نشست",
            modifier = Modifier.padding(top = 6.dp),
        ) {
            Text(
                "از /v1/models",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        when {
            loading -> Text(
                "در حال خواندن…",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )

            errorFa != null && models.isEmpty() -> Text(
                errorFa.orEmpty(),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )

            models.isEmpty() -> Text(
                "مدلی از سرور نیامد.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )

            else -> Surface(
                modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                shape = RoundedCornerShape(12.dp),
                color = MaterialTheme.colorScheme.surface,
                border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
            ) {
                Column {
                    models.forEach { id ->
                        val on = id == selectedModel
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(
                                    if (on) ShopChip else androidx.compose.ui.graphics.Color.Transparent,
                                    RoundedCornerShape(7.dp),
                                )
                                .clickable { onSelectModel(id) }
                                .padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("🤖", fontSize = 12.sp)
                            Text(
                                id,
                                fontSize = 10.5.sp,
                                fontWeight = if (on) FontWeight.Bold else FontWeight.Normal,
                                color = MaterialTheme.colorScheme.onSurface,
                                modifier = Modifier.weight(1f).padding(start = 6.dp),
                            )
                            if (on) {
                                Text(
                                    "فعلی",
                                    fontSize = 9.sp,
                                    fontWeight = FontWeight.Bold,
                                    color = ShopPrimaryDark,
                                )
                            }
                        }
                    }
                }
            }
        }

        SectionRow(title = "پارامترهای Turn", modifier = Modifier.padding(top = 16.dp))
        OutlinedTextField(
            value = temperature,
            onValueChange = { temperature = it },
            label = { Text("دما (temperature) — ۰ تا ۲") },
            placeholder = { Text("مثلاً 0.7") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )
        OutlinedTextField(
            value = maxTokens,
            onValueChange = { maxTokens = it.filter { c -> c.isDigit() } },
            label = { Text("حد توکن پاسخ") },
            placeholder = { Text("مثلاً 4096") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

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

        PrimaryButton(
            text = if (saving) "در حال ذخیره…" else "ذخیره",
            modifier = Modifier.padding(top = 12.dp),
            enabled = !saving && pluginId != null,
            onClick = { save() },
        )

        Note(
            text = "لیست Providerها و افزودن Provider جدید در «تنظیمات سریع» کشوی همبرگر است؛ اینجا فقط پیش‌فرض نشست و پارامترها تنظیم می‌شود. مقداری که داخل خود درخواست بیاید بر این‌ها مقدم است.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}
