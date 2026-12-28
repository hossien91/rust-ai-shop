package ai.rustaishop.ui.shop

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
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
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Dashboard
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Inventory2
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.ShoppingCart
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import ai.rustaishop.core.Category
import ai.rustaishop.core.Variation
import ai.rustaishop.ui.chat.orderStatusFa
import ai.rustaishop.ui.components.ApprovalCard
import ai.rustaishop.ui.components.KpiCard
import ai.rustaishop.ui.components.NetworkImage
import ai.rustaishop.ui.components.OrderRow
import ai.rustaishop.ui.components.ProductRow
import ai.rustaishop.ui.components.StatusBadge
import ai.rustaishop.ui.components.StatusTone
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopMuted
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive

/**
 * Shop panel (store-woo plugin). Sections per design/screens/02-shop.html:
 * داشبورد (KPI) | محصولات | سفارش‌ها | موجودی | تنظیمات.
 * The task asks for محصولات | سفارش‌ها | انبار (+ KPI on the dashboard).
 * All reads go through `POST /call`; every write mints an approval first
 * and only runs after the ApprovalCard confirm (see ShopViewModel).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ShopScreen(
    viewModel: ShopViewModel,
    onOpenSettings: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }

    LaunchedEffect(state.errorFa, state.noticeFa) {
        state.errorFa?.let { msg ->
            snackbar.showSnackbar(msg)
            viewModel.consumeError()
        }
        state.noticeFa?.let { msg ->
            snackbar.showSnackbar(msg)
            viewModel.consumeNotice()
        }
    }

    // Detail / edit take over the body; the bottom shop bar stays hidden.
    val draft = state.editingDraft
    // A variable product's combinations load once per (product, type) —
    // when the edit form opens and after تولید ترکیب‌ها re-opens it.
    LaunchedEffect(draft?.productId, draft?.type) {
        if (draft != null && draft.type == "variable" && draft.productId != null) {
            viewModel.loadVariations(draft.productId!!)
        }
    }
    when {
        draft != null -> ProductEditScreen(
            draft = draft,
            state = state,
            viewModel = viewModel,
            isLoading = state.isLoading,
            onChange = viewModel::updateDraft,
            onCancel = { viewModel.cancelEdit() },
            onSubmit = { viewModel.submitProductDraft() },
            modifier = modifier,
        )
        state.selectedProduct != null -> ProductDetailScreen(
            product = state.selectedProduct!!,
            onBack = { viewModel.closeProduct() },
            onEdit = { viewModel.startEditProduct(state.selectedProduct!!) },
            onQuickStock = { qty -> viewModel.quickUpdateInventory(state.selectedProduct!!.id, qty) },
            modifier = modifier,
        )
        state.selectedOrder != null -> OrderDetailScreen(
            order = state.selectedOrder!!,
            onBack = { viewModel.closeOrder() },
            onChangeStatus = { status -> viewModel.requestOrderStatusChange(state.selectedOrder!!.id, status) },
            modifier = modifier,
        )
        else -> Box(modifier.fillMaxSize()) {
            Column(Modifier.fillMaxSize()) {
                Box(Modifier.weight(1f).fillMaxWidth()) {
                    when (state.section) {
                        ShopSection.Dashboard -> DashboardSection(state, viewModel)
                        ShopSection.Products -> ProductsSection(state, viewModel)
                        ShopSection.Orders -> OrdersSection(state, viewModel)
                        ShopSection.Inventory -> InventorySection(state, viewModel)
                    }
                    if (state.isLoading) {
                        CircularProgressIndicator(Modifier.align(Alignment.Center))
                    }
                }
                ShopBottomBar(
                    current = state.section,
                    onSelect = { viewModel.selectSection(it) },
                    onSettings = onOpenSettings,
                )
                // Green refresh button below the 5-item bar (design 02-shop: uprefresh)
                RefreshBar(
                    onRefresh = {
                        when (state.section) {
                            ShopSection.Dashboard -> viewModel.refreshDashboard()
                            ShopSection.Products -> viewModel.refreshProducts()
                            ShopSection.Orders -> viewModel.refreshOrders()
                            ShopSection.Inventory -> viewModel.refreshProducts()
                        }
                    },
                )
            }
            SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).padding(bottom = 64.dp))
        }
    }

    state.pendingApproval?.let { pending ->
        AlertDialog(
            onDismissRequest = { viewModel.rejectPendingApproval() },
            title = { Text("تأیید عملیات نوشتاری") },
            text = {
                ApprovalCard(
                    toolName = pending.tool,
                    argumentSummary = pending.summaryFa,
                    argHash = pending.argHashShort,
                    onApprove = { viewModel.confirmPendingApproval() },
                    onReject = { viewModel.rejectPendingApproval() },
                )
            },
            confirmButton = {},
            dismissButton = {
                TextButton(onClick = { viewModel.rejectPendingApproval() }) { Text("بستن") }
            },
        )
    }
}

// ---------------------------------------------------------------- Dashboard

@Composable
private fun DashboardSection(state: ShopUiState, viewModel: ShopViewModel) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            KpiCard(
                label = "سفارش‌های اخیر",
                value = state.todayOrdersCount.toString(),
                deltaLabel = "از ${state.orders.size} سفارش بارگذاری‌شده",
                modifier = Modifier.weight(1f),
                onClick = { viewModel.selectSection(ShopSection.Orders) },
            )
            KpiCard(
                label = "محصولات فعال",
                value = state.activeProductsCount.toString(),
                deltaLabel = "از ${state.products.size} محصول",
                modifier = Modifier.weight(1f),
                onClick = { viewModel.selectSection(ShopSection.Products) },
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            KpiCard(
                label = "کم‌موجود",
                value = state.lowStockCount.toString(),
                deltaLabel = if (state.lowStockCount > 0) "نیاز به بررسی" else "وضعیت عادی",
                deltaTone = if (state.lowStockCount > 0) StatusTone.Warning else StatusTone.Neutral,
                modifier = Modifier.weight(1f),
                onClick = { viewModel.selectSection(ShopSection.Inventory) },
            )
            KpiCard(
                label = "ناموجود",
                value = state.outOfStockCount.toString(),
                deltaLabel = if (state.outOfStockCount > 0) "نیاز به تأمین" else "—",
                deltaTone = if (state.outOfStockCount > 0) StatusTone.Error else StatusTone.Neutral,
                modifier = Modifier.weight(1f),
                onClick = { viewModel.selectSection(ShopSection.Inventory) },
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("آخرین سفارش‌ها", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            TextButton(onClick = { viewModel.selectSection(ShopSection.Orders) }) { Text("مشاهده همه") }
            IconButton(onClick = { viewModel.refreshDashboard() }) {
                Icon(Icons.Filled.Refresh, contentDescription = "بازfresh")
            }
        }
        if (state.orders.isEmpty()) {
            EmptyNote(if (state.isLoading) "در حال بارگذاری…" else "سفارشی نیست یا اتصال ووکامرس تنظیم نشده است.")
        } else {
            state.orders.take(5).forEach { order ->
                OrderRow(
                    orderLabel = "#${order.number ?: order.id} — ${customerLabelOf(order)}",
                    customerLabel = customerLabelOf(order),
                    timeLabel = order.date_created?.take(16) ?: "",
                    amountLabel = orderTotalLabel(order),
                    statusLabel = orderStatusFa(order.status),
                    statusTone = toneForOrder(order.status),
                    onClick = { viewModel.openOrder(order) },
                )
            }
        }
        Text(
            "اعداد بالا از دادهٔ واقعی بارگذاری‌شده محاسبه می‌شوند؛ اگر فروشگاه تنظیم نشده باشد خالی می‌مانند.",
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

// ---------------------------------------------------------------- Products

@Composable
private fun ProductsSection(state: ShopUiState, viewModel: ShopViewModel) {
    Column(Modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        SearchField(
            value = state.productSearch,
            onValueChange = viewModel::onProductSearch,
            onSearch = { viewModel.submitProductSearch() },
            placeholder = "جستجوی محصول…",
        )
        if (state.categories.isNotEmpty()) {
            FilterChipRow(
                options = listOf<String?>(null) + state.categories.map { it.name },
                selected = state.categoryFilter,
                labelOf = { it ?: "همه دسته‌ها" },
                onSelect = { viewModel.onCategoryFilter(it) },
            )
        }
        FilterChipRow(
            options = ProductFilter.entries,
            selected = state.productFilter,
            labelOf = { it.labelFa },
            onSelect = { viewModel.onProductFilter(it) },
        )
        val filtered = state.products.filter { p ->
            val stockOk = when (state.productFilter) {
                ProductFilter.All -> true
                ProductFilter.InStock -> p.stock_quantity > 5
                ProductFilter.LowStock -> p.stock_quantity in 1..5
                ProductFilter.OutOfStock -> p.stock_quantity <= 0L || p.stock_status == "outofstock"
            }
            val catOk = state.categoryFilter == null // category membership not in list DTO; filter applies via search server-side next round
            stockOk && catOk
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (filtered.isEmpty()) {
                EmptyNote(if (state.isLoading) "در حال بارگذاری…" else "محصولی یافت نشد.")
            } else {
                filtered.forEach { p ->
                    ProductRow(
                        name = p.name,
                        sku = p.sku.ifBlank { "SKU —" },
                        // No stock count / low-stock badge in this list by
                        // design; stock lives in the انبار section.
                        stockLabel = "",
                        priceLabel = priceLabelOf(p),
                        stockTone = null,
                        onClick = { viewModel.openProduct(p) },
                    )
                }
            }
        }
        Button(onClick = { viewModel.startCreateProduct() }, modifier = Modifier.fillMaxWidth()) {
            Icon(Icons.Filled.Add, contentDescription = null)
            Text("محصول جدید", modifier = Modifier.padding(start = 6.dp))
        }
    }
}

// ---------------------------------------------------------------- Orders

@Composable
private fun OrdersSection(state: ShopUiState, viewModel: ShopViewModel) {
    Column(Modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        SearchField(
            value = state.orderSearch,
            onValueChange = viewModel::onOrderSearch,
            onSearch = { viewModel.refreshOrders() },
            placeholder = "جستجوی سفارش…",
        )
        Text("فیلتر وضعیت", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        FilterChipRow(
            options = OrderFilter.entries,
            selected = state.orderFilter,
            labelOf = { it.labelFa },
            onSelect = { viewModel.onOrderFilter(it) },
        )
        val q = state.orderSearch.trim()
        // Live filter over what is loaded; the same predicate runs on the
        // shop when the search is submitted (number / name / phone / email).
        val filtered = if (q.isBlank()) state.orders else state.orders.filter {
            customerLabelOf(it).contains(q, ignoreCase = true) ||
                (it.number ?: it.id.toString()).contains(q, ignoreCase = true) ||
                (it.billing?.phone ?: "").contains(q, ignoreCase = true) ||
                (it.billing?.email ?: "").contains(q, ignoreCase = true)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (filtered.isEmpty()) {
                EmptyNote(if (state.isLoading) "در حال بارگذاری…" else "سفارشی با این فیلتر نیست.")
            } else {
                filtered.forEach { o ->
                    OrderRow(
                        orderLabel = "#${o.number ?: o.id} — ${customerLabelOf(o)}",
                        customerLabel = customerLabelOf(o),
                        timeLabel = "۲ قلم · ${o.date_created?.take(16) ?: ""}",
                        amountLabel = orderTotalLabel(o),
                        statusLabel = orderStatusFa(o.status),
                        statusTone = toneForOrder(o.status),
                        onClick = { viewModel.openOrder(o) },
                    )
                }
            }
        }
        Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.tertiaryContainer, modifier = Modifier.fillMaxWidth()) {
            Text(
                "تغییر وضعیت سفارش عملیات نوشتاری است؛ قبل از اجرا، کارت تأیید نمایش داده می‌شود.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onTertiaryContainer,
                modifier = Modifier.padding(10.dp),
            )
        }
    }
}

// ---------------------------------------------------------------- Inventory

@Composable
private fun InventorySection(state: ShopUiState, viewModel: ShopViewModel) {
    val expandedProductId = state.expandedProductId
    val expandedVariations = state.expandedVariations
    val expandedVariationsLoading = state.expandedVariationsLoading

    Column(Modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        SearchField(
            value = state.productSearch,
            onValueChange = viewModel::onProductSearch,
            onSearch = { viewModel.submitProductSearch() },
            placeholder = "جستجوی کالا…",
        )
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("موجودی و قیمت", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            Text("${state.products.size} قلم", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (state.products.isEmpty()) {
                EmptyNote(if (state.isLoading) "در حال بارگذاری…" else "کالایی نیست.")
            } else {
                state.products.forEach { p ->
                    val isExpanded = expandedProductId == p.id
                    // Toggle on variable products; simple products open detail.
                    val onClick = if (p.type == "variable") {
                        { viewModel.toggleInventoryVariations(p) }
                    } else {
                        { viewModel.openProduct(p) }
                    }
                    InventoryRow(
                        product = p,
                        expanded = isExpanded,
                        onClick = onClick,
                        onSave = { qty, _price -> viewModel.quickUpdateInventory(p.id, qty) },
                    )
                    if (isExpanded) {
                        if (expandedVariationsLoading) {
                            Text("در حال بارگذاری ترکیب‌ها…", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        } else {
                            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(start = 16.dp)) {
                                Text(
                                    "ترکیب‌ها: ${expandedVariations.size}",
                                    style = MaterialTheme.typography.labelMedium,
                                    fontWeight = FontWeight.Bold,
                                    color = ShopPrimary,
                                )
                            }
                            expandedVariations.forEach { variation ->
                                VariationInventoryRow(
                                    variation = variation,
                                    enabled = !state.isLoading,
                                    onSave = { sku, name, price, discount, qty ->
                                        viewModel.saveInventoryVariation(p.id, variation.id, sku, name, price, discount, qty)
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
        Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.tertiaryContainer, modifier = Modifier.fillMaxWidth()) {
            Text(
                "ویرایش سریع موجودی/قیمت از لیست؛ هر ذخیره ابتدا کارت تأیید می‌گیرد.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onTertiaryContainer,
                modifier = Modifier.padding(10.dp),
            )
        }
    }
}

@Composable
private fun InventoryRow(
    product: ProductDto,
    expanded: Boolean,
    onClick: () -> Unit,
    onSave: (Int, String?) -> Unit,
) {
    var skuText by remember(product.id, product.sku) { mutableStateOf(product.sku) }
    var nameText by remember(product.id, product.name) { mutableStateOf(product.name) }
    var priceText by remember(product.id, product.regular_price) { mutableStateOf(product.regular_price) }
    var discountText by remember(product.id, product.sale_price) { mutableStateOf(product.sale_price) }
    var qtyText by remember(product.id, product.stock_quantity) { mutableStateOf(product.stock_quantity.toString()) }

    val cardColor = if (expanded) ShopChip else MaterialTheme.colorScheme.surface
    Card(
        modifier = Modifier.fillMaxWidth().clickable { onClick() },
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = cardColor),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        // LTR row: image | sku | name | price | discount | qty | save
        Column(Modifier.padding(8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                // Image placeholder (40dp)
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(ShopChip),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(Icons.Filled.Inventory2, contentDescription = null, tint = ShopPrimary, modifier = Modifier.size(16.dp))
                }
                // SKU (editable)
                OutlinedTextField(
                    value = skuText,
                    onValueChange = { skuText = it },
                    label = { Text("SKU", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Text),
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Name (editable)
                OutlinedTextField(
                    value = nameText,
                    onValueChange = { nameText = it },
                    label = { Text("نام", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Text),
                    modifier = Modifier.weight(2f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Price (editable)
                OutlinedTextField(
                    value = priceText,
                    onValueChange = { priceText = it },
                    label = { Text("قیمت", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1.5f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Discount price (editable)
                OutlinedTextField(
                    value = discountText,
                    onValueChange = { discountText = it },
                    label = { Text("تخفیف", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1.5f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Quantity (editable)
                OutlinedTextField(
                    value = qtyText,
                    onValueChange = { qtyText = it.filter { c -> c.isDigit() } },
                    label = { Text("تعداد", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Save button
                Button(
                    onClick = {
                        qtyText.toIntOrNull()?.let { qty ->
                            onSave(qty, discountText.ifBlank { null })
                        }
                    },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("ذخیره", fontSize = 10.sp)
                }
            }
        }
    }
}

// ---------------------------------------------------------------- Detail screens

@Composable
private fun ProductDetailScreen(
    product: ProductDto,
    onBack: () -> Unit,
    onEdit: () -> Unit,
    onQuickStock: (Int) -> Unit,
    modifier: Modifier = Modifier,
) {
    var stockText by remember(product.id) { mutableStateOf(product.stock_quantity.toString()) }
    Column(modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "برگرد") }
            Text("جزئیات محصول", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            IconButton(onClick = onEdit) { Icon(Icons.Filled.Edit, contentDescription = "ویرایش") }
        }
        Column(Modifier.weight(1f).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(product.name, style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold)
            KvRow("SKU", product.sku.ifBlank { "—" })
            KvRow("وضعیت", product.status.ifBlank { "—" })
            KvRow("نوع", product.type)
            KvRow("قیمت عادی", priceLabelOf(product))
            if (product.sale_price.isNotBlank()) KvRow("قیمت فروش", "${formatFaNumber(product.sale_price.toDoubleOrNull()?.toLong() ?: 0)} تومان")
            KvRow("موجودی", stockLabelOf(product))
            if (product.short_description.isNotBlank()) {
                Text("توضیح کوتاه", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(product.short_description, style = MaterialTheme.typography.bodyMedium)
            }
            if (product.description.isNotBlank()) {
                Text("توضیحات", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(product.description, style = MaterialTheme.typography.bodyMedium)
            }
            Text("ویرایش سریع موجودی", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(
                    value = stockText,
                    onValueChange = { stockText = it.filter { c -> c.isDigit() } },
                    label = { Text("موجودی جدید") },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1f),
                )
                Button(onClick = { stockText.toIntOrNull()?.let(onQuickStock) }) { Text("ذخیره موجودی") }
            }
            Text(
                "ذخیرهٔ موجودی عملیات نوشتاری است و بعد از تأیید شما در ووکامرس ثبت می‌شود.",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.tertiary,
            )
            OutlinedButton(onClick = onEdit, modifier = Modifier.fillMaxWidth()) {
                Icon(Icons.Filled.Edit, contentDescription = null)
                Text("ویرایش کامل محصول", modifier = Modifier.padding(start = 6.dp))
            }
        }
    }
}

@Composable
private fun OrderDetailScreen(
    order: OrderDto,
    onBack: () -> Unit,
    onChangeStatus: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    var confirmStatus by remember { mutableStateOf<Pair<String, String>?>(null) }
    var showInvoice by remember { mutableStateOf(false) }
    if (showInvoice) {
        InvoiceScreen(order = order, onBack = { showInvoice = false }, modifier = modifier)
    } else {
    Column(modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "برگرد") }
            Text("جزئیات سفارش #${order.number ?: order.id}", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            StatusBadge(orderStatusFa(order.status), toneForOrder(order.status))
        }
        Column(Modifier.weight(1f).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            KvRow("مشتری", customerLabelOf(order))
            KvRow("مبلغ", orderTotalLabel(order))
            KvRow("وضعیت فعلی", orderStatusFa(order.status))
            KvRow("تاریخ", order.date_created?.take(19) ?: "—")
            KvRow("اقلام", "${order.line_items.size} قلم")
            OutlinedButton(onClick = { showInvoice = true }, modifier = Modifier.fillMaxWidth()) {
                Text("📄 نمایش جزئیات (فاکتور فروش)")
            }
            Text("تغییر وضعیت", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            Text(
                "انتخاب وضعیت جدید کارت تأیید را باز می‌کند؛ با تأیید شما سفارش در ووکامرس به‌روز می‌شود.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                ORDER_STATUS_CHOICES.forEach { (code, labelFa) ->
                    val current = code == order.status
                    OutlinedButton(
                        onClick = { if (!current) confirmStatus = code to labelFa },
                        enabled = !current,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        if (current) Icon(Icons.Filled.Check, contentDescription = null)
                        Text(if (current) "$labelFa (فعلی)" else labelFa)
                    }
                }
            }
        }
    }
    } // else: detail view — the invoice branch is above
    confirmStatus?.let { (code, labelFa) ->
        AlertDialog(
            onDismissRequest = { confirmStatus = null },
            title = { Text("تغییر وضعیت سفارش") },
            text = { Text("سفارش #${order.number ?: order.id} ← وضعیت «$labelFa»؟\nبا تأیید، کارت تأیید هارنس برای اجرا نمایش داده می‌شود.") },
            confirmButton = {
                Button(onClick = { confirmStatus = null; onChangeStatus(code) }) { Text("ادامه") }
            },
            dismissButton = {
                TextButton(onClick = { confirmStatus = null }) { Text("انصراف") }
            },
        )
    }
}

@Composable
private fun ProductEditScreen(
    draft: ProductEditDraft,
    state: ShopUiState,
    viewModel: ShopViewModel,
    isLoading: Boolean,
    onChange: (ProductEditDraft) -> Unit,
    onCancel: () -> Unit,
    onSubmit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val isCreate = draft.productId == null

    val featuredLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) viewModel.uploadImage(context, uri, UploadTarget.Featured)
    }
    val galleryLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickMultipleVisualMedia(5),
    ) { uris ->
        uris.forEach { uri -> viewModel.uploadImage(context, uri, UploadTarget.Gallery) }
    }

    Column(modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onCancel) { Icon(Icons.Filled.Close, contentDescription = "بستن") }
            Text(if (isCreate) "محصول جدید" else "ویرایش محصول #${draft.productId}", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // ── نوع محصول ──
            EditSectionLabel("نوع محصول")
            ChoiceRow(
                options = listOf("simple" to "ساده", "variable" to "متغیر"),
                selected = draft.type,
                onSelect = { code ->
                    onChange(
                        draft.copy(
                            type = code,
                            // Entering variable mode seeds one empty row so
                            // the first attribute needs no extra tap.
                            attributes = if (code == "variable" && draft.attributes.isEmpty()) {
                                listOf(AttrDraft())
                            } else {
                                draft.attributes
                            },
                        ),
                    )
                },
            )

            LabeledField("نام *", draft.name, { onChange(draft.copy(name = it)) })
            LabeledField("SKU", draft.sku, { onChange(draft.copy(sku = it)) })
            LabeledField("قیمت عادی (تومان)", draft.regularPrice, { onChange(draft.copy(regularPrice = it)) }, KeyboardType.Number)
            LabeledField("قیمت فروش (تومان)", draft.salePrice, { onChange(draft.copy(salePrice = it)) }, KeyboardType.Number)

            // ── وضعیت انتشار ──
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("publish" to "منتشر", "draft" to "پیش‌نویس").forEach { (code, labelFa) ->
                    val selected = draft.status == code
                    Box(
                        Modifier.weight(1f).clip(RoundedCornerShape(10.dp))
                            .background(if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surface)
                            .border(1.dp, if (selected) MaterialTheme.colorScheme.primary else ShopLine, RoundedCornerShape(10.dp))
                            .clickable { onChange(draft.copy(status = code)) }
                            .padding(vertical = 10.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(labelFa, color = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface)
                    }
                }
            }

            // ── دسته‌بندی ──
            if (state.categories.isNotEmpty()) {
                EditSectionLabel("دسته‌بندی")
                CategoryChips(
                    categories = state.categories,
                    selectedIds = draft.categoryIds.toSet(),
                ) { id ->
                    val next = if (id in draft.categoryIds) {
                        draft.categoryIds - id
                    } else {
                        draft.categoryIds + id
                    }
                    onChange(draft.copy(categoryIds = next))
                }
            }

            // ── تصویر شاخص ──
            EditSectionLabel("تصویر محصول")
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(84.dp).clip(RoundedCornerShape(10.dp))) {
                    if (draft.image != null) {
                        NetworkImage(draft.image.second, Modifier.fillMaxSize())
                        IconButton(
                            onClick = { viewModel.removeImage(UploadTarget.Featured) },
                            modifier = Modifier.align(Alignment.TopStart).size(26.dp),
                        ) {
                            Icon(
                                Icons.Filled.Close,
                                contentDescription = "حذف تصویر",
                                tint = Color.White,
                                modifier = Modifier.size(14.dp).background(Color(0x99000000), RoundedCornerShape(50)),
                            )
                        }
                    } else {
                        Box(Modifier.fillMaxSize().background(ShopChip, RoundedCornerShape(10.dp)), contentAlignment = Alignment.Center) {
                            Icon(Icons.Filled.Add, contentDescription = null, tint = ShopPrimary)
                        }
                    }
                }
                Column(Modifier.weight(1f)) {
                    OutlinedButton(
                        onClick = { featuredLauncher.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                        enabled = !isLoading,
                    ) {
                        Text(if (draft.image == null) "انتخاب تصویر" else "تعویض تصویر")
                    }
                    Text(
                        "از گالری گوشی انتخاب می‌شود؛ بارگذاری مثل هر نوشتن دیگری با کارت تأیید انجام می‌شود.",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(top = 4.dp),
                    )
                }
            }

            // ── گالری تصاویر ──
            EditSectionLabel("گالری تصاویر")
            Row(
                Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                draft.gallery.forEachIndexed { index, (_, url) ->
                    Box(Modifier.size(64.dp).clip(RoundedCornerShape(8.dp))) {
                        NetworkImage(url, Modifier.fillMaxSize())
                        IconButton(
                            onClick = { viewModel.removeGalleryImage(index) },
                            modifier = Modifier.align(Alignment.TopStart).size(22.dp),
                        ) {
                            Icon(
                                Icons.Filled.Close,
                                contentDescription = "حذف از گالری",
                                tint = Color.White,
                                modifier = Modifier.size(12.dp).background(Color(0x99000000), RoundedCornerShape(50)),
                            )
                        }
                    }
                }
                OutlinedButton(
                    onClick = { galleryLauncher.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                    enabled = !isLoading,
                ) {
                    Text("+ افزودن")
                }
            }

            // ── توضیحات ──
            OutlinedTextField(
                value = draft.shortDescription,
                onValueChange = { onChange(draft.copy(shortDescription = it)) },
                label = { Text("توضیحات کوتاه") },
                modifier = Modifier.fillMaxWidth(),
                minLines = 2,
            )
            OutlinedTextField(
                value = draft.description,
                onValueChange = { onChange(draft.copy(description = it)) },
                label = { Text("توضیحات") },
                modifier = Modifier.fillMaxWidth(),
                minLines = 3,
            )

            // ── ویژگی‌های متغیر + ترکیب‌ها ──
            if (draft.type == "variable") {
                EditSectionLabel("ویژگی‌های متغیر")
                draft.attributes.forEachIndexed { index, attribute ->
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                        OutlinedTextField(
                            value = attribute.name,
                            onValueChange = { value ->
                                onChange(draft.copy(attributes = draft.attributes.mapIndexed { i, a -> if (i == index) a.copy(name = value) else a }))
                            },
                            label = { Text("ویژگی") },
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                        OutlinedTextField(
                            value = attribute.options,
                            onValueChange = { value ->
                                onChange(draft.copy(attributes = draft.attributes.mapIndexed { i, a -> if (i == index) a.copy(options = value) else a }))
                            },
                            label = { Text("گزینه‌ها (با , جدا کنید)") },
                            singleLine = true,
                            modifier = Modifier.weight(1.4f),
                        )
                        IconButton(onClick = { onChange(draft.copy(attributes = draft.attributes.filterIndexed { i, _ -> i != index })) }) {
                            Icon(Icons.Filled.Close, contentDescription = "حذف ویژگی")
                        }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(onClick = { onChange(draft.copy(attributes = draft.attributes + AttrDraft())) }, modifier = Modifier.weight(1f)) {
                        Text("+ ویژگی جدید")
                    }
                    OutlinedButton(
                        onClick = { viewModel.generateVariations() },
                        enabled = !isLoading && draft.productId != null,
                        modifier = Modifier.weight(1f),
                    ) {
                        Text("تولید ترکیب‌ها")
                    }
                }
                if (draft.productId == null) {
                    Text(
                        "برای ساخت ترکیب‌ها اول محصول را ذخیره کنید.",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (state.variationsLoading) {
                    Text(
                        "در حال بارگذاری ترکیب‌ها…",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    state.variations.forEach { variation ->
                        VariationEditRow(
                            variation = variation,
                            pendingImage = state.variationImages[variation.id],
                            enabled = !isLoading,
                            onSave = { qty, price -> viewModel.saveVariation(variation.id, qty, price) },
                            onPickImage = { uri -> viewModel.uploadImage(context, uri, UploadTarget.Variation(variation.id)) },
                        )
                    }
                }
            }

            if (!isCreate) {
                Text(
                    "موجودی از بخش انبار یا جزئیات محصول ویرایش می‌شود.",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.tertiaryContainer, modifier = Modifier.fillMaxWidth()) {
                Text(
                    if (isCreate) "با «ثبت محصول» ابتدا کارت تأیید نمایش داده می‌شود؛ فقط بعد از تأیید شما محصول ساخته می‌شود."
                    else "با «ذخیره تغییرات» ابتدا کارت تأیید نمایش داده می‌شود؛ فقط بعد از تأیید شما محصول به‌روز می‌شود.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onTertiaryContainer,
                    modifier = Modifier.padding(10.dp),
                )
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = onCancel, modifier = Modifier.weight(1f)) { Text("انصراف") }
            Button(onClick = onSubmit, enabled = !isLoading && draft.name.isNotBlank(), modifier = Modifier.weight(1f)) {
                if (isLoading) CircularProgressIndicator()
                Text(if (isCreate) "ثبت محصول" else "ذخیره تغییرات")
            }
        }
    }
}

// ---------------------------------------------------------------- edit-form pieces

@Composable
private fun EditSectionLabel(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.Bold,
        modifier = Modifier.padding(top = 4.dp),
    )
}

/** Two-way segmented choice (simple/variable product type). */
@Composable
private fun ChoiceRow(options: List<Pair<String, String>>, selected: String, onSelect: (String) -> Unit) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        options.forEach { (code, label) ->
            val isSelected = selected == code
            Box(
                Modifier.weight(1f).clip(RoundedCornerShape(10.dp))
                    .background(if (isSelected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surface)
                    .border(1.dp, if (isSelected) MaterialTheme.colorScheme.primary else ShopLine, RoundedCornerShape(10.dp))
                    .clickable { onSelect(code) }
                    .padding(vertical = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(label, color = if (isSelected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface)
            }
        }
    }
}

/** Multi-select category chips (the product's WooCommerce categories). */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun CategoryChips(categories: List<Category>, selectedIds: Set<Long>, onToggle: (Long) -> Unit) {
    FlowRow(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        categories.forEach { cat ->
            val isSelected = cat.id in selectedIds
            OutlinedButton(
                onClick = { onToggle(cat.id) },
                shape = RoundedCornerShape(50),
                border = androidx.compose.foundation.BorderStroke(1.5.dp, if (isSelected) ShopPrimary else ShopLine),
                colors = ButtonDefaults.outlinedButtonColors(contentColor = if (isSelected) ShopPrimaryDark else ShopMuted),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
            ) {
                Text(
                    cat.name,
                    fontSize = 11.sp,
                    fontWeight = if (isSelected) FontWeight.ExtraBold else FontWeight.Normal,
                )
            }
        }
    }
}

/** One variation row in انبار: same layout as main row, different bg color. */
@Composable
private fun VariationInventoryRow(
    variation: Variation,
    enabled: Boolean,
    onSave: (String, String, String, String, Int) -> Unit,
) {
    var skuText by remember(variation.id, variation.sku) { mutableStateOf(variation.sku) }
    var nameText by remember(variation.id, variation.name) { mutableStateOf(variation.name) }
    var priceText by remember(variation.id, variation.regular_price) { mutableStateOf(variation.regular_price) }
    var discountText by remember(variation.id, variation.sale_price) { mutableStateOf(variation.sale_price) }
    var qtyText by remember(variation.id, variation.stock_quantity) { mutableStateOf(variation.stock_quantity.toString()) }

    // Different background color so user notices variations vs main product
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        colors = CardDefaults.cardColors(containerColor = ShopChip),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopPrimary),
    ) {
        Column(Modifier.padding(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                // SKU
                OutlinedTextField(
                    value = skuText,
                    onValueChange = { skuText = it },
                    label = { Text("SKU", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    enabled = enabled,
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Name (variation name like "Red | XL")
                OutlinedTextField(
                    value = nameText,
                    onValueChange = { nameText = it },
                    label = { Text("نام", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    enabled = enabled,
                    modifier = Modifier.weight(2f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Price
                OutlinedTextField(
                    value = priceText,
                    onValueChange = { priceText = it },
                    label = { Text("قیمت", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    enabled = enabled,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1.5f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Discount
                OutlinedTextField(
                    value = discountText,
                    onValueChange = { discountText = it },
                    label = { Text("تخفیف", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    enabled = enabled,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1.5f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Qty
                OutlinedTextField(
                    value = qtyText,
                    onValueChange = { qtyText = it.filter { c -> c.isDigit() } },
                    label = { Text("تعداد", fontSize = 9.sp) },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.labelSmall,
                    enabled = enabled,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(horizontal = 6.dp, vertical = 4.dp),
                )
                // Save
                Button(
                    onClick = {
                        qtyText.toIntOrNull()?.let { qty ->
                            onSave(skuText, nameText, priceText, discountText, qty)
                        }
                    },
                    enabled = enabled,
                    modifier = Modifier.weight(1f),
                ) {
                    Text("ذخیره", fontSize = 10.sp)
                }
            }
        }
    }
}
@Composable
private fun VariationEditRow(
    variation: Variation,
    pendingImage: Pair<Long, String>?,
    enabled: Boolean,
    onSave: (Int, String) -> Unit,
    onPickImage: (android.net.Uri) -> Unit,
) {
    val imageLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) onPickImage(uri)
    }
    var qtyText by remember(variation.id, variation.stockQuantity) { mutableStateOf(variation.stock_quantity.toString()) }
    var priceText by remember(variation.id, variation.regularPrice) { mutableStateOf(variation.regular_price) }
    val imageUrl = pendingImage?.second
        ?: (variation.image as? JsonObject)?.get("src")?.jsonPrimitive?.contentOrNull
        ?: ""
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(variationLabelOf(variation), style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(44.dp).clip(RoundedCornerShape(8.dp))) {
                    if (imageUrl.isNotBlank()) {
                        NetworkImage(imageUrl, Modifier.fillMaxSize())
                    } else {
                        Box(Modifier.fillMaxSize().background(ShopChip, RoundedCornerShape(8.dp)), contentAlignment = Alignment.Center) {
                            Icon(Icons.Filled.Add, contentDescription = null, tint = ShopPrimary, modifier = Modifier.size(16.dp))
                        }
                    }
                }
                TextButton(
                    onClick = { imageLauncher.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                    enabled = enabled,
                ) {
                    Text("عکس", fontSize = 11.sp)
                }
                OutlinedTextField(
                    value = qtyText,
                    onValueChange = { qtyText = it.filter(Char::isDigit) },
                    label = { Text("تعداد") },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1f),
                )
                OutlinedTextField(
                    value = priceText,
                    onValueChange = { priceText = it },
                    label = { Text("قیمت") },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.weight(1f),
                )
                Button(
                    onClick = { qtyText.toIntOrNull()?.let { qty -> onSave(qty, priceText) } },
                    enabled = enabled,
                ) {
                    Text("ذخیره")
                }
            }
        }
    }
}

/** `قرمز | سایز xl` from a variation's raw attribute pairs: first option bare, rest as `name value`. */
private fun variationLabelOf(variation: Variation): String =
    variation.attributes.mapIndexedNotNull { index, element ->
        val obj = element as? JsonObject ?: return@mapIndexedNotNull null
        val name = obj["name"]?.jsonPrimitive?.contentOrNull ?: return@mapIndexedNotNull null
        val option = obj["option"]?.jsonPrimitive?.contentOrNull ?: return@mapIndexedNotNull null
        if (index == 0) option else "$name $option"
    }.joinToString(" | ").ifBlank { "متغیر #${variation.id}" }

// ---------------------------------------------------------------- pieces

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SearchField(
    value: String,
    onValueChange: (String) -> Unit,
    onSearch: () -> Unit,
    placeholder: String,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        placeholder = { Text(placeholder) },
        leadingIcon = { Icon(Icons.Filled.Search, contentDescription = "جستجو") },
        trailingIcon = if (value.isNotEmpty()) {
            { IconButton(onClick = { onValueChange("") }) { Icon(Icons.Filled.Close, contentDescription = "پاک‌کردن") } }
        } else null,
        singleLine = true,
        keyboardOptions = KeyboardOptions(imeAction = androidx.compose.ui.text.input.ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { onSearch() }),
        shape = RoundedCornerShape(14.dp),
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
private fun <T> FilterChipRow(
    options: List<T>,
    selected: T?,
    labelOf: (T) -> String,
    onSelect: (T) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        options.forEach { opt ->
            val isSel = opt == selected
            Box(
                Modifier.clip(RoundedCornerShape(50))
                    .background(if (isSel) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surface)
                    .border(1.dp, if (isSel) MaterialTheme.colorScheme.primary else ShopLine, RoundedCornerShape(50))
                    .clickable { onSelect(opt) }
                    .padding(horizontal = 12.dp, vertical = 6.dp),
            ) {
                Text(
                    labelOf(opt),
                    style = MaterialTheme.typography.labelMedium,
                    color = if (isSel) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant,
                    fontWeight = if (isSel) FontWeight.Bold else FontWeight.Normal,
                )
            }
        }
    }
}

@Composable
private fun KvRow(label: String, value: String) {
    Row(Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
        Text(label, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
        Text(value, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
    }
}

@Composable
private fun LabeledField(
    label: String,
    value: String,
    onChange: (String) -> Unit,
    keyboardType: KeyboardType = KeyboardType.Text,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(label) },
        singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = keyboardType),
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
private fun EmptyNote(text: String) {
    Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh, modifier = Modifier.fillMaxWidth()) {
        Text(text, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(14.dp))
    }
}

@Composable
private fun ShopBottomBar(current: ShopSection, onSelect: (ShopSection) -> Unit, onSettings: () -> Unit) {
    Surface(color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 6.dp), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            ShopBarButton("داشبورد", Icons.Filled.Dashboard, current == ShopSection.Dashboard, Modifier.weight(1f)) { onSelect(ShopSection.Dashboard) }
            ShopBarButton("محصولات", Icons.Filled.Inventory2, current == ShopSection.Products, Modifier.weight(1f)) { onSelect(ShopSection.Products) }
            ShopBarButton("سفارش‌ها", Icons.Filled.ShoppingCart, current == ShopSection.Orders, Modifier.weight(1f)) { onSelect(ShopSection.Orders) }
            ShopBarButton("انبار", Icons.Filled.Inventory2, current == ShopSection.Inventory, Modifier.weight(1f)) { onSelect(ShopSection.Inventory) }
            ShopBarButton("تنظیمات", Icons.Filled.Settings, false, Modifier.weight(1f)) { onSettings() }
        }
    }
}

@Composable
private fun ShopBarButton(label: String, icon: androidx.compose.ui.graphics.vector.ImageVector, selected: Boolean, modifier: Modifier = Modifier, onClick: () -> Unit) {
    Column(
        modifier.clip(RoundedCornerShape(12.dp))
            .background(if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable { onClick() }
            .padding(vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant)
        Text(label, style = MaterialTheme.typography.labelSmall, color = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/**
 * Green full-width refresh button below the 5-item bottom bar.
 * Design: 02-shop.html `.uprefresh` — #22C55E background, white text,
 * padding 6px, border-radius 12px.
 */
@Composable
private fun RefreshBar(onRefresh: () -> Unit) {
    Surface(
        color = MaterialTheme.colorScheme.surface,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Box(
            Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 4.dp)
                .clip(RoundedCornerShape(12.dp))
                .background(Color(0xFF22C55E))
                .clickable { onRefresh() }
                .padding(vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(Icons.Filled.Refresh, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
                Text("بروزرسانی", style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Bold, color = Color.White)
            }
        }
    }
}

internal fun toneForOrder(status: String?): StatusTone = when (status?.lowercase()) {
    "completed" -> StatusTone.Success
    "pending" -> StatusTone.Warning
    "cancelled", "refunded", "failed" -> StatusTone.Error
    else -> StatusTone.Neutral
}
