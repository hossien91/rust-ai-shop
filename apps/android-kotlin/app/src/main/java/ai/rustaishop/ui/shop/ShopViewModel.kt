package ai.rustaishop.ui.shop

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.Billing
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.Category
import ai.rustaishop.core.Order
import ai.rustaishop.core.Product
import ai.rustaishop.core.Variation
import ai.rustaishop.ui.chat.PendingApproval
import ai.rustaishop.ui.chat.orderStatusFa
import ai.rustaishop.ui.chat.shortHashOf
import ai.rustaishop.ui.chat.summarizeToolCall
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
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
    /** `short_description` of WooCommerce. */
    val shortDescription: String = "",
    /** `simple` or `variable`. */
    val type: String = "simple",
    /** Selected WooCommerce category ids. */
    val categoryIds: List<Long> = emptyList(),
    /** Featured image (id, url) from the media library. */
    val image: Pair<Long, String>? = null,
    /** Gallery images (id, url), featured excluded. */
    val gallery: List<Pair<Long, String>> = emptyList(),
    /** Variable-product attributes being edited: name + comma-separated options. */
    val attributes: List<AttrDraft> = emptyList(),
)

/** One attribute row of the variable-product form. */
data class AttrDraft(
    val name: String = "",
    val options: String = "",
)

/** Which draft slot an uploaded image lands in. */
sealed interface UploadTarget {
    data object Featured : UploadTarget
    data object Gallery : UploadTarget
    data class Variation(val variationId: Long) : UploadTarget
}

