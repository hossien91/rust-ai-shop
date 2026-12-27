package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.KeystoreBridge
import ai.rustaishop.ui.theme.ShopAmber
import ai.rustaishop.ui.theme.ShopAmberBg
import ai.rustaishop.ui.theme.ShopAmberLine
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopInput
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopSuccess
import ai.rustaishop.ui.theme.ShopSuccessBg
import ai.rustaishop.ui.theme.ShopChip
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.put

/**
 * Frames B / B+ / B++ of `design/screens/04-settings-quick.html`: the
 * providers sub-page reached from the hamburger drawer's ارائه‌دهندگان row.
 *
 * Every control here is backed by a real call — `GET`/`PUT /providers` for
 * the list and the choice, `model.configure` pinned to one plugin for the
 * settings, `model.list_models` for the extract button. The relay field is
 * drawn disabled because no plugin implements it yet: a field that looks
 * saveable and silently does nothing is the failure this page exists to
 * avoid.
 */
@Composable
fun ProvidersScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var providers by remember { mutableStateOf<List<ProviderUi>>(emptyList()) }

    var addOpen by remember { mutableStateOf(false) }
    var nameField by remember { mutableStateOf("") }
    var baseUrlField by remember { mutableStateOf("") }
    var keyField by remember { mutableStateOf("") }
    var saving by remember { mutableStateOf(false) }

    // New: for adding a completely new provider by ID
    var newProviderId by remember { mutableStateOf("") }
    var addingNew by remember { mutableStateOf(false) }

    var extractOpen by remember { mutableStateOf(false) }
    var extracting by remember { mutableStateOf(false) }
    var extracted by remember { mutableStateOf<List<String>>(emptyList()) }
    var checked by remember { mutableStateOf(setOf<String>()) }

    val active = providers.firstOrNull { it.selected } ?: providers.firstOrNull()

    fun refresh() {
        scope.launch {
            loading = true
            errorFa = null
            when (val state = client.providers()) {
                is CallResult.Error -> {
                    errorFa = state.messageFa
                    loading = false
                }
                is CallResult.ApprovalRequired -> loading = false
                is CallResult.Ok -> {
                    val ids = state.value.roles["model"].orEmpty()
                    val selected = state.value.selection["model"]
                    providers = ids.map { readProvider(client, it, it == selected) }
                    loading = false
                }
            }
        }
    }

    fun select(id: String) {
        scope.launch {
            when (val result = client.selectProvider("model", id)) {
                is CallResult.Error -> noticeFa = result.messageFa
                else -> refresh()
            }
        }
    }

    fun addNewProvider() {
        val id = newProviderId.trim()
        if (id.isEmpty()) {
            noticeFa = "شناسهٔ Provider را وارد کنید."
            return
        }
        scope.launch {
            addingNew = true
            noticeFa = null
            when (val result = client.selectProvider("model", id)) {
                is CallResult.Error -> {
                    addingNew = false
                    noticeFa = result.messageFa
                }
                else -> {
                    addingNew = false
                    newProviderId = ""
                    noticeFa = "Provider `$id` اضافه شد."
                    refresh()
                }
            }
        }
    }

    fun save() {
        val target = active ?: return
        scope.launch {
            saving = true
            noticeFa = null
            val input = buildJsonObject {
                if (baseUrlField.isNotBlank()) put("base_url", baseUrlField.trim())
                if (nameField.isNotBlank()) put("name", nameField.trim())
            }
            when (val result = client.call(
                tool = "model.configure",
                input = input,
                serializer = JsonObject.serializer(),
                plugin = target.id,
            )) {
                is CallResult.Error -> {
                    saving = false
                    noticeFa = result.messageFa
                }
                else -> {
                    // The key never crosses the local HTTP bridge: it goes
                    // straight into the Keystore entry the plugin reads.
                    if (keyField.isNotBlank() && target.secret.isNotBlank()) {
                        runCatching {
                            KeystoreBridge.writeSecret(context, target.secret, keyField.trim())
                        }.onFailure {
                            noticeFa = "ذخیرهٔ کلید در Keystore ناموفق بود."
                        }
                    }
                    keyField = ""
                    saving = false
                    addOpen = false
                    noticeFa = noticeFa ?: "ذخیره شد."
                    refresh()
                }
            }
        }
    }

    fun extract() {
        val target = active ?: return
        scope.launch {
            extracting = true
            noticeFa = null
            when (val result = client.call(
                tool = "model.list_models",
                input = buildJsonObject {},
                serializer = JsonObject.serializer(),
                plugin = target.id,
            )) {
                is CallResult.Error -> {
                    extracting = false
                    noticeFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> extracting = false
                is CallResult.Ok -> {
                    extracted = result.value.jsonObject["models"]?.jsonArray
                        ?.mapNotNull { item -> item.jsonObject["id"]?.jsonPrimitive?.contentOrNull }
                        .orEmpty()
                    checked = extracted.toSet()
                    extracting = false
                    extractOpen = extracted.isNotEmpty()
                    if (extracted.isEmpty()) {
                        noticeFa = "مدلی از این ارائه‌دهنده برنگشت."
                    }
                }
            }
        }
    }

    fun confirmModels() {
        val target = active ?: return
        val chosen = checked.toList()
        scope.launch {
            when (val result = client.call(
                tool = "model.configure",
                input = buildJsonObject {
                    put("models", kotlinx.serialization.json.JsonArray(chosen.map {
                        kotlinx.serialization.json.JsonPrimitive(it)
                    }))
                    chosen.firstOrNull()?.let { put("model", it) }
                },
                serializer = JsonObject.serializer(),
                plugin = target.id,
            )) {
                is CallResult.Error -> noticeFa = result.messageFa
                else -> {
                    extractOpen = false
                    noticeFa = "${chosen.size} مدل ذخیره شد."
                    refresh()
                }
            }
        }
    }

    LaunchedEffect(Unit) { refresh() }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        Text(
            "› بازگشت",
            style = MaterialTheme.typography.labelLarge,
            fontWeight = FontWeight.ExtraBold,
            color = ShopPrimaryDark,
            modifier = Modifier
                .clip(RoundedCornerShape(8.dp))
                .clickable(onClick = onBack)
                .padding(vertical = 4.dp),
        )

        SectionRow(title = "Providerها") {
            Box(
                modifier = Modifier
                    .size(32.dp)
                    .clip(RoundedCornerShape(50))
                    .background(Brush.horizontalGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan)))
                    .clickable {
                        addOpen = !addOpen
                        extractOpen = false
                        if (addOpen) {
                            // Prefill from what the active provider already
                            // has, so the card edits rather than invents.
                            nameField = active?.name.orEmpty()
                            baseUrlField = active?.baseUrl.orEmpty()
                            keyField = ""
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Filled.Add, contentDescription = "افزودن Provider", tint = Color.White)
            }
        }

        noticeFa?.let { message ->
            Text(
                message,
                style = MaterialTheme.typography.bodySmall,
                color = ShopPrimaryDark,
                modifier = Modifier.padding(top = 6.dp),
            )
        }

        when {
            loading -> Box(
                Modifier.fillMaxWidth().padding(vertical = 24.dp),
                contentAlignment = Alignment.Center,
            ) { CircularProgressIndicator() }

            errorFa != null -> Text(
                errorFa.orEmpty(),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )

            providers.isEmpty() -> Text(
                "افزونه‌ای با نقش model بارگذاری نشده است.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )

            else -> Column(
                Modifier.padding(top = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                providers.forEach { provider ->
                    ProviderRow(provider = provider, onSelect = { select(provider.id) })
                }
            }
        }

        // New: Add a completely new provider by ID
        SectionRow(title = "افزودن Provider جدید", modifier = Modifier.padding(top = 14.dp))
        Surface(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
            color = ShopInput,
            border = BorderStroke(1.5.dp, ShopLine),
        ) {
            Column(Modifier.padding(horizontal = 11.dp, vertical = 9.dp)) {
                OutlinedTextField(
                    value = newProviderId,
                    onValueChange = { newProviderId = it },
                    label = { Text("شناسهٔ Provider") },
                    placeholder = { Text("مثلاً: my-custom-provider") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(12.dp),
                )
                Text(
                    "این شناسه باید با plugin.toml یک افزونهٔ بارگذاری‌شده مطابقت داشته باشد.",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 4.dp),
                )
                PrimaryButton(
                    text = if (addingNew) "در حال افزودن…" else "افزودن Provider",
                    enabled = !addingNew && newProviderId.isNotBlank(),
                    onClick = { addNewProvider() },
                    modifier = Modifier.padding(top = 8.dp),
                )
            }
        }

        SectionRow(title = "رله اتصال", modifier = Modifier.padding(top = 18.dp))
        Surface(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
            color = ShopInput,
            border = BorderStroke(1.5.dp, ShopLine),
        ) {
            Column(Modifier.padding(horizontal = 11.dp, vertical = 9.dp)) {
                Text(
                    "آدرس رله (Relay)",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                )
                Text(
                    "—",
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Bold,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
        }
        OutlinedButton(
            onClick = {},
            enabled = false,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("ذخیره رله", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }
        Text(
            "پشتیبانی نمی‌شود: هیچ افزونه‌ای ابزار relay ندارد، پس این فیلد ذخیره نمی‌شود.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 4.dp),
        )

        Note(
            text = "🔐 کلید API هر Provider فقط داخل Android Keystore ذخیره می‌شود (trait Secrets).",
            modifier = Modifier.padding(top = 14.dp),
        )

        if (extractOpen) {
            ExtractCard(
                models = extracted,
                checked = checked,
                onToggle = { id ->
                    checked = if (id in checked) checked - id else checked + id
                },
                onAll = { checked = extracted.toSet() },
                onNone = { checked = emptySet() },
                onConfirm = { confirmModels() },
                onClose = { extractOpen = false },
                modifier = Modifier.padding(top = 14.dp),
            )
        } else if (addOpen && active != null) {
            AddCard(
                target = active,
                name = nameField,
                baseUrl = baseUrlField,
                apiKey = keyField,
                saving = saving,
                extracting = extracting,
                onName = { nameField = it },
                onBaseUrl = { baseUrlField = it },
                onKey = { keyField = it },
                onExtract = { extract() },
                onSave = { save() },
                onCancel = { addOpen = false },
                modifier = Modifier.padding(top = 14.dp),
            )
        }
    }
}

/** One row of the provider list (design B). */
private data class ProviderUi(
    val id: String,
    val selected: Boolean,
    val name: String,
    val model: String,
    val baseUrl: String,
    /** Keystore entry this plugin reads its API key from; empty when the plugin has no settings. */
    val secret: String,
    val configurable: Boolean,
)

/**
 * Read one provider's settings.
 *
 * `model.configure` with an empty body changes nothing and reports the
 * current config, so the same call doubles as a read. A plugin without the
 * tool answers with its own "unsupported" error, which is how a
 * configurable provider is told apart from one that has no settings — the
 * row stays, marked unconfigurable, instead of vanishing.
 */
private suspend fun readProvider(client: ApiClient, id: String, selected: Boolean): ProviderUi {
    val plain = ProviderUi(
        id = id,
        selected = selected,
        name = id,
        model = "—",
        baseUrl = "",
        secret = "",
        configurable = false,
    )
    val result = client.call(
        tool = "model.configure",
        input = buildJsonObject {},
        serializer = JsonObject.serializer(),
        plugin = id,
    )
    val config = (result as? CallResult.Ok<JsonObject>)?.value?.jsonObject ?: return plain
    return ProviderUi(
        id = id,
        selected = selected,
        name = config["name"]?.jsonPrimitive?.contentOrNull ?: id,
        model = config["model"]?.jsonPrimitive?.contentOrNull ?: "—",
        baseUrl = config["base_url"]?.jsonPrimitive?.contentOrNull ?: "",
        secret = config["secret"]?.jsonPrimitive?.contentOrNull ?: "",
        configurable = true,
    )
}


@Composable
private fun ProviderRow(provider: ProviderUi, onSelect: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .background(MaterialTheme.colorScheme.surface)
            .clickable(onClick = onSelect)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text("🤖", fontSize = 18.sp, modifier = Modifier.padding(end = 10.dp))
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    provider.name,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                if (provider.selected) {
                    Text(
                        " · پیش‌فرض",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Bold,
                        color = ShopPrimaryDark,
                        modifier = Modifier.padding(start = 4.dp),
                    )
                }
            }
            Text(
                buildString {
                    append(provider.model)
                    if (!provider.configurable) append(" · بدون پیکربندی")
                },
                fontSize = 10.sp,
                color = ShopMuted,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        PillBadge(
            text = if (provider.selected) "فعال" else "ذخیره‌شده",
            tone = if (provider.selected) PillTone.On else PillTone.Off,
        )
    }
}




/** Frame B+: the add-provider card. */
@Composable
private fun AddCard(
    target: ProviderUi,
    name: String,
    baseUrl: String,
    apiKey: String,
    saving: Boolean,
    extracting: Boolean,
    onName: (String) -> Unit,
    onBaseUrl: (String) -> Unit,
    onKey: (String) -> Unit,
    onExtract: () -> Unit,
    onSave: () -> Unit,
    onCancel: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.5.dp, ShopPrimary),
        shadowElevation = 6.dp,
    ) {
        Column(Modifier.padding(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "افزودن Provider جدید",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.ExtraBold,
                    color = ShopPrimaryDark,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    "✕ بستن",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = ShopMuted,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onCancel)
                        .padding(4.dp),
                )
            }

            OutlinedTextField(
                value = name,
                onValueChange = onName,
                label = { Text("نام Provider") },
                placeholder = { Text("مثلاً: OpenRouter") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                value = baseUrl,
                onValueChange = onBaseUrl,
                label = { Text("Base URL") },
                placeholder = { Text("https://api.example.com/v1") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                value = apiKey,
                onValueChange = onKey,
                label = { Text("API Key") },
                placeholder = { Text("••••••••") },
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                shape = RoundedCornerShape(12.dp),
            )
            Text(
                "فقط داخل Keystore ذخیره می‌شود؛ از مسیر سرور عبور نمی‌کند.",
                style = MaterialTheme.typography.labelSmall,
                color = ShopMuted,
                modifier = Modifier.padding(top = 4.dp),
            )

            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "مدل‌ها",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = ShopPrimaryDark,
                    modifier = Modifier.weight(1f),
                )
                OutlinedButton(
                    onClick = onExtract,
                    enabled = !saving && !extracting && target.configurable,
                    shape = RoundedCornerShape(50),
                    border = BorderStroke(1.dp, ShopPrimary),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                    contentPadding = androidx.compose.foundation.layout.PaddingValues(
                        horizontal = 12.dp,
                        vertical = 4.dp,
                    ),
                ) {
                    Text(
                        if (extracting) "در حال استخراج…" else "⬇ استخراج مدل‌ها",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.ExtraBold,
                    )
                }
            }

            PrimaryButton(
                text = if (saving) "در حال ذخیره…" else "ذخیره Provider",
                enabled = !saving && target.configurable,
                onClick = onSave,
            )
            OutlinedButton(
                onClick = onCancel,
                enabled = !saving,
                modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                shape = RoundedCornerShape(12.dp),
                border = BorderStroke(1.5.dp, ShopPrimary),
                colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
            ) {
                Text("انصراف", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
            }

            if (!target.configurable) {
                Text(
                    "این ارائه‌دهنده ابزار model.configure ندارد؛ Base URL، کلید و مدل‌هایش از اینجا قابل تنظیم نیست.",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 8.dp),
                )
            }
        }
    }
}

