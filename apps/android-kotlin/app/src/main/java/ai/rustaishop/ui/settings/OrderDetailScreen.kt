package ai.rustaishop.ui.settings

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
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
import ai.rustaishop.core.ApprovalRequest
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.LenientLongSerializer
import ai.rustaishop.core.StringOrNumberSerializer
import ai.rustaishop.ui.shop.currencyLabel
import ai.rustaishop.ui.shop.formatFaNumber
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Reads one order from `store.orders.get` and renders a full-page detail view.
 *
 * The old dialog that lived in [StoreOrdersScreen] is replaced by this page.
 * Status changes go through the mandatory two-step approval gate
 * (CallResult.ApprovalRequired → client.confirmApproved → onOrderUpdated()).
 *
 * Wire-field names mirror WooCommerce REST shapes; unknown keys are silently
 * ignored (ignoreUnknownKeys = true on the ApiClient json parser) and every
 * field has a default so a missing key never breaks decoding.
 */
@Serializable
data class OrderAddress(
    val first_name: String = "",
    val last_name: String = "",
    val email: String = "",
    val phone: String = "",
    val company: String = "",
    val address_1: String = "",
    val address_2: String = "",
    val city: String = "",
    val state: String = "",
    val postcode: String = "",
    val country: String = "",
)

@Serializable
data class LineItem(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    val name: String = "",
    @Serializable(with = LenientLongSerializer::class) val quantity: Long = 0,
    @Serializable(with = StringOrNumberSerializer::class) val total: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val price: String = "",
    val sku: String = "",
    @Serializable(with = LenientLongSerializer::class) val product_id: Long = 0,
)

@Serializable
data class CouponLine(
    val code: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val discount: String = "",
)

@Serializable
data class OrderDetail(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    @Serializable(with = StringOrNumberSerializer::class) val number: String = "",
    val status: String = "",
    val currency: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val total: String = "",
    val payment_method: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val payment_method_title: String = "",
    val customer_note: String = "",
    val billing: OrderAddress = OrderAddress(),
    val shipping: OrderAddress = OrderAddress(),
    val line_items: List<LineItem> = emptyList(),
    val coupon_lines: List<CouponLine> = emptyList(),
    val refunds: List<JsonElement> = emptyList(),
    val date_created: String = "",
)

/** Map of Persian labels for the 7 WooCommerce statuses used in the UI. */
private val DETAIL_STATUS_CHOICES: List<Pair<String, String>> = listOf(
    "pending" to "در انتظار",
    "processing" to "در حال پردازش",
    "on-hold" to "در تعلیق",
    "completed" to "تکمیل‌شده",
    "cancelled" to "لغو شده",
    "refunded" to "بازپرداخت‌شده",
    "failed" to "ناموفق",
)

/**
 * Full-page order detail composable.
 *
 * [client] — the API client; [orderId] — the order identifier;
 * [onBack] — called when the user dismisses the page;
 * [onOrderUpdated] — called after a successful status change.
 */