data class ShopUiState(
    val section: ShopSection = ShopSection.Dashboard,
    val isLoading: Boolean = false,
    val errorFa: String? = null,
    /** Non-error snackbar text (e.g. the generate-variations result). */
    val noticeFa: String? = null,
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
    /** Where the in-flight `store.media.upload` approval will land. */
    val pendingUploadTarget: UploadTarget? = null,
    /** Variations of the product being edited (variable type only). */
    val variations: List<Variation> = emptyList(),
    val variationsLoading: Boolean = false,
    /** Images picked for variations but not saved yet: variationId → (id, url). */
    val variationImages: Map<Long, Pair<Long, String>> = emptyMap(),
    /** انبار: the variable product whose combinations are expanded. */
    val expandedProductId: Long? = null,
    val expandedVariations: List<Variation> = emptyList(),
    val expandedVariationsLoading: Boolean = false,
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
        val search = _state.value.orderSearch.trim()
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val input = buildJsonObject {
                put("per_page", 50); put("page", 1)
                if (status != null) put("status", status)
                // The plugin matches number / customer name / phone / email.
                if (search.isNotEmpty()) put("search", search)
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

    fun onOrderSearch(q: String) {
        _state.update { it.copy(orderSearch = q) }
        // Clearing the box restores the full list from the shop.
        if (q.isBlank()) refreshOrders()
    }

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
        // The raw WooCommerce arrays (categories / images / attributes) carry
        // everything the full form needs; the typed DTO only keeps scalars.
        val categoryIds = product.categories.mapNotNull { element ->
            (element as? JsonObject)?.get("id")?.jsonPrimitive?.contentOrNull?.toLongOrNull()
        }
        val images = product.images.mapNotNull { element ->
            val obj = element as? JsonObject ?: return@mapNotNull null
            val id = obj["id"]?.jsonPrimitive?.contentOrNull?.toLongOrNull()
                ?: return@mapNotNull null
            id to (obj["src"]?.jsonPrimitive?.contentOrNull.orEmpty())
        }
        val attributes = product.attributes.mapNotNull { element ->
            val obj = element as? JsonObject ?: return@mapNotNull null
            val name = obj["name"]?.jsonPrimitive?.contentOrNull.orEmpty()
            val options = (obj["options"] as? JsonArray)
                ?.mapNotNull { it.jsonPrimitive.contentOrNull }
                .orEmpty()
            if (name.isBlank()) null else AttrDraft(name = name, options = options.joinToString(", "))
        }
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
                    shortDescription = product.short_description,
                    type = product.type.ifBlank { "simple" },
                    categoryIds = categoryIds,
                    image = images.firstOrNull(),
                    gallery = images.drop(1),
                    attributes = attributes,
                ),
                selectedProduct = null,
                variations = emptyList(),
                variationImages = emptyMap(),
            )
        }
        // Variations load through ShopScreen's LaunchedEffect on
        // (productId, type), so a reopened edit fetches them once.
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
            put("type", draft.type)
            if (draft.sku.isNotBlank()) put("sku", draft.sku)
            if (draft.regularPrice.isNotBlank()) put("regular_price", draft.regularPrice.trim())
            if (draft.salePrice.isNotBlank()) put("sale_price", draft.salePrice.trim())
            put("status", draft.status)
            if (draft.description.isNotBlank()) put("description", draft.description)
            if (draft.shortDescription.isNotBlank()) put("short_description", draft.shortDescription)
            if (draft.categoryIds.isNotEmpty()) {
                put(
                    "categories",
                    JsonArray(draft.categoryIds.map { id ->
                        JsonObject(mapOf("id" to JsonPrimitive(id)))
                    }),
                )
            }
            // Featured first (position 0), then the gallery in order.
            val imageIds = listOfNotNull(draft.image) + draft.gallery
            if (imageIds.isNotEmpty()) {
                put(
                    "images",
                    JsonArray(imageIds.mapIndexed { index, (id, _) ->
                        JsonObject(
                            mapOf(
                                "id" to JsonPrimitive(id),
                                "position" to JsonPrimitive(index),
                            ),
                        )
                    }),
                )
            }
            if (draft.type == "variable") {
                val attrs = draft.attributes.mapNotNull { attribute ->
                    val options = attribute.options
                        .split(',')
                        .map(String::trim)
                        .filter(String::isNotEmpty)
                    if (attribute.name.isBlank() || options.isEmpty()) null
                    else JsonObject(
                        mapOf(
                            "name" to JsonPrimitive(attribute.name),
                            "options" to JsonArray(options.map { JsonPrimitive(it) }),
                            "variation" to JsonPrimitive(true),
                            "visible" to JsonPrimitive(true),
                        ),
                    )
                }
                if (attrs.isNotEmpty()) put("attributes", JsonArray(attrs))
            }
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
    /** Toggle expanded variations for a variable product in inventory. */
    fun toggleInventoryVariations(product: ProductDto) {
        val id = product.id
        val wasExpanded = _state.value.expandedProductId == id
        if (wasExpanded) {
            _state.update { it.copy(expandedProductId = null, expandedVariations = emptyList()) }
            return
        }
        _state.update { it.copy(expandedProductId = id, expandedVariations = emptyList(), expandedVariationsLoading = true) }
        loadExpandedVariations(id)
    }

    private fun loadExpandedVariations(productId: Long) {
        viewModelScope.launch {
            _state.update { it.copy(expandedVariationsLoading = true) }
            val input = buildJsonObject { put("id", productId) }
            when (val r = client.callTool("store.variations.list", input, ListSerializer(Variation.serializer()))) {
                is CallResult.Ok -> _state.update { st ->
                    if (st.expandedProductId == productId) st.copy(expandedVariations = r.value, expandedVariationsLoading = false) else st
                }
                is CallResult.Error -> _state.update { it.copy(expandedVariationsLoading = false, errorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(expandedVariationsLoading = false) }
            }
        }
    }

    /** Save one variation's fields from inventory. */
    fun saveInventoryVariation(productId: Long, variationId: Long, sku: String, name: String, price: String, discount: String, qty: Int) {
        val input = buildJsonObject {
            put("id", productId)
            put("variation_id", variationId)
            if (sku.isNotBlank()) put("sku", sku)
            if (name.isNotBlank()) put("name", name)
            if (price.isNotBlank()) put("regular_price", price.trim())
            if (discount.isNotBlank()) put("sale_price", discount.trim())
            put("stock_quantity", qty)
            put("stock_status", if (qty > 0) "instock" else "outofstock")
        }
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            when (val r = client.call("store.variations.update", input, JsonElement.serializer())) {
                is CallResult.ApprovalRequired -> _state.update { st ->
                    st.copy(
                        isLoading = false,
                        pendingApproval = PendingApproval(
                            tool = "store.variations.update",
                            input = input,
                            token = r.token,
                            summaryFa = "ذخیره متغیر #$variationId",
                            argHashShort = shortHashOf(input),
                        ),
                    )
                }
                is CallResult.Ok -> {
                    _state.update { it.copy(isLoading = false, noticeFa = "ذخیره شد.") }
                    loadExpandedVariations(productId)
                }
                is CallResult.Error -> _state.update { it.copy(isLoading = false, errorFa = r.messageFa) }
            }
        }
    }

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
        // Captured before the draft is cleared: a saved variable product
        // reopens the form (so تولید ترکیب‌ها is one tap away) instead of
        // jumping to the read-only detail view.
        val submittedDraft = _state.value.editingDraft
        _state.update { it.copy(pendingApproval = null, isLoading = true, errorFa = null, editingDraft = null) }
        viewModelScope.launch {
            when (pending.tool) {
                "store.products.create", "store.products.update" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, ProductDto.serializer())) {
                        is CallResult.Ok -> {
                            if (submittedDraft?.type == "variable") {
                                startEditProduct(r.value)
                                _state.update { it.copy(isLoading = false) }
                            } else {
                                _state.update { it.copy(isLoading = false, selectedProduct = r.value) }
                            }
                            refreshProducts()
                        }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
                "store.media.upload" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, JsonObject.serializer())) {
                        is CallResult.Ok -> applyUploaded(r.value)
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false, pendingUploadTarget = null) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ بارگذاری را از اول انجام دهید.", isLoading = false, pendingUploadTarget = null) }
                    }
                }
                "store.variations.generate" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, JsonElementSerializer)) {
                        is CallResult.Ok -> {
                            val created = (r.value as? JsonObject)
                                ?.get("created")?.jsonPrimitive?.contentOrNull ?: "?"
                            _state.update { it.copy(isLoading = false, noticeFa = "$created ترکیب جدید ساخته شد.") }
                            submittedDraft?.productId?.let { id -> loadVariations(id) }
                        }
                        is CallResult.Error -> _state.update { it.copy(errorFa = r.messageFa, isLoading = false) }
                        is CallResult.ApprovalRequired -> _state.update { it.copy(errorFa = "تأیید دوباره لازم است؛ عملیات را از اول شروع کنید.", isLoading = false) }
                    }
                }
                "store.variations.update" -> {
                    when (val r = client.confirmApproved(pending.tool, pending.input, pending.token, JsonElementSerializer)) {
                        is CallResult.Ok -> {
                            _state.update { it.copy(isLoading = false, noticeFa = "متغیر به‌روزرسانی شد.") }
                            submittedDraft?.productId?.let { id -> loadVariations(id) }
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

    /** Place a finished `store.media.upload` answer into its draft slot. */
    private fun applyUploaded(value: JsonObject) {
        val id = value["id"]?.jsonPrimitive?.contentOrNull?.toLongOrNull()
        val url = value["url"]?.jsonPrimitive?.contentOrNull.orEmpty()
        _state.update { st ->
            if (id == null) {
                st.copy(isLoading = false, pendingUploadTarget = null, errorFa = "پاسخ بارگذاری تصویر نامعتبر بود.")
            } else when (val target = st.pendingUploadTarget) {
                is UploadTarget.Featured -> st.copy(
                    isLoading = false,
                    pendingUploadTarget = null,
                    editingDraft = st.editingDraft?.copy(image = id to url) ?: st.editingDraft,
                )
                is UploadTarget.Gallery -> st.copy(
                    isLoading = false,
                    pendingUploadTarget = null,
                    editingDraft = st.editingDraft?.let { d -> d.copy(gallery = d.gallery + (id to url)) } ?: st.editingDraft,
                )
                is UploadTarget.Variation -> st.copy(
                    isLoading = false,
                    pendingUploadTarget = null,
                    variationImages = st.variationImages + (target.variationId to (id to url)),
                )
                null -> st.copy(isLoading = false)
            }
        }
    }

    /**
     * Upload one picked image: downscale to a sane size, base64 it, then
     * call the gated `store.media.upload`. `call` handles every access
     * mode: `ask` mints the card (lands in [ShopUiState.pendingApproval],
     * applied by [confirmPendingApproval]), `full` runs it now (applied
     * here), `readonly` refuses.
     */
    fun uploadImage(context: Context, uri: Uri, target: UploadTarget) {
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val encoded = withContext(Dispatchers.IO) { encodeImage(context, uri) }
            if (encoded == null) {
                _state.update { it.copy(isLoading = false, errorFa = "خواندن تصویر ممکن نشد.") }
                return@launch
            }
            val (filename, mime, base64) = encoded
            val input = buildJsonObject {
                put("filename", filename)
                put("mime_type", mime)
                put("data_base64", base64)
            }
            when (val r = client.call("store.media.upload", input, JsonObject.serializer())) {
                is CallResult.ApprovalRequired -> _state.update { st ->
                    st.copy(
                        isLoading = false,
                        pendingUploadTarget = target,
                        pendingApproval = PendingApproval(
                            tool = "store.media.upload",
                            input = input,
                            token = r.token,
                            summaryFa = "بارگذاری تصویر «$filename»",
                            argHashShort = shortHashOf(input),
                        ),
                    )
                }
                is CallResult.Ok -> applyUploaded(r.value)
                is CallResult.Error -> _state.update {
                    it.copy(isLoading = false, pendingUploadTarget = null, errorFa = r.messageFa)
                }
            }
        }
    }

    /** Decode + downscale + JPEG-encode a picked image (IO dispatcher). */
    private fun encodeImage(context: Context, uri: Uri): Triple<String, String, String>? {
        return runCatching {
            val bytes = context.contentResolver.openInputStream(uri)?.use { it.readBytes() }
                ?: return null
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            // Cap the long edge at 1600 px so a photo stays a small upload.
            var sample = 1
            val longEdge = maxOf(bounds.outWidth, bounds.outHeight)
            while (longEdge / (sample * 2) >= 1600) sample *= 2
            val opts = BitmapFactory.Options().apply { inSampleSize = sample }
            val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
                ?: return null
            val out = java.io.ByteArrayOutputStream()
            bitmap.compress(Bitmap.CompressFormat.JPEG, 85, out)
            val name = "shop-${System.currentTimeMillis()}.jpg"
            Triple(name, "image/jpeg", java.util.Base64.getEncoder().encodeToString(out.toByteArray()))
        }.getOrNull()
    }

    /** Drop the featured image / one gallery image from the draft. */
    fun removeImage(target: UploadTarget) {
        _state.update { st ->
            val draft = st.editingDraft ?: return@update st
            when (target) {
                is UploadTarget.Featured -> st.copy(editingDraft = draft.copy(image = null))
                is UploadTarget.Gallery -> st.copy(editingDraft = draft.copy(gallery = draft.gallery.dropLast(1)))
                is UploadTarget.Variation -> st.copy(variationImages = st.variationImages - target.variationId)
            }
        }
    }

    /** Remove one specific gallery image by index. */
    fun removeGalleryImage(index: Int) {
        _state.update { st ->
            val draft = st.editingDraft ?: return@update st
            if (index !in draft.gallery.indices) return@update st
            st.copy(editingDraft = draft.copy(gallery = draft.gallery.filterIndexed { i, _ -> i != index }))
        }
    }

    // ----- variations of the product being edited -----

    fun loadVariations(productId: Long) {
        viewModelScope.launch {
            _state.update { it.copy(variationsLoading = true) }
            val input = buildJsonObject { put("id", productId) }
            when (val r = client.callTool("store.variations.list", input, ListSerializer(Variation.serializer()))) {
                is CallResult.Ok -> _state.update { it.copy(variations = r.value, variationsLoading = false) }
                is CallResult.Error -> _state.update { it.copy(variationsLoading = false, errorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(variationsLoading = false) }
            }
        }
    }

    /** Mint the approval for `store.variations.generate` (one call, one card). */
    fun generateVariations() {
        val productId = _state.value.editingDraft?.productId ?: run {
            _state.update { it.copy(errorFa = "اول محصول را ذخیره کنید، بعد ترکیب‌ها را بسازید.") }
            return
        }
        val attributes = _state.value.editingDraft?.attributes.orEmpty()
            .filter { attribute ->
                attribute.name.isNotBlank() &&
                    attribute.options.split(',').any { option -> option.trim().isNotEmpty() }
            }
        if (attributes.isEmpty()) {
            _state.update { it.copy(errorFa = "حداقل یک ویژگی با گزینه وارد کنید.") }
            return
        }
        val input = buildJsonObject { put("id", productId) }
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            when (val r = client.call("store.variations.generate", input, JsonElement.serializer())) {
                is CallResult.ApprovalRequired -> _state.update { st ->
                    st.copy(
                        isLoading = false,
                        pendingApproval = PendingApproval(
                            tool = "store.variations.generate",
                            input = input,
                            token = r.token,
                            summaryFa = "ساخت ترکیب‌های متغیر محصول #$productId",
                            argHashShort = shortHashOf(input),
                        ),
                    )
                }
                // full access mode: ran immediately — show what happened.
                is CallResult.Ok -> {
                    val created = (r.value as? JsonObject)
                        ?.get("created")?.jsonPrimitive?.contentOrNull ?: "?"
                    _state.update { it.copy(isLoading = false, noticeFa = "$created ترکیب جدید ساخته شد.") }
                    loadVariations(productId)
                }
                is CallResult.Error -> _state.update { it.copy(isLoading = false, errorFa = r.messageFa) }
            }
        }
    }

    /** Approve-then-run one variation's price / stock / image. */
    fun saveVariation(variationId: Long, quantity: Int, price: String) {
        val productId = _state.value.editingDraft?.productId ?: return
        val input = buildJsonObject {
            put("id", productId)
            put("variation_id", variationId)
            put("stock_quantity", quantity)
            if (price.isNotBlank()) put("regular_price", price.trim())
            _state.value.variationImages[variationId]?.let { (id, _) ->
                put("image", JsonObject(mapOf("id" to JsonPrimitive(id))))
            }
        }
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            when (val r = client.call("store.variations.update", input, JsonElement.serializer())) {
                is CallResult.ApprovalRequired -> _state.update { st ->
                    st.copy(
                        isLoading = false,
                        pendingApproval = PendingApproval(
                            tool = "store.variations.update",
                            input = input,
                            token = r.token,
                            summaryFa = "به‌روزرسانی متغیر #$variationId (موجودی $quantity)",
                            argHashShort = shortHashOf(input),
                        ),
                    )
                }
                is CallResult.Ok -> {
                    _state.update { it.copy(isLoading = false, noticeFa = "متغیر به‌روزرسانی شد.") }
                    loadVariations(productId)
                }
                is CallResult.Error -> _state.update { it.copy(isLoading = false, errorFa = r.messageFa) }
            }
        }
    }

    fun rejectPendingApproval() {
        _state.update { it.copy(pendingApproval = null, pendingUploadTarget = null, errorFa = "عملیات لغو شد؛ چیزی ذخیره نشد.") }
    }

    fun consumeError() = _state.update { it.copy(errorFa = null) }

    fun consumeNotice() = _state.update { it.copy(noticeFa = null) }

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
