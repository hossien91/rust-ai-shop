package ai.rustaishop.ui.shop

import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.Billing
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.Category
import ai.rustaishop.core.Order
import ai.rustaishop.core.Product
import ai.rustaishop.ui.chat.PendingApproval
import ai.rustaishop.ui.chat.orderStatusFa
import ai.rustaishop.ui.chat.shortHashOf
import ai.rustaishop.ui.chat.summarizeToolCall
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializer
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

// ---------- DTOs (core models; snake_case aliases live in core/Models.kt) ----------

typealias ProductDto = Product
typealias OrderDto = Order
typealias BillingDto = Billing
typealias CategoryDto = Category

enum class ShopSection(val labelFa: String) {
    Dashboard("داشبورد"),
    Products("محصولات"),
    Orders("سفارش‌ها"),
    Inventory("انبار"),
}

enum class ProductFilter(val labelFa: String) {
    All("همه"),
    InStock("موجود"),
    LowStock("کم‌موجود"),
    OutOfStock("ناموجود"),
}

enum class OrderFilter(val labelFa: String, val status: String?) {
    All("همه", null),
    Pending("در انتظار", "pending"),
    Processing("در حال رسیدگی", "processing"),
    Examined("بررسی‌شده", "on-hold"),
    Completed("تکمیل‌شده", "completed"),
    Cancelled("لغوشده", "cancelled"),
}

data class ProductEditDraft(
    val productId: Long? = null, // null = create
    val name: String = "",
    val sku: String = "",
    val regularPrice: String = "",
    val salePrice: String = "",
    val status: String = "publish",
    val description: String = "",
    val quantity: String = "",
    val stockStatus: String = "instock",
)

data class ShopUiState(
    val section: ShopSection = ShopSection.Dashboard,
    val isLoading: Boolean = false,
    val errorFa: String? = null,
    val products: List<ProductDto> = emptyList(),
    val orders: List<OrderDto> = emptyList(),
    val categories: List<CategoryDto> = emptyList(),
    val productSearch: String = "",
    val productFilter: ProductFilter = ProductFilter.All,
    val categoryFilter: String? = null, // category name or null = all
    val orderSearch: String = "",
    val orderFilter: OrderFilter = OrderFilter.All,
    val selectedProduct: ProductDto? = null,
    val selectedOrder: OrderDto? = null,
    val editingDraft: ProductEditDraft? = null,
    val pendingApproval: PendingApproval? = null,
) {
    /** KPI computed from already-loaded data (no fabricated numbers). */
    val todayOrdersCount: Int get() = orders.size
    val activeProductsCount: Int get() = products.count { it.status == "publish" || it.status.isBlank() }
    val lowStockCount: Int get() = products.count { it.stock_quantity in 1..5 }
    val outOfStockCount: Int get() = products.count { it.stock_quantity <= 0L || it.stock_status == "outofstock" }
}

class ShopViewModel(private val client: ApiClient) : ViewModel() {

    private val _state = MutableStateFlow(ShopUiState())
    val state: StateFlow<ShopUiState> = _state.asStateFlow()

    init {
        refreshAll()
    }

    fun selectSection(section: ShopSection) {
        _state.update { it.copy(section = section, errorFa = null, editingDraft = null) }
        when (section) {
            ShopSection.Dashboard -> refreshDashboard()
            ShopSection.Products -> refreshProducts()
            ShopSection.Orders -> refreshOrders()
            ShopSection.Inventory -> refreshProducts()
        }
    }

    fun refreshAll() {
        refreshDashboard()
        refreshProducts()
        refreshOrders()
        refreshCategories()
    }