@Composable
fun OrderDetailScreen(
    client: ApiClient,
    orderId: Long,
    onBack: () -> Unit,
    onOrderUpdated: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var changing by remember { mutableStateOf(false) }
    var dialogErrorFa by remember { mutableStateOf<String?>(null) }
    var storeId by remember { mutableStateOf<String?>(null) }
    var order by remember { mutableStateOf<OrderDetail?>(null) }

    var confirmStatus by remember { mutableStateOf<Pair<String, String>?>(null) }
    var pendingApproval by remember { mutableStateOf<ApprovalRequest?>(null) }

    /** Load the order once from the bridge. */
    fun refresh() {
        val id = storeId ?: return
        scope.launch {
            loading = true
            errorFa = null
            when (val result = client.call(
                tool = "store.orders.get",
                input = buildJsonObject { put("id", orderId) },
                serializer = OrderDetail.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    order = result.value
                    loading = false
                }
                is CallResult.Error -> {
                    errorFa = result.messageFa
                    loading = false
                }
                is CallResult.ApprovalRequired -> loading = false
            }
        }
    }

    /** Change the order status — mint an approval token then confirm it. */
    fun changeStatus(code: String) {
        val id = storeId ?: return
        scope.launch {
            when (val result = client.call(
                tool = "store.orders.update",
                input = buildJsonObject {
                    put("id", order?.id ?: orderId)
                    put("status", code)
                },
                serializer = OrderDetail.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    order = result.value
                    noticeFa = "وضعیت سفارش به‌روز شد."
                    loading = false
                    onOrderUpdated()
                }
                is CallResult.Error -> {
                    errorFa = result.messageFa
                    loading = false
                }
                is CallResult.ApprovalRequired -> {
                    changing = false
                    pendingApproval = result.request
                }
            }
        }
    }

    /** Confirm the minted approval token. */
    fun confirmChange() {
        val pending = pendingApproval ?: return
        scope.launch {
            when (val result = client.confirmApproved(pending, OrderDetail.serializer())) {
                is CallResult.Ok -> {
                    order = result.value
                    noticeFa = "وضعیت سفارش به‌روز شد."
                    loading = false
                    onOrderUpdated()
                }
                is CallResult.Error -> {
                    errorFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> {
                    changing = false
                    dialogErrorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید."
                }
            }
        }
    }

    /** Resolve the store plugin id once and load the order. */
    LaunchedEffect(Unit) {
        when (val result = client.plugins()) {
            is CallResult.Ok -> {
                storeId = result.value.plugins.firstOrNull { "store" in it.roles }?.id
                refresh()
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
        }
    }

    /** Build the Persian label for a status code. */
    fun statusLabel(code: String): String = when (code.lowercase()) {
        "pending" -> "در انتظار"
        "processing" -> "در حال پردازش"
        "on-hold" -> "در تعلیق"
        "completed" -> "تکمیل‌شده"
        "cancelled" -> "لغو شده"
        "refunded" -> "بازپرداخت‌شده"
        "failed" -> "ناموفق"
        else -> code.ifBlank { "نامشخص" }
    }

    /** Quick formatter for the order total (tens of thousands separator). */
    fun totalLabel(): String {
        val o = order ?: return "—"
        if (o.total.isBlank()) return "—"
        val n = o.total.toDoubleOrNull()?.toLong()
        val cur = currencyLabel(o.currency ?: "")
        return if (n != null) "${formatFaNumber(n)} $cur".trim() else "${o.total} $cur".trim()
    }

    /** Render a single line-item row (re‑used from [StoreOrdersScreen.OrderItemRow]). */
    @Composable
    fun renderLineItem(item: LineItem) = OrderItemRow(
        name = item.name,
        quantity = item.quantity,
        total = item.total,
    )

    /** Helper: city + postcode + country condensed. */
    fun shippingDesc(a: OrderAddress): String {
        val parts = listOf(a.city, a.postcode, a.country).filter { it.isNotBlank() }
        return parts.joinToString(" · ")
    }

    /** Combined billing name. */
    fun billingName(b: OrderAddress): String {
        val n = listOf(b.first_name, b.last_name).filter { it.isNotBlank() }.joinToString(" ")
        return n.ifBlank { "مشتری" }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        // ── header: title + status pill ──
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "سفارش #${(order?.number ?: "").ifBlank { orderId.toString() }}",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.ExtraBold,
                color = ShopPrimaryDark,
            )
            val statusCode = order?.status.orEmpty()
            PillBadge(
                text = statusLabel(statusCode),
                tone = when {
                    statusCode == "completed" -> PillTone.On
                    statusCode in setOf("pending", "processing", "on-hold") -> PillTone.Amber
                    else -> PillTone.Off
                },
            )
        }

        // ── compact summary ──
        SectionRow(title = "خلاصه") {
            KvRow(label = "مبلغ کل", value = totalLabel())
            KvRow(label = "تاریخ ثبت", value = order?.date_created?.take(16)?.replace('T', ' ') ?: "—")
            KvRow(label = "تعداد اقلام", value = "${order?.line_items?.size ?: 0} قلم")
        }

        SectionRow(title = "وضعیت") {
            // Persian status-change buttons (same 7 statuses as the list screen).
            DETAIL_STATUS_CHOICES.forEach { (code, labelFa) ->
                val current = code == (order?.status ?: "")
                OutlinedButton(
                    onClick = { if (!current) confirmStatus = code to labelFa },
                    enabled = !current && !changing,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(12.dp),
                ) {
                    Text(if (current) "$labelFa (فعلی)" else labelFa)
                }
            }
        }

        SectionRow(title = "اقلام سفارش") {
            val items = order?.line_items.orEmpty()
            if (items.isEmpty()) {
                Text(
                    "اقلامی برای این سفارش گزارش نشده است.",
                    style = MaterialTheme.typography.bodySmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 4.dp),
                )
            } else {
                items.forEach { item ->
                    renderLineItem(item)
                }
            }
        }

        SectionRow(title = "پرداخت") {
            KvRow(label = "روش پرداخت", value = order?.payment_method_title ?: order?.payment_method ?: "—")
            if (order?.payment_method_title?.isNotBlank() != true && order?.payment_method?.isNotBlank() == true) {
                KvRow(label = "شماره تراکنش", value = order?.payment_method.orEmpty())
            }
        }

        SectionRow(title = "صورتحساب") {
            KvRow(label = "نام و نام خانوادگی", value = billingName(order?.billing ?: OrderAddress()))
            KvRow(label = "تلفن", value = order?.billing?.phone ?: "—")
            KvRow(label = "ایمیل", value = order?.billing?.email ?: "—")
            KvRow(label = "آدرس", value = shippingDesc(order?.billing ?: OrderAddress()))
        }

        SectionRow(title = "ارسال") {
            val shipDesc = shippingDesc(order?.shipping ?: OrderAddress())
            if (shipDesc.isNotBlank()) {
                KvRow(label = "آدرس ارسال", value = shipDesc)
            } else {
                Text(
                    "آدرس ارسالی برای این سفارش ثبت نشده است.",
                    style = MaterialTheme.typography.bodySmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 4.dp),
                )
            }
        }

        SectionRow(title = "یادداشت مشتری") {
            if (order?.customer_note?.isNotBlank() == true) {
                Text(
                    order?.customer_note.orEmpty(),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurface,
                    modifier = Modifier.padding(top = 4.dp),
                )
            } else {
                Text(
                    "—",
                    style = MaterialTheme.typography.bodySmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 4.dp),
                )
            }
        }

        // ── کد تخفیف اگر بود ──
        val coupons = order?.coupon_lines.orEmpty()
        if (coupons.isNotEmpty()) {
            SectionRow(title = "کد تخفیف") {
                coupons.forEach { coupon ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            "کد: ${coupon.code}",
                            style = MaterialTheme.typography.bodySmall,
                            fontWeight = FontWeight.Bold,
                            modifier = Modifier.weight(1f),
                        )
                        Text(
                            "${coupon.discount} تومان",
                            style = MaterialTheme.typography.bodySmall,
                            fontWeight = FontWeight.ExtraBold,
                            color = ShopPrimaryDark,
                        )
                    }
                }
            }
        }

        // ── دیالوگ تأیید تغییر وضعیت ──
        val pendingConfirm = confirmStatus
        if (pendingConfirm != null) {
            val (code, labelFa) = pendingConfirm
            AlertDialog(
                onDismissRequest = { if (!changing) confirmStatus = null },
                title = { Text("تغيير وضعیت سفارش") },
                text = {
                    Column {
                        Text(
                            "سفارش #${order?.number ?: orderId} به وضعیت «$labelFa» تغییر کند؟",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            "پس از affirmed، این تغییر مستقیماً روی فروشگاه اعمال می‌شود.",
                            style = MaterialTheme.typography.labelSmall,
                            color = ShopMuted,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                    }
                },
                confirmButton = {
                    TextButton(
                        onClick = {
                            confirmStatus = null
                            changeStatus(code)
                        },
                        enabled = !changing,
                    ) { Text("ادامه", fontWeight = FontWeight.ExtraBold) }
                },
                dismissButton = {
                    TextButton(
                        onClick = { if (!changing) confirmStatus = null },
                        enabled = !changing,
                    ) { Text("انصراف") }
                },
            )
        }

        // ── دیالوگ تأیید عملیات نوشتاری ──
        val pending = pendingApproval
        if (pending != null) {
            AlertDialog(
                onDismissRequest = { if (!changing) pendingApproval = null },
                title = { Text("تأیید عملیات نوشتاری") },
                text = {
                    Column {
                        Text(
                            "وضعیت سفارش #${order?.number ?: orderId} در فروشگاه ووکامرس تغییر می‌کند.",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            "پس از affirmed، این تغییر مستقیماً روی فروشگاه اعمال می‌شود.",
                            style = MaterialTheme.typography.labelSmall,
                            color = ShopMuted,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                    }
                },
                confirmButton = {
                    TextButton(onClick = { confirmChange() }, enabled = !changing) {
                        if (changing) {
                            CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                        } else {
                            Text("تأیید و اعمال", fontWeight = FontWeight.ExtraBold)
                        }
                    }
                },
                dismissButton = {
                    TextButton(
                        onClick = { if (!changing) pendingApproval = null },
                        enabled = !changing,
                    ) { Text("انصراف") }
                },
            )
        }

        // ── دکمه بروزرسانی ──
        PrimaryButton(
            text = if (loading) "در حال بروزرسانی…" else "بروزرسانی",
            modifier = Modifier.padding(top = 8.dp),
            enabled = !loading && storeId != null,
            onClick = { refresh() },
        )

        // ── اخطارها ──
        errorFa?.let { msg ->
            Text(
                msg,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )
        }
        noticeFa?.let { msg ->
            Text(
                msg,
                style = MaterialTheme.typography.bodySmall,
                color = ShopPrimaryDark,
                modifier = Modifier.padding(top = 8.dp),
            )
        }
    }
}

/** `› بازگشت` — the back affordance every sub-page opens with. */
/* already defined in SettingsBits.kt as internal */