package ai.rustaishop.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.ApprovalRequest
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.Product
import ai.rustaishop.ui.theme.ShopAmber
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopInput
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopSuccess
import kotlinx.coroutines.launch
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The «انبار» (inventory) page: read `store.products.list` page by page and
 * edit exactly two things per product — price and quantity.
 *
 * Reads are plain calls pinned to the store plugin (the id is resolved from
 * `client.plugins()` the same way [StoreProductsScreen] does, so a renamed
 * bundle fails loudly instead of calling nothing). Both writes go through
 * the host's two-step approval gate: `store.inventory.update` /
 * `store.products.update` mint a token, the confirm dialog executes that
 * input exactly once via `client.confirmApproved`.
 *
 * The stock colour encodes the level at a glance (red ≤ 0, amber 1..5,
 * blue above) and the summary strip counts the loaded page — the list
 * response carries no totals, so nothing is claimed beyond what was
 * fetched. "صفحهٔ بعد" is offered whenever a full page comes back.
 */
@Composable
fun InventoryScreen(
    client: ApiClient,
    onBack: () -> Unit,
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
    // 0 = همه، ۱ = کم‌موجود (۱..۵)، ۲ = ناموجود (≤ ۰) — purely client-side.
    var chipIndex by remember { mutableStateOf(0) }

    // Edit dialog state: only one dialog is open at a time, so a single
    // draft pair per kind is enough.
    var qtyProduct by remember { mutableStateOf<Product?>(null) }
    var qtyDraft by remember { mutableStateOf("") }
    var priceProduct by remember { mutableStateOf<Product?>(null) }
    var regDraft by remember { mutableStateOf("") }
    var saleDraft by remember { mutableStateOf("") }
    var saving by remember { mutableStateOf(false) }
    var dialogErrorFa by remember { mutableStateOf<String?>(null) }
    var pendingApproval by remember { mutableStateOf<ApprovalRequest?>(null) }

    val perPage = 30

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

    fun saveQuantity() {
        val id = storeId ?: return
        val product = qtyProduct ?: return
        scope.launch {
            saving = true
            dialogErrorFa = null
            val quantity = qtyDraft.trim().toLongOrNull()
            if (quantity == null) {
                saving = false
                dialogErrorFa = "تعداد را به‌صورت عدد صحیح وارد کنید."
                return@launch
            }
            when (val result = client.call(
                tool = "store.inventory.update",
                input = buildJsonObject {
                    put("id", product.id)
                    put("quantity", quantity)
                },
                serializer = Product.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    saving = false
                    qtyProduct = null
                    dialogErrorFa = null
                    noticeFa = "تعداد انبار به‌روز شد."
                    loadPage(page, appliedQuery)
                }
                is CallResult.Error -> {
                    saving = false
                    dialogErrorFa = result.messageFa
                }
                // The write only mints a token; confirmPending runs it once.
                is CallResult.ApprovalRequired -> {
                    saving = false
                    pendingApproval = result.request
                }
            }
        }
    }

    fun savePrice() {
        val id = storeId ?: return
        val product = priceProduct ?: return
        scope.launch {
            saving = true
            dialogErrorFa = null
            when (val result = client.call(
                tool = "store.products.update",
                input = buildJsonObject {
                    put("id", product.id)
                    put("regular_price", regDraft.trim())
                    // خالی = حذف قیمت حراجی
                    put("sale_price", saleDraft.trim())
                },
                serializer = Product.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    saving = false
                    priceProduct = null
                    dialogErrorFa = null
                    noticeFa = "قیمت محصول ذخیره شد."
                    loadPage(page, appliedQuery)
                }
                is CallResult.Error -> {
                    saving = false
                    dialogErrorFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> {
                    saving = false
                    pendingApproval = result.request
                }
            }
        }
    }

    fun confirmPending() {
        val pending = pendingApproval ?: return
        scope.launch {
            saving = true
            pendingApproval = null
            when (val result = client.confirmApproved(pending, Product.serializer())) {
                is CallResult.Ok -> {
                    saving = false
                    qtyProduct = null
                    priceProduct = null
                    dialogErrorFa = null
                    noticeFa = if (pending.tool == "store.inventory.update") {
                        "تعداد انبار به‌روز شد."
                    } else {
                        "قیمت محصول ذخیره شد."
                    }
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

    // جستجو سمت کلاینت روی نام/کد کالا، علاوه بر پارامتر `search` سرور.
    val trimmedQuery = appliedQuery.trim()
    val visible = products.filter { product ->
        val matchesQuery = trimmedQuery.isBlank() ||
            product.name.contains(trimmedQuery, ignoreCase = true) ||
            product.sku.contains(trimmedQuery, ignoreCase = true)
        val matchesChip = when (chipIndex) {
            1 -> product.stockQuantity in 1..5
            2 -> product.stockQuantity <= 0
            else -> true
        }
        matchesQuery && matchesChip
    }

    // خلاصهٔ انبار از همین صفحهٔ بارگذاری‌شده.
    val totalCount = products.size
    val outOfStockCount = products.count { it.stockQuantity <= 0 }
    val lowStockCount = products.count { it.stockQuantity in 1..5 }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(
            title = "انبار محصولات",
            modifier = Modifier.padding(top = 4.dp),
        ) {
            Text(
                if (loading) "در حال بارگذاری…" else "${products.size} قلم کالا",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        // ------------------------------------------------------------ summary
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            SummaryCard(
                label = "تعداد کل اقلام",
                value = totalCount.toString(),
                valueColor = ShopPrimaryDark,
                modifier = Modifier.weight(1f),
            )
            SummaryCard(
                label = "ناموجود",
                value = outOfStockCount.toString(),
                valueColor = MaterialTheme.colorScheme.error,
                modifier = Modifier.weight(1f),
            )
            SummaryCard(
                label = "کم‌موجود",
                value = lowStockCount.toString(),
                valueColor = ShopAmber,
                modifier = Modifier.weight(1f),
            )
        }

        // ------------------------------------------------------------ search
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                placeholder = { Text("جستجو بر اساس نام یا SKU…") },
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

        // ------------------------------------------------------- filter chips
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            val chips = listOf("همه", "کم‌موجود", "ناموجود")
            chips.forEachIndexed { index, label ->
                val selected = chipIndex == index
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .clip(RoundedCornerShape(50))
                        .background(if (selected) ShopPrimary else ShopChip)
                        .border(
                            1.dp,
                            if (selected) ShopPrimary else ShopLine,
                            RoundedCornerShape(50),
                        )
                        .clickable { chipIndex = index }
                        .padding(vertical = 7.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        label,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (selected) Color.White else ShopMuted,
                    )
                }
            }
        }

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
                "محصولی یافت نشد.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 12.dp),
            )

            visible.isEmpty() -> Text(
                "محصولی یافت نشد.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 12.dp),
            )

            else -> Column(
                Modifier.padding(top = 10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                visible.forEach { product ->
                    InventoryCard(
                        product = product,
                        onEditPrice = {
                            priceProduct = product
                            regDraft = product.regularPrice.ifBlank { product.price }
                            saleDraft = product.salePrice
                            dialogErrorFa = null
                            pendingApproval = null
                        },
                        onEditQuantity = {
                            qtyProduct = product
                            qtyDraft = product.stockQuantity.toString()
                            dialogErrorFa = null
                            pendingApproval = null
                        },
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
            text = "🔐 تغییرات انبار از گیت تأیید دو مرحله‌ای عبور می‌کند.",
            modifier = Modifier.padding(top = 14.dp, bottom = 8.dp),
        )
    }

    // -------------------------------------------------------- edit quantity

    val qtyTarget = qtyProduct
    if (qtyTarget != null) {
        AlertDialog(
            onDismissRequest = {
                if (!saving) {
                    qtyProduct = null
                    pendingApproval = null
                }
            },
            title = { Text("ویرایش تعداد", fontWeight = FontWeight.ExtraBold) },
            text = {
                Column(
                    Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    KvRow(label = "محصول", value = qtyTarget.name.ifBlank { "بدون نام" })
                    KvRow(label = "شناسه", value = qtyTarget.id.toString())
                    KvRow(
                        label = "موجودی فعلی",
                        value = qtyTarget.stockQuantity.toString(),
                    )

                    OutlinedTextField(
                        value = qtyDraft,
                        onValueChange = { qtyDraft = it },
                        label = { Text("تعداد جدید") },
                        placeholder = { Text("مثلاً: 25") },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Number,
                            imeAction = ImeAction.Done,
                        ),
                        modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                        shape = RoundedCornerShape(12.dp),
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
                TextButton(onClick = { saveQuantity() }, enabled = !saving) {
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
                            qtyProduct = null
                            pendingApproval = null
                        }
                    },
                ) { Text("انصراف") }
            },
        )
    }

    // ---------------------------------------------------------- edit price

    val priceTarget = priceProduct
    if (priceTarget != null) {
        AlertDialog(
            onDismissRequest = {
                if (!saving) {
                    priceProduct = null
                    pendingApproval = null
                }
            },
            title = { Text("ویرایش قیمت", fontWeight = FontWeight.ExtraBold) },
            text = {
                Column(
                    Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    KvRow(label = "محصول", value = priceTarget.name.ifBlank { "بدون نام" })
                    KvRow(label = "شناسه", value = priceTarget.id.toString())

                    OutlinedTextField(
                        value = regDraft,
                        onValueChange = { regDraft = it },
                        label = { Text("قیمت اصلی") },
                        placeholder = { Text("مثلاً: 990000") },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Number,
                            imeAction = ImeAction.Next,
                        ),
                        modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                        shape = RoundedCornerShape(12.dp),
                    )

                    OutlinedTextField(
                        value = saleDraft,
                        onValueChange = { saleDraft = it },
                        label = { Text("قیمت حراجی") },
                        placeholder = { Text("خالی = بدون حراج") },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Number,
                            imeAction = ImeAction.Done,
                        ),
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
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
                TextButton(onClick = { savePrice() }, enabled = !saving) {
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
                            priceProduct = null
                            pendingApproval = null
                        }
                    },
                ) { Text("انصراف") }
            },
        )
    }

    // ------------------------------------------- second step of the gate
    // The write itself only runs after this second, explicit confirmation.
    val pending = pendingApproval
    if (pending != null) {
        val isQuantity = pending.tool == "store.inventory.update"
        AlertDialog(
            onDismissRequest = { if (!saving) pendingApproval = null },
            title = { Text("تأیید عملیات نوشتاری") },
            text = {
                Column {
                    Text(
                        if (isQuantity) {
                            "تعداد موجودی «${qtyProduct?.name?.ifBlank { "بدون نام" } ?: ""}» در انبار به‌روز می‌شود."
                        } else {
                            "قیمت «${priceProduct?.name?.ifBlank { "بدون نام" } ?: ""}» در فروشگاه ووکامرس تغییر می‌کند."
                        },
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        if (isQuantity) {
                            "تعداد جدید: ${qtyDraft.ifBlank { "—" }}"
                        } else {
                            "قیمت اصلی: ${regDraft.ifBlank { "—" }} · قیمت حراجی: ${saleDraft.ifBlank { "حذف می‌شود" }}"
                        },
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
                TextButton(onClick = { confirmPending() }, enabled = !saving) {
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

/** One inventory row: name, SKU, stock level, prices and the two actions. */
@Composable
private fun InventoryCard(
    product: Product,
    onEditPrice: () -> Unit,
    onEditQuantity: () -> Unit,
) {
    val quantity = product.stockQuantity
    // سطح موجودی: قرمز زیر/برابر صفر، کهربایی ۱ تا ۵، آبی بیشتر.
    val stockColor = when {
        quantity <= 0 -> MaterialTheme.colorScheme.error
        quantity <= 5 -> ShopAmber
        else -> ShopPrimaryDark
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .clip(RoundedCornerShape(12.dp))
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .background(ShopChip, RoundedCornerShape(10.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Filled.Inventory2, contentDescription = null, tint = ShopPrimary)
            }
            Column(Modifier.weight(1f).padding(start = 8.dp)) {
                Text(
                    product.name.ifBlank { "بدون نام" },
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    "SKU: ${product.sku.ifBlank { "—" }}",
                    style = MaterialTheme.typography.labelSmall,
                    color = ShopMuted,
                )
            }
            val (pillText, pillTone) = stockPillOf(product)
            PillBadge(text = pillText, tone = pillTone)
        }

        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(
                    "موجودی انبار",
                    fontSize = 10.sp,
                    color = ShopMuted,
                )
                Text(
                    quantity.toString(),
                    fontSize = 24.sp,
                    fontWeight = FontWeight.ExtraBold,
                    color = stockColor,
                )
            }
            Column(horizontalAlignment = Alignment.End) {
                val regular = product.regularPrice.ifBlank { product.price }
                Text(
                    "قیمت: ${regular.ifBlank { "—" }}",
                    style = MaterialTheme.typography.bodySmall,
                    fontWeight = FontWeight.ExtraBold,
                    color = ShopPrimaryDark,
                )
                if (product.salePrice.isNotBlank()) {
                    Text(
                        "حراج: ${product.salePrice}",
                        style = MaterialTheme.typography.bodySmall,
                        fontWeight = FontWeight.ExtraBold,
                        color = ShopSuccess,
                    )
                }
            }
        }

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(
                onClick = onEditPrice,
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
                contentPadding = PaddingValues(vertical = 6.dp),
            ) {
                Text(
                    "ویرایش قیمت",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.ExtraBold,
                )
            }
            OutlinedButton(
                onClick = onEditQuantity,
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
                contentPadding = PaddingValues(vertical = 6.dp),
            ) {
                Text(
                    "ویرایش تعداد",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.ExtraBold,
                )
            }
        }
    }
}

/** The small «تعداد کل / ناموجود / کم‌موجود» tile above the list. */
@Composable
private fun SummaryCard(
    label: String,
    value: String,
    valueColor: Color,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .background(ShopInput, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .padding(horizontal = 6.dp, vertical = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            value,
            fontSize = 17.sp,
            fontWeight = FontWeight.ExtraBold,
            color = valueColor,
        )
        Text(
            label,
            fontSize = 9.5.sp,
            color = ShopMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(top = 2.dp),
        )
    }
}

/**
 * `stock_status` → the Persian pill. `outofstock` takes the amber tone
 * because it needs attention, `onbackorder` stays neutral; a row without a
 * reported status falls back to the quantity so the pill never lies.
 */
private fun stockPillOf(product: Product): Pair<String, PillTone> =
    when (product.stockStatus) {
        "instock" -> "موجود" to PillTone.On
        "outofstock" -> "ناموجود" to PillTone.Amber
        "onbackorder" -> "پیش‌سفارش" to PillTone.Off
        else -> if (product.stockQuantity <= 0) {
            "ناموجود" to PillTone.Amber
        } else {
            "موجود" to PillTone.On
        }
    }