/** Frame B++: the extract-models card. */
@Composable
private fun ExtractCard(
    models: List<String>,
    checked: Set<String>,
    onToggle: (String) -> Unit,
    onAll: () -> Unit,
    onNone: () -> Unit,
    onConfirm: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.5.dp, ShopPrimary),
        shadowElevation = 6.dp,
    ) {
        Column(Modifier.padding(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "استخراج مدل‌ها",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.ExtraBold,
                    color = ShopPrimaryDark,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    "✕ بستن",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = ShopMuted,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onClose)
                        .padding(4.dp),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    onClick = onAll,
                    modifier = Modifier.weight(1f),
                    shape = RoundedCornerShape(12.dp),
                    border = BorderStroke(1.5.dp, ShopPrimary),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                    contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = 6.dp),
                ) {
                    Text("انتخاب همه", fontSize = 11.sp, fontWeight = FontWeight.ExtraBold)
                }
                OutlinedButton(
                    onClick = onNone,
                    modifier = Modifier.weight(1f),
                    shape = RoundedCornerShape(12.dp),
                    border = BorderStroke(1.5.dp, ShopPrimary),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                    contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = 6.dp),
                ) {
                    Text("عدم انتخاب همه", fontSize = 11.sp, fontWeight = FontWeight.ExtraBold)
                }
            }

            Column(
                Modifier.padding(top = 8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                models.forEach { id ->
                    val on = id in checked
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(10.dp))
                            .background(if (on) ShopChip else Color.Transparent)
                            .clickable { onToggle(id) }
                            .padding(horizontal = 6.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            if (on) "☑" else "☐",
                            fontSize = 15.sp,
                            fontWeight = if (on) FontWeight.Bold else FontWeight.Normal,
                            color = if (on) ShopPrimary else ShopMuted,
                        )
                        Text(
                            id,
                            fontSize = 11.5.sp,
                            fontWeight = if (on) FontWeight.Bold else FontWeight.Normal,
                            color = MaterialTheme.colorScheme.onSurface,
                            modifier = Modifier.padding(start = 8.dp).weight(1f),
                        )
                    }
                }
            }

            PrimaryButton(
                text = "تأیید انتخاب مدل‌ها",
                enabled = checked.isNotEmpty(),
                onClick = onConfirm,
            )
        }
    }
}