    fun refreshDashboard() {
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            // KPI sources are real lists already fetched; counts derive from them.
            when (val r = client.callTool("store.orders.list", buildJsonObject { put("per_page", 20); put("page", 1) }, ListSerializer(OrderDto.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(orders = r.value, isLoading = false) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "عملیات خواندنی نیاز به تأیید ندارد؛ دوباره تلاش کنید.", isLoading = false) }
            }
            when (val r = client.callTool("store.products.list", buildJsonObject { put("per_page", 50); put("page", 1) }, ListSerializer(ProductDto.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(products = r.value) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "عملیات خواندنی نیاز به تأیید ندارد؛ دوباره تلاش کنید.") }
            }
        }
    }

    fun refreshProducts() {
        val q = _state.value.productSearch.trim()
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val input = buildJsonObject {
                put("per_page", 50); put("page", 1)
                if (q.isNotEmpty()) put("search", q)
            }
            when (val r = client.callTool("store.products.list", input, ListSerializer(ProductDto.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(products = r.value, isLoading = false) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "عملیات خواندنی نیاز به تأیید ندارد؛ دوباره تلاش کنید.", isLoading = false) }
            }
        }
    }

    fun refreshCategories() {
        viewModelScope.launch {
            when (val r = client.callTool("store.categories.list", buildJsonObject {}, ListSerializer(CategoryDto.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(categories = r.value) }
                is CallResult.Error -> Unit // category filter is optional; keep silent
                is CallResult.ApprovalRequired -> Unit
            }
        }
    }

    fun refreshOrders() {
        val status = _state.value.orderFilter.status
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val input = buildJsonObject {
                put("per_page", 50); put("page", 1)
                if (status != null) put("status", status)
            }
            when (val r = client.callTool("store.orders.list", input, ListSerializer(OrderDto.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(orders = r.value, isLoading = false) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "عملیات خواندنی نیاز به تأیید ندارد؛ دوباره تلاش کنید.", isLoading = false) }
            }
        }
    }

    fun onProductSearch(q: String) {
        _state.update { it.copy(productSearch = q) }
        if (q.isBlank()) refreshProducts()
    }

    fun submitProductSearch() = refreshProducts()

    fun onProductFilter(f: ProductFilter) = _state.update { it.copy(productFilter = f) }

    fun onCategoryFilter(name: String?) = _state.update { it.copy(categoryFilter = name) }

    fun onOrderSearch(q: String) = _state.update { it.copy(orderSearch = q) }

    fun onOrderFilter(f: OrderFilter) {
        _state.update { it.copy(orderFilter = f) }
        refreshOrders()
    }

    fun openProduct(product: ProductDto) {
        _state.update { it.copy(selectedProduct = product, editingDraft = null) }
        viewModelScope.launch {
            val input = buildJsonObject { put("id", product.id) }
            when (val r = client.callTool("store.products.get", input, ProductDto.serializer())) {
                is CallResult.Ok -> _state.update { it.copy(selectedProduct = r.value) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> Unit
            }
        }
    }

    fun closeProduct() = _state.update { it.copy(selectedProduct = null) }

    fun openOrder(order: OrderDto) {
        _state.update { it.copy(selectedOrder = order) }
        viewModelScope.launch {
            val input = buildJsonObject { put("id", order.id) }
            when (val r = client.callTool("store.orders.get", input, OrderDto.serializer())) {
                is CallResult.Ok -> _state.update { it.copy(selectedOrder = r.value) }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> Unit
            }
        }
    }

    fun closeOrder() = _state.update { it.copy(selectedOrder = null) }

    // ----- create / edit (write -> approval card) -----

    fun startCreateProduct() {
        _state.update { it.copy(editingDraft = ProductEditDraft(), selectedProduct = null) }
    }

    fun startEditProduct(product: ProductDto) {
        _state.update {
            it.copy(
                editingDraft = ProductEditDraft(
                    productId = product.id,
                    name = product.name,
                    sku = product.sku,
                    regularPrice = product.regular_price,
                    salePrice = product.sale_price,
                    status = product.status.ifBlank { "publish" },
                    description = product.description,
                    quantity = product.stock_quantity.toString(),
                    stockStatus = product.stock_status ?: "instock",
                ),
                selectedProduct = null,
            )
        }
    }

    fun updateDraft(draft: ProductEditDraft) = _state.update { it.copy(editingDraft = draft) }

    fun cancelEdit() = _state.update { it.copy(editingDraft = null) }

    /** Submit draft: mints approval (creates ApprovalCard); nothing writes yet. */
    fun submitProductDraft() {
        val draft = _state.value.editingDraft ?: return
        if (draft.name.isBlank()) {
            _state.update { it.copy(errorFa = "نام محصول را وارد کنید.") }
            return
        }
        val isCreate = draft.productId == null
        val tool = if (isCreate) "store.products.create" else "store.products.update"
        val input = buildJsonObject {
            if (!isCreate) put("id", draft.productId!!)
            put("name", draft.name)
            if (draft.sku.isNotBlank()) put("sku", draft.sku)
            if (draft.regularPrice.isNotBlank()) put("regular_price", draft.regularPrice.trim())
            if (draft.salePrice.isNotBlank()) put("sale_price", draft.salePrice.trim())
            put("status", draft.status)
            if (draft.description.isNotBlank()) put("description", draft.description)
        }
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            when (val r = client.mintApproval(tool, input)) {
                is CallResult.ApprovalRequired -> {
                    _state.update { st ->
                        st.copy(
                            isLoading = false,
                            pendingApproval = PendingApproval(
                                tool = tool,
                                input = input,
                                token = r.token,
                                summaryFa = summarizeToolCall(tool, input),
                                argHashShort = shortHashOf(input),
                            ),
                        )
                    }
                }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.Ok -> _state.update { it.copy(errorFa = "عملیات نوشتاری باید از کارت تأیید عبور کند.", isLoading = false) }
            }
        }
    }

    /** Quick inventory edit from the list (stock / price). */
    fun quickUpdateInventory(productId: Long, quantity: Int, price: String? = null) {
        // Stock has its own write tool; price goes through products.update.
        // Both must pass the approval card, sequentially.
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val invInput = buildJsonObject {
                put("id", productId)
                put("quantity", quantity)
                put("stock_status", if (quantity > 0) "instock" else "outofstock")
            }
            when (val r = client.mintApproval("store.inventory.update", invInput)) {
                is CallResult.ApprovalRequired -> {
                    _state.update { st ->
                        st.copy(
                            isLoading = false,
                            pendingApproval = PendingApproval(
                                tool = "store.inventory.update",
                                input = invInput,
                                token = r.token,
                                summaryFa = summarizeToolCall("store.inventory.update", invInput) +
                                    (if (price != null) " · قیمت جدید ${price.trim()} تومان" else ""),
                                argHashShort = shortHashOf(invInput),
                            ),
                        )
                    }
                }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.Ok -> _state.update { it.copy(errorFa = "عملیات نوشتاری باید از کارت تأیید عبور کند.", isLoading = false) }
            }
        }
    }

    /** Order status change (write -> approval card). */
    fun requestOrderStatusChange(orderId: Long, newStatus: String) {
        val input = buildJsonObject {
            put("id", orderId)
            put("status", newStatus)
        }
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            when (val r = client.mintApproval("store.orders.update", input)) {
                is CallResult.ApprovalRequired -> {
                    _state.update { st ->
                        st.copy(
                            isLoading = false,
                            pendingApproval = PendingApproval(
                                tool = "store.orders.update",
                                input = input,
                                token = r.token,
                                summaryFa = summarizeToolCall("store.orders.update", input),
                                argHashShort = shortHashOf(input),
                            ),
                        )
                    }
                }
                is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                is CallResult.Ok -> _state.update { it.copy(errorFa = "عملیات نوشتاری باید از کارت تأیید عبور کند.", isLoading = false) }
            }
        }
    }

    /** Confirm step: execute the exact minted call once (server checks token+input hash). */
    fun confirmPendingApproval() {
        val pending = _state.value.pendingApproval ?: return
        _state.update { it.copy(pendingApproval = null, isLoading = true, errorFa = null, editingDraft = null) }
        viewModelScope.launch {
            when (pending.tool) {
                "store.products.create", "store.products.update" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, ProductDto.serializer())) {
                        is CallResult.Ok -> {
                            _state.update { it.copy(isLoading = false, selectedProduct = r.value) }
                            refreshProducts()
                        }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
                "store.inventory.update" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, ProductDto.serializer())) {
                        is CallResult.Ok -> {
                            _state.update { it.copy(isLoading = false) }
                            refreshProducts()
                        }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
                "store.orders.update" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, OrderDto.serializer())) {
                        is CallResult.Ok -> {
                            _state.update { it.copy(isLoading = false, selectedOrder = r.value) }
                            refreshOrders()
                        }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
                else -> {
                    // Generic confirm (token is server-bound; input must be identical).
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, JsonElementSerializer)) {
                        is CallResult.Ok -> _state.update { it.copy(isLoading = false) }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
            }
        }
    }

    fun rejectPendingApproval() {
        _state.update { it.copy(pendingApproval = null, errorFa = "عملیات لغو شد؛ چیزی ذخیره نشد.") }
    }

    fun consumeError() = _state.update { it.copy(errorFa = null) }

    companion object {
        fun factory(client: ApiClient): ViewModelProvider.Factory = object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : ViewModel> create(modelClass: Class<T>): T = ShopViewModel(client) as T
        }
    }
}

