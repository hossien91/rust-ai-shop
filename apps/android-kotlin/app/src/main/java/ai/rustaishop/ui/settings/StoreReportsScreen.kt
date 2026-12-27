package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.ui.theme.ShopAmber
import ai.rustaishop.ui.theme.ShopCard
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopSuccess
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.put
import java.time.LocalDate

/**
 * The store report card: how many products and completed orders the shop
 * has, what today brought in, and what the completed orders sum to.
 *
 * Everything here is read-only — `store.products.list` and
 * `store.orders.list` for the numbers, `store.settings` for the connection
 * status — so the page has no approval gate and a refresh just re-runs the
 * same three calls. The plugin id is resolved from the roles it provides
 * rather than hardcoded, exactly like [StoreSettingsScreen].
 *
 * Only the first page of each list is pulled (`per_page = 100`), so the
 * counts are "up to the first 100" and the sums are over those orders;
 * the note under the grid says so instead of implying a full audit.
 */
@Composable
fun StoreReportsScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var storeId by remember { mutableStateOf<String?>(null) }
    var hasData by remember { mutableStateOf(false) }

    var productCount by remember { mutableStateOf(0L) }
    var orderCount by remember { mutableStateOf(0L) }
    var todaySales by remember { mutableStateOf(0.0) }
    var totalRevenue by remember { mutableStateOf(0.0) }

    var configured by remember { mutableStateOf<Boolean?>(null) }
    var baseUrl by remember { mutableStateOf("") }
    var keySet by remember { mutableStateOf(false) }

    suspend fun loadReports() {
        loading = true
        errorFa = null

        // The plugin id is resolved from the roles it provides rather than
        // hardcoded, so renaming the bundle does not silently break this
        // page into calling nothing.
        val id = storeId ?: when (val result = client.plugins()) {
            is CallResult.Ok -> result.value.plugins.firstOrNull { "store" in it.roles }?.id
            is CallResult.Error -> null
            is CallResult.ApprovalRequired -> null
        }
        if (id == null) {
            errorFa = "افزونهٔ فروشگاه بارگذاری نشده است."
            loading = false
            return
        }
        storeId = id

        // One failure should not blank the other numbers, so the first
        // error is kept and the rest of the calls still run.
        var firstError: String? = null

        when (val result = client.call(
            tool = "store.settings",
            input = buildJsonObject {},
            serializer = JsonObject.serializer(),
            plugin = id,
        )) {
            is CallResult.Ok -> {
                val config = result.value
                configured = config["configured"]?.let {
                    (it as? JsonPrimitive)?.contentOrNull == "true"
                }
                baseUrl = (config["base_url"] as? JsonPrimitive)?.contentOrNull ?: ""
                keySet = (config["consumer_key_set"] as? JsonPrimitive)?.contentOrNull == "true"
            }
            is CallResult.Error -> firstError = firstError ?: result.messageFa
            is CallResult.ApprovalRequired -> Unit
        }

        when (val result = client.call(
            tool = "store.products.list",
            input = buildJsonObject {
                put("page", 1)
                put("per_page", 100)
            },
            serializer = JsonElement.serializer(),
            plugin = id,
        )) {
            is CallResult.Ok -> productCount = result.value.itemArray()?.size?.toLong() ?: 0L
            is CallResult.Error -> firstError = firstError ?: result.messageFa
            is CallResult.ApprovalRequired -> Unit
        }

        when (val result = client.call(
            tool = "store.orders.list",
            input = buildJsonObject {
                put("page", 1)
                put("per_page", 100)
                put("status", "completed")
            },
            serializer = JsonElement.serializer(),
            plugin = id,
        )) {
            is CallResult.Ok -> {
                val orders = result.value.itemArray()
                orderCount = orders?.size?.toLong() ?: 0L
                // WooCommerce stamps `date_created` in the store's local
                // time as `2026-12-20T09:30:00`, so the date prefix is
                // enough to recognise today's orders.
                val todayPrefix = LocalDate.now().toString()
                var today = 0.0
                var total = 0.0
                orders?.forEach { element ->
                    val order = element as? JsonObject ?: return@forEach
                    val amount = (order["total"] as? JsonPrimitive)
                        ?.contentOrNull?.toDoubleOrNull() ?: return@forEach
                    total += amount
                    val created = (order["date_created"] as? JsonPrimitive)?.contentOrNull
                    if (created != null && created.startsWith(todayPrefix)) today += amount
                }
                todaySales = today
                totalRevenue = total
            }
            is CallResult.Error -> firstError = firstError ?: result.messageFa
            is CallResult.ApprovalRequired -> Unit
        }

        errorFa = firstError
        hasData = true
        loading = false
    }

    LaunchedEffect(Unit) { loadReports() }

    fun refresh() {
        scope.launch { loadReports() }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        Text(
            "گزارش فروشگاه",
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.ExtraBold,
            color = ShopPrimaryDark,
            modifier = Modifier.padding(top = 4.dp),
        )

        if (loading && !hasData) {
            Text(
                "در حال خواندن گزارش‌ها…",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )
            return@Column
        }

        SectionRow(title = "آمار کلی", modifier = Modifier.padding(top = 14.dp))

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            KpiCard(
                label = "تعداد محصولات",
                value = faNumber(productCount),
                accent = ShopAmber,
                modifier = Modifier.weight(1f),
            )
            KpiCard(
                label = "تعداد سفارشات",
                value = faNumber(orderCount),
                accent = ShopAmber,
                modifier = Modifier.weight(1f),
            )
        }
        Row(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            modifier = Modifier.padding(top = 8.dp),
        ) {
            KpiCard(
                label = "فروش امروز",
                value = faNumber(kotlin.math.round(todaySales).toLong()),
                accent = ShopSuccess,
                modifier = Modifier.weight(1f),
            )
            KpiCard(
                label = "درآمد کل",
                value = faNumber(kotlin.math.round(totalRevenue).toLong()),
                accent = ShopSuccess,
                modifier = Modifier.weight(1f),
            )
        }

        Note(
            text = "📊 اعداد از نخستین صفحهٔ محصولات و سفارش‌های «تکمیل‌شده» جمع می‌شوند؛ فروش امروز بر اساس تاریخ ایجاد سفارش است.",
            modifier = Modifier.padding(top = 10.dp),
        )

        SectionRow(
            title = "وضعیت اتصال",
            modifier = Modifier.padding(top = 16.dp),
            action = {
                PillBadge(
                    text = when (configured) {
                        true -> "متصل"
                        false -> "پیکربندی‌نشده"
                        null -> "نامشخص"
                    },
                    tone = when (configured) {
                        true -> PillTone.On
                        false -> PillTone.Amber
                        null -> PillTone.Off
                    },
                )
            },
        )
        KvRow(label = "آدرس سایت", value = baseUrl.ifBlank { "—" })
        KvRow(label = "کلید API", value = if (keySet) "تنظیم‌شده" else "تنظیم‌نشده")
        KvRow(label = "نسخهٔ API", value = "wc/v3")

        errorFa?.let { message ->
            Text(
                message,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )
        }

        PrimaryButton(
            text = if (loading) "در حال به‌روزرسانی…" else "به‌روزرسانی",
            modifier = Modifier.padding(top = 14.dp),
            enabled = !loading && storeId != null,
            onClick = { refresh() },
        )

        Note(
            text = "🔐 همهٔ این درخواست‌ها فقط‌خواندنی هستند؛ هیچ تغییری در محصولات یا سفارش‌ها ایجاد نمی‌شود.",
            modifier = Modifier.padding(top = 10.dp),
        )
    }
}

