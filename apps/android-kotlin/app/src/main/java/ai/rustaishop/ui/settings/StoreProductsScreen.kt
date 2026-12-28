package ai.rustaishop.ui.settings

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
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Inventory2
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.ApprovalRequest
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.Product
import ai.rustaishop.ui.shop.priceLabelOf
import ai.rustaishop.ui.shop.stockLabelOf
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The products sub-page of the shop settings: `store.products.list` with a
 * search box, page-by-page navigation and one card per product.
 *
 * Reads are plain calls pinned to the store plugin (the id is resolved from
 * `client.plugins()` the same way [StoreSettingsScreen] does, so renaming the
 * bundle cannot silently detach this page). Opening a card re-reads the row
 * through `store.products.get`; saving goes through `store.products.update`,
 * which is a write — the server mints an approval and the dialog shows the
 * confirm step before anything is sent a second time.
 *
 * The list response carries no total, so "صفحهٔ بعد" is offered whenever a
 * full page comes back — the honest limit of what the bridge reports.
 */
@Composable
fun StoreProductsScreen(
    client: ApiClient,
    onBack: () -> Unit,
    /** Opens the full-page product editor for a new product. */
    onAddProduct: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var storeId by remember { mutableStateOf<String?>(null) }

    var products by remember { mutableStateOf<List<Product>>(emptyList()) }
    var page by remember { mutableStateOf(1) }
    var hasMore by remember { mutableStateOf(false) }
    var query by remember { mutableStateOf("") }
    var appliedQuery by remember { mutableStateOf("") }

    // Detail / edit dialog state.
    var selected by remember { mutableStateOf<Product?>(null) }
    var detailLoading by remember { mutableStateOf(false) }
    var draftName by remember { mutableStateOf("") }
    var draftPrice by remember { mutableStateOf("") }
    var draftStock by remember { mutableStateOf("") }
    var draftStatus by remember { mutableStateOf("publish") }
    var draftDirty by remember { mutableStateOf(false) }
    var saving by remember { mutableStateOf(false) }
    var dialogErrorFa by remember { mutableStateOf<String?>(null) }
    var pendingApproval by remember { mutableStateOf<ApprovalRequest?>(null) }

    val perPage = 20

    fun loadPage(target: Int, search: String) {
        val id = storeId ?: return
        scope.launch {
            loading = true
            errorFa = null
            when (val result = client.call(
                tool = "store.products.list",
                input = buildJsonObject {
                    put("page", target)
                    put("per_page", perPage)
                    if (search.isNotBlank()) put("search", search.trim())
                },
                serializer = ListSerializer(Product.serializer()),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    products = result.value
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

    fun applyDraft(product: Product) {
        draftName = product.name
        draftPrice = product.sale_price.ifBlank { product.regular_price }.ifBlank { product.price }
        draftStock = product.stock_quantity.toString()
        draftStatus = product.status.ifBlank { "publish" }
        draftDirty = false
    }

    fun openProduct(product: Product) {
        selected = product
        applyDraft(product)
        dialogErrorFa = null
        pendingApproval = null
        val id = storeId ?: return
        // Fresh detail: the list row is a subset, and the dialog is the place
        // to notice a price that changed since the page was loaded.
        detailLoading = true
        scope.launch {
            when (val result = client.call(
                tool = "store.products.get",
                input = buildJsonObject { put("id", product.id) },
                serializer = Product.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    val fresh = result.value
                    if (selected?.id == fresh.id) {
                        selected = fresh
                        // Never clobber what the user already typed.
                        if (!draftDirty) applyDraft(fresh)
                    }
                    detailLoading = false
                }
                is CallResult.Error -> detailLoading = false
                is CallResult.ApprovalRequired -> detailLoading = false
            }
        }
    }

    fun saveProduct() {
        val id = storeId ?: return
        val product = selected ?: return
        scope.launch {
            saving = true
            dialogErrorFa = null
            if (draftName.isBlank()) {
                saving = false
                dialogErrorFa = "نام محصول را وارد کنید."
                return@launch
            }
            val input = buildJsonObject {
                put("id", product.id)
                put("name", draftName.trim())
                put("regular_price", draftPrice.trim())
                put("status", draftStatus)
                draftStock.toLongOrNull()?.let { put("stock_quantity", it) }
            }
            when (val result = client.call(
                tool = "store.products.update",
                input = input,
                serializer = Product.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    saving = false
                    selected = null
                    noticeFa = "محصول ذخیره شد."
                    loadPage(page, appliedQuery)
                }
                is CallResult.Error -> {
                    saving = false
                    dialogErrorFa = result.messageFa
                }
                // Writes mint a token instead of running: the confirm step
                // below executes exactly that input once.
                is CallResult.ApprovalRequired -> {
                    saving = false
                    pendingApproval = result.request
                }
            }
        }
    }

    fun confirmSave() {
        val pending = pendingApproval ?: return
        scope.launch {
            saving = true
            pendingApproval = null
            when (val result = client.confirmApproved(pending, Product.serializer())) {
                is CallResult.Ok -> {
                    saving = false
                    selected = null
                    noticeFa = "محصول ذخیره شد."
                    loadPage(page, appliedQuery)
                }
                is CallResult.Error -> {
                    saving = false
                    dialogErrorFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> {
                    saving = false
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
            loadPage(1, "")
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
            title = "محصولات فروشگاه",
            modifier = Modifier.padding(top = 4.dp),
        ) {
            Text(
                if (loading) "در حال بارگذاری…" else "${products.size} محصول",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                placeholder = { Text("جستجوی محصول…") },
                leadingIcon = { Icon(Icons.Filled.Search, contentDescription = "جستجو") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = {
                    appliedQuery = query
                    loadPage(1, query)
                }),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedButton(
                onClick = {
                    appliedQuery = query
                    loadPage(1, query)
                },
                enabled = !loading && storeId != null,
                shape = RoundedCornerShape(12.dp),
                modifier = Modifier.padding(top = 2.dp),
            ) {
                Text("جستجو", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
            }
        }

        PrimaryButton(
            text = if (loading) "در حال بروزرسانی…" else "بروزرسانی",
            modifier = Modifier.padding(top = 8.dp),
            enabled = !loading && storeId != null,
            onClick = { loadPage(page, appliedQuery) },
        )

        PrimaryButton(
            text = "＋ افزودن محصول",
            modifier = Modifier.padding(top = 8.dp),
            onClick = onAddProduct,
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
            loading && products.isEmpty() -> Box(
                Modifier.fillMaxWidth().padding(vertical = 24.dp),
                contentAlignment = Alignment.Center,
            ) { CircularProgressIndicator() }

            products.isEmpty() -> Text(
                if (errorFa == null) "محصولی یافت نشد." else "برای دیدن محصولات، خطای بالا را برطرف کنید.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 12.dp),
            )

            else -> Column(
                Modifier.padding(top = 10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                products.forEach { product ->
                    ProductCard(
                        product = product,
                        onClick = { openProduct(product) },
                    )
                }
            }
        }

        if (loading && products.isNotEmpty()) {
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

        if (products.isNotEmpty()) {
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
                        onClick = { loadPage(page - 1, appliedQuery) },
                        enabled = !loading,
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("صفحهٔ قبل", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
                    }
                }
                if (hasMore) {
                    OutlinedButton(
                        onClick = { loadPage(page + 1, appliedQuery) },
                        enabled = !loading,
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("صفحهٔ بعد", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
                    }
                }
            }
            if (!hasMore && page == 1 && appliedQuery.isBlank()) {
                Text(
                    "همهٔ محصولات این صفحه نمایش داده شد.",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                    modifier = Modifier.padding(top = 6.dp),
                )
            }
        }

        Note(
            text = "ذخیرهٔ تغییرات عملیات نوشتاری است؛ پس از زدن «ذخیره»، کارت تأیید نمایش داده می‌شود و فقط پس از تأیید، فروشگاه به‌روز می‌شود.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }

    // ---------------------------------------------------------- detail / edit

    val product = selected
    if (product != null) {
        AlertDialog(
            onDismissRequest = {
                if (!saving) {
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
                        "ویرایش محصول",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.ExtraBold,
                    )
                    if (detailLoading) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    } else {
                        PillBadge(
                            text = productStatusFa(product.status),
                            tone = statusToneOf(product.status),
                        )
                    }
                }
            },
            text = {
                Column(
                    Modifier.fillMaxWidth().verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    KvRow(label = "شناسه", value = product.id.toString())
                    KvRow(label = "SKU", value = product.sku.ifBlank { "—" })
                    KvRow(label = "نوع", value = product.type.ifBlank { "—" })

                    OutlinedTextField(
                        value = draftName,
                        onValueChange = {
                            draftName = it
                            draftDirty = true
                        },
                        label = { Text("نام محصول") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                        shape = RoundedCornerShape(12.dp),
                    )
                    OutlinedTextField(
                        value = draftPrice,
                        onValueChange = {
                            draftPrice = it
                            draftDirty = true
                        },
                        label = { Text("قیمت (تومان)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )
                    OutlinedTextField(
                        value = draftStock,
                        onValueChange = {
                            draftStock = it
                            draftDirty = true
                        },
                        label = { Text("موجودی انبار") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )

                    Text(
                        "وضعیت انتشار",
                        style = MaterialTheme.typography.labelMedium,
                        color = ShopMuted,
                        modifier = Modifier.padding(top = 4.dp),
                    )
                    // Statuses outside this list keep their stored value until
                    // one of the three is tapped — the picker never invents a
                    // status the store did not report.
                    val statusOptions = listOf(
                        "publish" to "منتشرشده",
                        "draft" to "پیش‌نویس",
                        "pending" to "در انتظار",
                    )
                    Seg(
                        options = statusOptions.map { it.second },
                        selectedIndex = statusOptions
                            .indexOfFirst { it.first == draftStatus }
                            .coerceAtLeast(0),
                        onSelect = {
                            draftStatus = statusOptions[it].first
                            draftDirty = true
                        },
                        modifier = Modifier.fillMaxWidth(),
                    )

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
                TextButton(onClick = { saveProduct() }, enabled = !saving && !detailLoading) {
                    if (saving) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    } else {
                        Text("ذخیره", fontWeight = FontWeight.ExtraBold)
                    }
                }
            },
            dismissButton = {
                TextButton(
                    onClick = {
                        if (!saving) {
                            selected = null
                            pendingApproval = null
                        }
                    },
                ) { Text("انصراف") }
            },
        )
    }

    // The write itself only runs after this second, explicit confirmation.
    val pending = pendingApproval
    if (pending != null) {
        AlertDialog(
            onDismissRequest = { if (!saving) pendingApproval = null },
            title = { Text("تأیید عملیات نوشتاری") },
            text = {
                Column {
                    Text(
                        "ذخیرهٔ محصول «$draftName» در فروشگاه ووکامرس ثبت می‌شود.",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        "قیمت: ${draftPrice.ifBlank { "—" }} تومان · موجودی: ${draftStock.ifBlank { "—" }}",
                        style = MaterialTheme.typography.bodySmall,
                        color = ShopMuted,
                        modifier = Modifier.padding(top = 6.dp),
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
                TextButton(onClick = { confirmSave() }, enabled = !saving) {
                    if (saving) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    } else {
                        Text("تأیید و ذخیره", fontWeight = FontWeight.ExtraBold)
                    }
                }
            },
            dismissButton = {
                TextButton(
                    onClick = { if (!saving) pendingApproval = null },
                    enabled = !saving,
                ) { Text("انصراف") }
            },
        )
    }
}

// ---------------------------------------------------------------- pieces

/** One product row of the list: name, price, stock and the status pill. */
@Composable
private fun ProductCard(product: Product, onClick: () -> Unit) {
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
            Icon(Icons.Filled.Inventory2, contentDescription = null, tint = ShopPrimary)
        }
        Column(Modifier.weight(1f).padding(start = 10.dp)) {
            Text(
                product.name.ifBlank { "بدون نام" },
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Bold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                priceLabelOf(product),
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.ExtraBold,
                color = ShopPrimary,
            )
            Text(
                stockLabelOf(product),
                style = MaterialTheme.typography.bodySmall,
                color = if (product.stock_quantity <= 0L || product.stock_status == "outofstock") {
                    MaterialTheme.colorScheme.error
                } else {
                    ShopMuted
                },
                modifier = Modifier.padding(top = 1.dp),
            )
        }
        Column(
            horizontalAlignment = Alignment.End,
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            PillBadge(
                text = productStatusFa(product.status),
                tone = statusToneOf(product.status),
            )
            Text(
                "#${product.id}",
                fontSize = 9.5.sp,
                color = ShopMuted,
            )
        }
    }
}

/** WooCommerce status → the Persian label the pill shows. */
private fun productStatusFa(status: String): String = when (status) {
    "publish" -> "منتشرشده"
    "draft" -> "پیش‌نویس"
    "pending" -> "در انتظار"
    "private" -> "خصوصی"
    "trash" -> "زباله‌دان"
    else -> status.ifBlank { "—" }
}

/** Same mapping as the pill tones used across the settings pages. */
private fun statusToneOf(status: String): PillTone = when (status) {
    "publish" -> PillTone.On
    "draft", "pending" -> PillTone.Amber
    else -> PillTone.Off
}