object JsonElementSerializer : KSerializer<JsonElement> {
    override val descriptor: SerialDescriptor =
        PrimitiveSerialDescriptor("JsonElement", PrimitiveKind.STRING)
    override fun deserialize(decoder: Decoder): JsonElement {
        val j = decoder as? kotlinx.serialization.json.JsonDecoder ?: return JsonNull
        return j.decodeJsonElement()
    }
    override fun serialize(encoder: Encoder, value: JsonElement) {
        (encoder as? kotlinx.serialization.json.JsonEncoder)?.encodeJsonElement(value)
            ?: encoder.encodeString(value.toString())
    }
}

/** Order status choices offered in the order detail actions. */
val ORDER_STATUS_CHOICES: List<Pair<String, String>> = listOf(
    "pending" to "در انتظار",
    "processing" to "در حال رسیدگی",
    "on-hold" to "در تعلیق",
    "completed" to "تکمیل‌شده",
    "cancelled" to "لغوشده",
)

fun stockLabelOf(p: ProductDto): String = when {
    p.stock_status == "outofstock" || p.stock_quantity <= 0L -> "ناموجود"
    p.stock_quantity in 1..5 -> "موجودی کم: ${p.stock_quantity} عدد"
    else -> "موجودی: ${p.stock_quantity} عدد"
}