/**
 * One KPI tile: the big number, its label under it, and a small accent
 * bar in the tile's tone — green for money in, amber for plain counts.
 */
@Composable
private fun KpiCard(
    label: String,
    value: String,
    accent: Color,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(12.dp),
        color = ShopCard,
        border = BorderStroke(1.dp, ShopLine),
    ) {
        Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 12.dp)) {
            Box(
                modifier = Modifier
                    .size(width = 26.dp, height = 4.dp)
                    .clip(RoundedCornerShape(50))
                    .background(accent),
            )
            Spacer(modifier = Modifier.height(8.dp))
            Text(
                value,
                fontSize = 19.sp,
                fontWeight = FontWeight.ExtraBold,
                color = accent,
            )
            Spacer(modifier = Modifier.height(2.dp))
            Text(
                label,
                fontSize = 10.5.sp,
                color = ShopMuted,
            )
        }
    }
}

/** Group an integer with Persian digits and a thousands separator. */
private fun faNumber(value: Long): String {
    val digits = "۰۱۲۳۴۵۶۷۸۹"
    val negative = value < 0
    val raw = kotlin.math.abs(value).toString()
    val grouped = StringBuilder()
    for (i in raw.indices) {
        if (i > 0 && (raw.length - i) % 3 == 0) grouped.append('٬')
        grouped.append(digits[raw[i] - '0'])
    }
    return (if (negative) "−" else "") + grouped
}

/**
 * The tool result as the list it holds: the bridge answers with a plain
 * JSON array, but a wrapper object (`{products: [...]}`) is accepted too
 * so a shape change shows an empty number rather than a crash.
 */
private fun JsonElement.itemArray(): JsonArray? = when (this) {
    is JsonArray -> this
    is JsonObject -> values.filterIsInstance<JsonArray>().firstOrNull()
    else -> null
}
