package ai.rustaishop.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.material.icons.filled.ShoppingCart
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.ApprovalRequest
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.Order
import ai.rustaishop.ui.shop.customerLabelOf
import ai.rustaishop.ui.shop.orderTotalLabel
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.put

/**
 * The orders sub-page of the shop settings: `store.orders.list` with the
 * status filter chips, page-by-page navigation and one card per order.
 *
 * Reads are plain calls pinned to the store plugin (the id is resolved from
 * `client.plugins()` the same way [StoreSettingsScreen] does, so renaming the
 * bundle cannot silently detach this page). Opening a card re-reads the row
 * through `store.orders.get`; changing the status goes through
 * `store.orders.update`, which is a write — the server mints an approval and
 * the second dialog executes exactly that input once.
 *
 * The list response carries no total, so "صفحهٔ بعد" is offered whenever a
 * full page comes back — the honest limit of what the bridge reports.
 */
@Composable
fun StoreOrdersScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var storeId by remember { mutableStateOf<String?>(null) }

    var orders by remember { mutableStateOf<List<Order>>(emptyList()) }
    var page by remember { mutableStateOf(1) }
    var hasMore by remember { mutableStateOf(false) }
    var statusFilter by remember { mutableStateOf<String?>(null) }

    // Detail dialog state.
    var selected by remember { mutableStateOf<Order?>(null) }
    var detailLoading by remember { mutableStateOf(false) }
    var changing by remember { mutableStateOf(false) }
    var dialogErrorFa by remember { mutableStateOf<String?>(null) }
    var confirmStatus by remember { mutableStateOf<Pair<String, String>?>(null) }
    var pendingApproval by remember { mutableStateOf<ApprovalRequest?>(null) }

    val perPage = 10

    fun loadPage(target: Int, status: String?) {
        val id = storeId ?: return
        scope.launch {
            loading = true
            errorFa = null
            when (val result = client.call(
                tool = "store.orders.list",
                input = buildJsonObject {
                    put("page", target)
                    put("per_page", perPage)
                    if (!status.isNullOrBlank()) put("status", status)
                },
                serializer = ListSerializer(Order.serializer()),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    orders = result.value
                    page = target
                    hasMore = result.value.size >= perPage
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

    fun openOrder(order: Order) {
        selected = order
        dialogErrorFa = null
        confirmStatus = null
        pendingApproval = null
        val id = storeId ?: return
        // Fresh detail: the list row is a subset, and the dialog is the place
        // to notice a status that changed since the page was loaded.
        detailLoading = true
        scope.launch {
            when (val result = client.call(
                tool = "store.orders.get",
                input = buildJsonObject { put("id", order.id) },
                serializer = Order.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    val fresh = result.value
                    if (selected?.id == fresh.id) selected = fresh
                    detailLoading = false
                }
                is CallResult.Error -> detailLoading = false
                is CallResult.ApprovalRequired -> detailLoading = false
            }
        }
    }

    fun changeStatus(code: String) {
        val id = storeId ?: return
        val order = selected ?: return
        scope.launch {
            changing = true
            dialogErrorFa = null
            when (val result = client.call(
                tool = "store.orders.update",
                input = buildJsonObject {
                    put("id", order.id)
                    put("status", code)
                },
                serializer = Order.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    changing = false
                    selected = result.value
                    noticeFa = "وضعیت سفارش به‌روز شد."
                    loadPage(page, statusFilter)
                }
                is CallResult.Error -> {
                    changing = false
                    dialogErrorFa = result.messageFa
                }
                // Writes mint a token instead of running: the confirm step
                // below executes exactly that input once.
                is CallResult.ApprovalRequired -> {
                    changing = false
                    pendingApproval = result.request
                }
            }
        }
    }

    fun confirmChange() {
        val pending = pendingApproval ?: return
        scope.launch {
            changing = true
            pendingApproval = null
            when (val result = client.confirmApproved(pending, Order.serializer())) {
                is CallResult.Ok -> {
                    changing = false
                    selected = result.value
                    noticeFa = "وضعیت سفارش به‌روز شد."
                    loadPage(page, statusFilter)
                }
                is CallResult.Error -> {
                    changing = false
                    dialogErrorFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> {
                    changing = false
                    dialogErrorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید."
                }
            }
        }
    }

    LaunchedEffect(Unit) {
        // Resolved from the roles the host reports, not hardcoded, so a
        // renamed bundle fails loudly here instead of calling nothing.
        val id = when (val result = client.plugins()) {
            is CallResult.Ok -> result.value.plugins.firstOrNull { "store" in it.roles }?.id
            is CallResult.Error -> {
                errorFa = result.messageFa
                null
            }
            is CallResult.ApprovalRequired -> null
        }
        storeId = id
        if (id == null) {
            if (errorFa == null) errorFa = "افزونهٔ فروشگاه بارگذاری نشده است."
            loading = false
        } else {
            loadPage(1, null)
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
            title = "سفارش‌های فروشگاه",
            modifier = Modifier.padding(top = 4.dp),
        ) {
            Text(
                if (loading) "در حال بارگذاری…" else "${orders.size} سفارش",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        // Status filter chips: همه / در انتظار / در حال پردازش / تکمیل‌شده / لغو شده.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 6.dp)
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            ORDER_FILTERS.forEach { (code, label) ->
                val on = code == statusFilter
                Box(
                    modifier = Modifier
                        .background(
                            if (on) ShopPrimary else MaterialTheme.colorScheme.surface,
                            RoundedCornerShape(50),
                        )
                        .border(1.dp, if (on) ShopPrimary else ShopLine, RoundedCornerShape(50))
                        .clip(RoundedCornerShape(50))
                        .clickable(enabled = !loading && storeId != null) {
                            if (statusFilter != code) {
                                statusFilter = code
                                loadPage(1, code)
                            }
                        }
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                ) {
                    Text(
                        label,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (on) Color.White else ShopMuted,
                    )
                }
            }
        }

        PrimaryButton(
            text = if (loading) "در حال بروزرسانی…" else "بروزرسانی",
            modifier = Modifier.padding(top = 8.dp),
            enabled = !loading && storeId != null,
            onClick = { loadPage(page, statusFilter) },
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

        when {
            loading && orders.isEmpty() -> Box(
                Modifier.fillMaxWidth().padding(vertical = 24.dp),
                contentAlignment = Alignment.Center,
            ) { CircularProgressIndicator() }

            orders.isEmpty() -> Text(
                if (errorFa == null) "سفارشی یافت نشد." else "برای دیدن سفارش‌ها، خطای بالا را برطرف کنید.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 12.dp),
            )

            else -> Column(
                Modifier.padding(top = 10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                orders.forEach { order ->
                    OrderCard(
                        order = order,
                        onClick = { openOrder(order) },
                    )
                }
            }
        }

        if (loading && orders.isNotEmpty()) {
            Row(
                Modifier.fillMaxWidth().padding(top = 10.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                Text(
                    "در حال بروزرسانی فهرست…",
                    style = MaterialTheme.typography.bodySmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(start = 8.dp),
                )
            }
        }

        if (orders.isNotEmpty()) {
            Row(
                Modifier.fillMaxWidth().padding(top = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "صفحهٔ $page",
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.Bold,
                    color = ShopPrimaryDark,
                    modifier = Modifier.weight(1f),
                )
                if (page > 1) {
                    OutlinedButton(
                        onClick = { loadPage(page - 1, statusFilter) },
                        enabled = !loading,
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("صفحهٔ قبل", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
                    }
                }
                if (hasMore) {
                    OutlinedButton(
                        onClick = { loadPage(page + 1, statusFilter) },
                        enabled = !loading,
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("صفحهٔ بعد", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
                    }
                }
            }
            if (!hasMore && page == 1) {
                Text(
                    "همهٔ سفارش‌های این صفحه نمایش داده شد.",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 6.dp),
                )
            }
        }

        Note(
            text = "تغییر وضعیت، عملیات نوشتاری است؛ پس از انتخاب وضعیت جدید، کارت تأیید نمایش داده می‌شود و فقط پس از تأیید، فروشگاه به‌روز می‌شود.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }

    // ---------------------------------------------------------- detail dialog

    val order = selected
    if (order != null) {
        AlertDialog(
            onDismissRequest = {
                if (!changing) {
                    selected = null
                    pendingApproval = null
                }
            },
            title = {
                Row(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        "سفارش #${order.number ?: order.id}",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.ExtraBold,
                    )
                    if (detailLoading) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    } else {
                        PillBadge(
                            text = orderStatusFa(order.status),
                            tone = statusToneOf(order.status),
                        )
                    }
                }
            },
            text = {
                Column(
                    Modifier.fillMaxWidth().verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    KvRow(label = "مشتری", value = customerLabelOf(order))
                    KvRow(label = "مبلغ", value = orderTotalLabel(order))
                    KvRow(label = "وضعیت", value = orderStatusFa(order.status))
                    KvRow(label = "تاریخ", value = order.date_created?.take(16)?.replace('T', ' ') ?: "—")
                    KvRow(label = "تعداد اقلام", value = "${order.line_items.size} قلم")

                    Text(
                        "اقلام سفارش",
                        style = MaterialTheme.typography.labelMedium,
                        color = ShopMuted,
                        modifier = Modifier.padding(top = 4.dp),
                    )
                    if (order.line_items.isEmpty()) {
                        Text(
                            "اقلامی برای این سفارش گزارش نشده است.",
                            style = MaterialTheme.typography.bodySmall,
                            color = ShopMuted,
                        )
                    } else {
                        order.line_items.forEach { item -> OrderItemRow(item) }
                    }

                    Text(
                        "تغییر وضعیت",
                        style = MaterialTheme.typography.labelMedium,
                        color = ShopMuted,
                        modifier = Modifier.padding(top = 6.dp),
                    )
                    Text(
                        "انتخاب وضعیت جدید، کارت تأیید را باز می‌کند؛ با تأیید شما سفارش در ووکامرس به‌روز می‌شود.",
                        style = MaterialTheme.typography.bodySmall,
                        color = ShopMuted,
                    )
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        ORDER_STATUS_CHOICES.forEach { (code, labelFa) ->
                            val current = code == order.status
                            OutlinedButton(
                                onClick = { if (!current && !changing) confirmStatus = code to labelFa },
                                enabled = !current && !changing,
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            ) {
                                Text(if (current) "$labelFa (فعلی)" else labelFa)
                            }
                        }
                    }

                    dialogErrorFa?.let { message ->
                        Text(
                            message,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error,
                        )
                    }
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        if (!changing) {
                            selected = null
                            pendingApproval = null
                        }
                    },
                ) { Text("بستن") }
            },
        )
    }

    // The status change itself only runs after this second, explicit confirmation.
    val pendingConfirm = confirmStatus
    if (pendingConfirm != null) {
        val (code, labelFa) = pendingConfirm
        AlertDialog(
            onDismissRequest = { if (!changing) confirmStatus = null },
            title = { Text("تغییر وضعیت سفارش") },
            text = {
                Column {
                    Text(
                        "سفارش #${selected?.number ?: selected?.id} به وضعیت «$labelFa» تغییر کند؟",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        "پس از تأیید، این تغییر مستقیماً روی فروشگاه اعمال می‌شود.",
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

    // Writes mint a token instead of running: this third dialog executes it.
    val pending = pendingApproval
    if (pending != null) {
        AlertDialog(
            onDismissRequest = { if (!changing) pendingApproval = null },
            title = { Text("تأیید عملیات نوشتاری") },
            text = {
                Column {
                    Text(
                        "وضعیت سفارش #${selected?.number ?: selected?.id} در فروشگاه ووکامرس تغییر می‌کند.",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        "پس از تأیید، این تغییر مستقیماً روی فروشگاه اعمال می‌شود.",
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
}

// ---------------------------------------------------------------- pieces

/** One order row of the list: number, customer, total, date and the status pill. */
@Composable
private fun OrderCard(order: Order, onClick: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(36.dp)
                .background(ShopChip, RoundedCornerShape(10.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Icon(Icons.Filled.ShoppingCart, contentDescription = null, tint = ShopPrimary)
        }
        Column(Modifier.weight(1f).padding(start = 10.dp)) {
            Text(
                "#${order.number ?: order.id}",
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Bold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                customerLabelOf(order),
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.ExtraBold,
                color = ShopPrimary,
            )
            Text(
                order.date_created?.take(16)?.replace('T', ' ') ?: "—",
                style = MaterialTheme.typography.labelSmall,
                color = ShopMuted,
                modifier = Modifier.padding(top = 1.dp),
            )
        }
        Column(
            horizontalAlignment = Alignment.End,
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            PillBadge(
                text = orderStatusFa(order.status),
                tone = statusToneOf(order.status),
            )
            Text(
                orderTotalLabel(order),
                fontSize = 9.5.sp,
                fontWeight = FontWeight.ExtraBold,
                color = ShopPrimaryDark,
            )
        }
    }
}

/** One line item of the detail dialog: name, quantity and line total. */
@Composable
private fun OrderItemRow(item: JsonElement) {
    val obj = item as? JsonObject ?: return
    fun field(key: String): String? = (obj[key] as? JsonPrimitive)?.contentOrNull
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            field("name")?.ifBlank { null } ?: "قلم ناشناخته",
            style = MaterialTheme.typography.bodySmall,
            fontWeight = FontWeight.Bold,
            modifier = Modifier.weight(1f),
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        Text(
            "×${field("quantity") ?: "1"}",
            style = MaterialTheme.typography.bodySmall,
            color = ShopMuted,
        )
        Text(
            field("total")?.takeIf { it.isNotBlank() } ?: "—",
            style = MaterialTheme.typography.bodySmall,
            fontWeight = FontWeight.ExtraBold,
            color = ShopPrimaryDark,
        )
    }
}

/** The status filter chips at the top of the list (`null` = همه). */
private val ORDER_FILTERS: List<Pair<String?, String>> = listOf(
    null to "همه",
    "pending" to "در انتظار",
    "processing" to "در حال پردازش",
    "completed" to "تکمیل‌شده",
    "cancelled" to "لغو شده",
)

/** The statuses offered in the detail dialog (subset the page filters on). */
private val ORDER_STATUS_CHOICES: List<Pair<String, String>> = listOf(
    "pending" to "در انتظار",
    "processing" to "در حال پردازش",
    "completed" to "تکمیل‌شده",
    "cancelled" to "لغو شده",
)

/** WooCommerce status → the Persian label the pill and cards show. */
private fun orderStatusFa(status: String): String = when (status.lowercase()) {
    "pending" -> "در انتظار"
    "processing" -> "در حال پردازش"
    "on-hold" -> "در تعلیق"
    "completed" -> "تکمیل‌شده"
    "cancelled" -> "لغو شده"
    "refunded" -> "بازپرداخت‌شده"
    "failed" -> "ناموفق"
    else -> status.ifBlank { "نامشخص" }
}

/** Same mapping as the pill tones used across the settings pages. */
private fun statusToneOf(status: String): PillTone = when (status.lowercase()) {
    "completed" -> PillTone.On
    "pending", "processing", "on-hold" -> PillTone.Amber
    else -> PillTone.Off
}