fun priceLabelOf(p: ProductDto): String {
    val raw = p.sale_price.ifBlank { p.regular_price }.ifBlank { p.price }
    if (raw.isBlank()) return "—"
    val n = raw.toDoubleOrNull()?.toLong()
    return if (n != null) "${formatFaNumber(n)} تومان" else "$raw تومان"
}

fun currencyLabel(code: String?): String = when (code?.uppercase()) {
    "IRT", "IRR" -> "تومان"
    else -> code ?: ""
}

fun orderTotalLabel(o: OrderDto): String {
    if (o.total.isBlank()) return "—"
    val n = o.total.toDoubleOrNull()?.toLong()
    val cur = currencyLabel(o.currency)
    return if (n != null) "${formatFaNumber(n)} $cur".trim() else "${o.total} $cur".trim()
}

fun formatFaNumber(n: Long): String {
    val s = n.toString()
    val sb = StringBuilder()
    for ((i, c) in s.withIndex()) {
        if (i > 0 && (s.length - i) % 3 == 0) sb.append("٬")
        sb.append(c)
    }
    return sb.toString()
}

fun customerLabelOf(o: OrderDto): String {
    val name = listOfNotNull(o.billing?.first_name?.takeIf { it.isNotBlank() }, o.billing?.last_name?.takeIf { it.isNotBlank() }).joinToString(" ")
    return name.ifBlank { "مشتری" }
}
