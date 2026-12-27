package ai.rustaishop.ui.settings

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.PickVisualMedia
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardOptions
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.ApprovalRequest
import ai.rustaishop.core.CallResult
import ai.rustaishop.ui.theme.ShopInput
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Product detail for the edit/add screen — a superset of the list row so
 * every field WooCommerce accepts can be shown and saved.
 */
@Serializable
data class ProductDetail(
    val id: Long = 0,
    val name: String = "",
    val slug: String = "",
    val status: String = "publish",
    val description: String = "",
    val short_description: String = "",
    val regular_price: String = "",
    val sale_price: String = "",
    val sku: String = "",
    val stock_quantity: Long? = null,
    val stock_status: String = "instock",
    val manage_stock: Boolean = false,
    val type: String = "simple",
    val catalog_visibility: String = "visible",
    val weight: String = "",
    val height: String = "",
    val width: String = "",
    val length: String = "",
    val images: List<ProductImage> = emptyList(),
    val tags: List<ProductTag> = emptyList(),
    val categories: List<ProductCategory> = emptyList(),
)

/**
 * Product image, returned from the media upload backend tool.
 */
@Serializable
data class ProductImage(val id: Long = 0, val src: String = "")

/**
 * Product tag, returned from the product load/get backend.
 */
@Serializable
data class ProductTag(val id: Long = 0, val name: String = "")

/**
 * Product category, returned from the product load/get backend.
 */
@Serializable
data class ProductCategory(val id: Long = 0, val name: String = "")

/**
 * Category from the store.categories.list tool.
 */
@Serializable
data class Category(val id: Long = 0, val name: String = "")

/**
 * Result of the media upload backend tool.
 */
@Serializable
data class MediaUpload(val id: Long = 0, val url: String = "")

/**
 * Full-page add / edit form for a WooCommerce product.
 *
 * [productId] = null means "create a new product" (`store.products.create`);
 * otherwise the screen loads the product via `store.products.get` and saves
 * with `store.products.update`. Both writes pass through the host's
 * two-step approval gate: the first call mints a token, [confirmSave]
 * executes it once.
 *
 * Why a page and not the old dialog: a dialog could only hold four fields
 * (name/price/status/stock), so description, SKU, sale price and stock
 * management had nowhere to live — the mockup's "افزودن محصول" row needs a
 * real form.
 */
@Composable
fun ProductEditScreen(
    client: ApiClient,
    productId: Long?,
    onBack: () -> Unit,
    onSaved: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(productId != null) }
    var saving by remember { mutableStateOf(false) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var noticeFa by remember { mutableStateOf<String?>(null) }
    var pendingApproval by remember { mutableStateOf<ApprovalRequest?>(null) }
    var storeId by remember { mutableStateOf<String?>(null) }

    // Form fields
    var name by remember { mutableStateOf("") }
    var description by remember { mutableStateOf("") }
    var shortDescription by remember { mutableStateOf("") }
    var regularPrice by remember { mutableStateOf("") }
    var salePrice by remember { mutableStateOf("") }
    var sku by remember { mutableStateOf("") }
    var stockQuantity by remember { mutableStateOf("") }
    var manageStock by remember { mutableStateOf(false) }
    var status by remember { mutableStateOf("publish") }
    var type by remember { mutableStateOf("simple") }
    var draftDirty by remember { mutableStateOf(false) }

    // New fields for extended product data
    var weight by remember { mutableStateOf("") }
    var height by remember { mutableStateOf("") }
    var width by remember { mutableStateOf("") }
    var length by remember { mutableStateOf("") }
    var stockStatus by remember { mutableStateOf("instock") }
    var imageId by remember { mutableStateOf<Long?>(null) }
    var imageUrl by remember { mutableStateOf<String?>(null) }
    var localBitmap by remember { mutableStateOf<Bitmap?>(null) }
    var uploadingImage by remember { mutableStateOf(false) }

    // Categories / tags state (populated on load)
    var categories by remember { mutableStateOf<List<Category>>(emptyList()) }
    var tags by remember { mutableStateOf<List<ProductTag>>(emptyList()) }
    var categoriesLoaded by remember { mutableStateOf(false) }
    var productLoaded by remember { mutableStateOf(false) }

    // Track selected tag names for the free‑text chip area
    var tagInput by remember { mutableStateOf("") }
    var selectedTags by remember { mutableStateOf<List<String>>(emptyList()) }

    val isCreate = productId == null

    // Resolve the store plugin id once.
    LaunchedEffect(Unit) {
        when (val result = client.plugins()) {
            is CallResult.Ok -> {
                storeId = result.value.plugins.firstOrNull { "store" in it.roles }?.id
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
        }
    }

    // Load existing product when editing.
    LaunchedEffect(productId, storeId) {
        if (productId == null || storeId == null) {
            loading = false
            return@LaunchedEffect
        }
        loading = true
        when (val result = client.call(
            tool = "store.products.get",
            input = buildJsonObject { put("id", productId) },
            serializer = ProductDetail.serializer(),
            plugin = storeId,
        )) {
            is CallResult.Ok -> {
                val p = result.value
                name = p.name
                description = p.description
                shortDescription = p.short_description
                regularPrice = p.regular_price
                salePrice = p.sale_price
                sku = p.sku
                stockQuantity = p.stock_quantity?.toString() ?: ""
                manageStock = p.manage_stock
                status = p.status
                type = p.type
                weight = p.weight
                height = p.height
                width = p.width
                length = p.length
                stockStatus = p.stock_status
                categories = p.categories ?: emptyList()
                tags = p.tags ?: emptyList()
                // Preserve existing featured image: first image if any
                if (p.images.isNotEmpty()) {
                    imageId = p.images[0].id
                    imageUrl = p.images[0].src.ifBlank { null }
                }
                productLoaded = true
                draftDirty = false
                loading = false
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
        }
    }

    // Load categories from the store tool once.
    LaunchedEffect(storeId) {
        if (storeId == null) return@LaunchedEffect
        when (val result = client.call(
            tool = "store.categories.list",
            input = buildJsonObject {},
            serializer = ListSerializer(Category.serializer()),
            plugin = storeId,
        )) {
            is CallResult.Ok -> {
                categories = result.value
                categoriesLoaded = true
            }
            is CallResult.Error -> {
                errorFa = result.messageFa
            }
            is CallResult.ApprovalRequired -> { /* read‑only call */ }
        }
    }

    fun save() {
        val id = storeId ?: return
        scope.launch {
            saving = true
            errorFa = null
            if (name.isBlank()) {
                saving = false
                errorFa = "نام محصول را وارد کنید."
                return@launch
            }
            val input = buildJsonObject {
                if (!isCreate && productId != null) put("id", productId)
                put("name", name.trim())
                put("status", status)
                put("type", type)
                if (description.isNotBlank()) put("description", description.trim())
                if (shortDescription.isNotBlank()) put("short_description", shortDescription.trim())
                if (regularPrice.isNotBlank()) put("regular_price", regularPrice.trim())
                if (salePrice.isNotBlank()) put("sale_price", salePrice.trim())
                if (sku.isNotBlank()) put("sku", sku.trim())
                put("manage_stock", manageStock)
                put("stock_status", stockStatus)
                put("weight", weight.trim())
                put("height", height.trim())
                put("width", width.trim())
                put("length", length.trim())
                // images
                when {
                    imageId != null -> put("images", buildJsonArray { add(buildJsonObject { put("id", imageId) }) })
                    !imageUrl.isNullOrBlank() -> put("images", buildJsonArray { add(buildJsonObject { put("src", imageUrl) }) })
                }
                // categories
                if (isCreate || categoriesLoaded) {
                    put("categories", buildJsonArray {
                        categories.filter { it.id != 0L }.forEach { add(buildJsonObject { put("id", it.id) }) }
                    })
                }
                // tags
                if (isCreate || productLoaded) {
                    put("tags", buildJsonArray {
                        selectedTags.filter { it.isNotBlank() }.forEach { t -> add(buildJsonObject { put("name", t) }) }
                    })
                }
            }
            val tool = if (isCreate) "store.products.create" else "store.products.update"
            when (val result = client.call(
                tool = tool,
                input = input,
                serializer = ProductDetail.serializer(),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    saving = false
                    noticeFa = if (isCreate) "محصول ساخته شد." else "محصول ذخیره شد."
                    onSaved()
                }
                is CallResult.Error -> {
                    saving = false
                    errorFa = result.messageFa
                }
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
            when (val result = client.confirmApproved(pending, ProductDetail.serializer())) {
                is CallResult.Ok -> {
                    saving = false
                    noticeFa = if (isCreate) "محصول ساخته شد." else "محصول ذخیره شد."
                    onSaved()
                }
                is CallResult.Error -> {
                    saving = false
                    errorFa = result.messageFa
                }
                is CallResult.ApprovalRequired -> saving = false
            }
        }
    }

    // ── Image picker helpers ──
    private fun pickImageFromGallery() {
        if (uploadingImage) return
        val context = LocalContext.current
        scope.launch {
            uploadingImage = true
            errorFa = null
            noticeFa = null
            when (val result = rememberLauncherForActivityResult(
                contract = PickVisualMedia()
            ) { uri: android.net.Uri? }) {
                is Unit -> { /* user cancelled */ }
                is IOException -> {
                    uploadingImage = false
                    errorFa = "خطا در باز کردن گالری"
                }
                is android.net.Uri -> {
                    val bytes = withContext(Dispatchers.IO) {
                        runCatching {
                            context.contentResolver.openInputStream(uri)?.use { it.readBytes() }
                        }.getOrNull() ?: return@launch
                    }
                    val androidBitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                    localBitmap = androidBitmap
                    imageId = null
                    imageUrl = null
                    val pickedMime = context.contentResolver.getType(uri) ?: "image/jpeg"
                    val segment = uri.lastPathSegment
                    val filename = if (segment != null && '.' in segment) segment else "product.jpg"
                    val input = buildJsonObject {
                        put("filename", filename)
                        put("mime_type", pickedMime)
                        put("data_base64", android.util.Base64.encodeToString(bytes, android.util.Base64.NO_WRAP))
                    }
                    when (val uploadResult = client.call(
                        tool = "store.media.upload",
                        input = input,
                        serializer = MediaUpload.serializer(),
                        plugin = storeId,
                    )) {
                        is CallResult.Ok -> {
                            uploadingImage = false
                            if (uploadResult.value.id != 0L) {
                                imageId = uploadResult.value.id
                                imageUrl = uploadResult.value.url.ifBlank { null }
                                noticeFa = "تصویر شاخص بارگذاری شد."
                            } else {
                                localBitmap = null
                                errorFa = "بارگذاری تصویر انجام نشد."
                            }
                        }
                        is CallResult.Error -> {
                            uploadingImage = false
                            localBitmap = null
                            errorFa = uploadResult.messageFa
                        }
                        is CallResult.ApprovalRequired -> {
                            uploadingImage = false
                            localBitmap = null
                            errorFa = "بارگذاری تصویر نیاز به تأیید دارد؛ پس از ذخیره محصول، تصویر را دوباره انتخاب کنید."
                        }
                    }
                }
            }
        }
    }

    // ── Image display component ──
    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    fun FeaturedImageBox(
        localBitmap: Bitmap?,
        imageId: Long?,
        imageUrl: String?,
        uploadingImage: Boolean,
        onRemove: () -> Unit,
        onPick: () -> Unit,
    ) {
        var click by remember { mutableStateOf(false) }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 6.dp)
                .clip(RoundedCornerShape(12.dp))
                .background(ShopInput)
                .border(
                    1.5.dp,
                    if (localBitmap != null || imageId != null || imageUrl != null) ShopPrimary else ShopLine,
                    RoundedCornerShape(12.dp),
                )
                .clickable(enabled = !uploadingImage, onClick = {
                    click = !click
                    if (click) onPick() else onRemove()
                })
                .padding(12.dp),
            contentAlignment = Alignment.Center,
        ) {
            if (uploadingImage) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(24.dp),
                    )
                    Text("در حال بارگذاری تصویر…", modifier = Modifier.padding(top = 8.dp))
                }
            } else if (localBitmap != null) {
                Image(
                    bitmap = localBitmap,
                    contentDescription = ContentDescription("تصویر شاخص"),
                    contentScale = androidx.compose.ui.ContentScale.Crop,
                    modifier = Modifier.size(160.dp).clip(RoundedCornerShape(8.dp)),
                )
                Box(
                    alignment = Alignment.TopStart,
                    modifier = Modifier
                        .size(24.dp)
                        .clickable { onRemove() }
                        .background(
                            androidx.compose.ui.graphics.Color.Black.copy(alpha = 0.55f),
                            RoundedCornerShape(50),
                        ),
                ) {
                    androidx.compose.ui.unit.dp.dp("✕")
                }
            } else if (imageUrl != null) {
                // Fallback: show placeholder with URL text; no remote image loading library.
                Box(
                    modifier = Modifier.size(160.dp).clip(RoundedCornerShape(8.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("تصویر از سرور", style = MaterialTheme.typography.bodySmall, color = ShopMuted)
                    androidx.compose.ui.unit.dp.dp("(آپلود مجدد)")
                }
            } else {
                // Empty state
                androidx.compose.ui.unit.dp.dp("📷")
                Text("انتخاب تصویر شاخص", style = MaterialTheme.typography.bodySmall, color = ShopMuted)
                androidx.compose.ui.unit.dp.dp("(٨-")
            }
        }
    }

    // ── Categories chips ──
    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    fun CategoryChips(
        categories: List<Category>,
        selectedIds: Set<Long>,
        onToggle: (Long) -> Unit,
    ) {
        if (categories.isEmpty() && !categoriesLoaded) {
            Text("در حال بارگذاری دسته‌بندی‌ها…", color = ShopMuted, fontSize = 11.sp, modifier = Modifier.padding(top = 6.dp))
        } else if (categories.isNotEmpty()) {
            FlowRow(
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                categories.forEach { cat ->
                    val isSelected = selectedIds.contains(cat.id)
                    OutlinedButton(
                        onClick = { onToggle(cat.id); draftDirty = true },
                        modifier = Modifier.weight(1f),
                        shape = RoundedCornerShape(50),
                        border = BorderStroke(
                            1.5.dp,
                            if (isSelected) ShopPrimary else ShopLine,
                        ),
                        colors = ButtonDefaults.outlinedButtonColors(
                            contentColor = if (isSelected) ShopPrimaryDark else ShopMuted,
                        ),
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
    }

    // ── Tags input and chips ──
    @Composable
    fun TagsInput() {
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = tagInput,
                onValueChange = { tagInput = it },
                label = { Text("برچسب جدید") },
                placeholder = { Text("مثلاً: تابستانی") },
                singleLine = true,
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedButton(
                onClick = {
                    val t = tagInput.trim()
                    if (t.isNotEmpty() && !selectedTags.contains(t)) {
                        selectedTags = selectedTags + t
                    }
                    tagInput = ""
                    draftDirty = true
                },
                enabled = tagInput.isNotBlank(),
                shape = RoundedCornerShape(50),
                border = BorderStroke(1.5.dp, ShopPrimary),
                colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp),
            ) {
                Text("افزودن", fontWeight = FontWeight.ExtraBold, fontSize = 11.sp)
            }
        }

        if (selectedTags.isNotEmpty()) {
            FlowRow(
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                selectedTags.forEach { tag ->
                    OutlinedButton(
                        onClick = {
                            selectedTags = selectedTags - tag
                            draftDirty = true
                        },
                        modifier = Modifier.weight(1f),
                        shape = RoundedCornerShape(50),
                        border = BorderStroke(1.5.dp, ShopLine),
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        Text("$tag ✕", fontSize = 11.sp)
                    }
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

        Text(
            if (isCreate) "افزودن محصول جدید" else "ویرایش محصول",
            style = MaterialTheme.typography.headlineSmall,
            fontWeight = FontWeight.ExtraBold,
            color = ShopPrimaryDark,
            modifier = Modifier.padding(top = 4.dp, bottom = 8.dp),
        )

        if (loading) {
            CircularProgressIndicator(
                modifier = Modifier.align(Alignment.CenterHorizontally).padding(top = 40.dp),
            )
            return@Column
        }

        errorFa?.let { msg ->
            Text(
                msg,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(bottom = 8.dp),
            )
        }
        noticeFa?.let { msg ->
            Text(
                msg,
                style = MaterialTheme.typography.bodySmall,
                color = ShopPrimaryDark,
                modifier = Modifier.padding(bottom = 8.dp),
            )
        }

        // ── تصویر شاخص ──
        SectionRow(title = "تصویر شاخص")
        FeaturedImageBox(
            localBitmap = localBitmap,
            imageId = imageId,
            imageUrl = imageUrl,
            uploadingImage = uploadingImage,
            onRemove = { imageId = null; imageUrl = null; localBitmap = null; selectedTags.clear(); draftDirty = true },
            onPick = { pickImageFromGallery() },
        )

        // ── اطلاعات اصلی ──
        SectionRow(title = "اطلاعات اصلی")

        OutlinedTextField(
            value = name,
            onValueChange = { name = it; draftDirty = true },
            label = { Text("نام محصول *") },
            placeholder = { Text("مثلاً: تیشرت مردانه") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        OutlinedTextField(
            value = description,
            onValueChange = { description = it; draftDirty = true },
            label = { Text("توضیحات کامل") },
            placeholder = { Text("توضیحات محصول برای صفحه فروشگاه") },
            minLines = 3,
            maxLines = 6,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        OutlinedTextField(
            value = shortDescription,
            onValueChange = { shortDescription = it; draftDirty = true },
            label = { Text("توضیح کوتاه") },
            placeholder = { Text("خلاصه‌ای از محصول") },
            minLines = 2,
            maxLines = 3,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        // ── قیمت ──
        SectionRow(title = "قیمت", modifier = Modifier.padding(top = 14.dp))

        OutlinedTextField(
            value = regularPrice,
            onValueChange = { regularPrice = it; draftDirty = true },
            label = { Text("قیمت اصلی (تومان)") },
            placeholder = { Text("مثلاً: 990000") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        OutlinedTextField(
            value = salePrice,
            onValueChange = { salePrice = it; draftDirty = true },
            label = { Text("قیمت حراجی (تومان)") },
            placeholder = { Text("خالی = بدون حراج") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        // ── موجودی ──
        SectionRow(title = "موجودی", modifier = Modifier.padding(top = 14.dp))

        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "مدیریت موجودی",
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.weight(1f),
            )
            OutlinedButton(
                onClick = { manageStock = !manageStock; draftDirty = true },
                shape = RoundedCornerShape(50),
                border = BorderStroke(1.5.dp, if (manageStock) ShopPrimary else ShopLine),
                colors = ButtonDefaults.outlinedButtonColors(
                    contentColor = if (manageStock) ShopPrimaryDark else ShopMuted,
                ),
                contentPadding = androidx.compose.foundation.layout.PaddingValues(
                    horizontal = 14.dp, vertical = 6.dp,
                ),
            ) {
                Text(
                    if (manageStock) "فعال" else "غیرفعال",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.ExtraBold,
                )
            }
        }

        if (manageStock) {
            OutlinedTextField(
                value = stockQuantity,
                onValueChange = { stockQuantity = it; draftDirty = true },
                label = { Text("تعداد موجود") },
                placeholder = { Text("مثلاً: 50") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                shape = RoundedCornerShape(12.dp),
            )
        }

        OutlinedTextField(
            value = sku,
            onValueChange = { sku = it; draftDirty = true },
            label = { Text("کد SKU") },
            placeholder = { Text("مثلاً: TSHIRT-001") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(12.dp),
        )

        // ── وضعیت ──
        SectionRow(title = "وضعیت انتشار", modifier = Modifier.padding(top = 14.dp))

        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val statuses = listOf(
                "publish" to "منتشرشده",
                "draft" to "پیش‌نویس",
                "pending" to "در انتظار",
                "private" to "خصوصی",
            )
            statuses.forEach { (value, label) ->
                val selected = status == value
                OutlinedButton(
                    onClick = { status = value; draftDirty = true },
                    modifier = Modifier.weight(1f),
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(
                        1.5.dp,
                        if (selected) ShopPrimary else ShopLine,
                    ),
                    colors = ButtonDefaults.outlinedButtonColors(
                        contentColor = if (selected) ShopPrimaryDark else ShopMuted,
                    ),
                    contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = 8.dp),
                ) {
                    Text(
                        label,
                        fontSize = 11.sp,
                        fontWeight = if (selected) FontWeight.ExtraBold else FontWeight.Normal,
                    )
                }
            }
        }

        // ── وزن و ابعاد ──
        SectionRow(title = "وزن و ابعاد", modifier = Modifier.padding(top = 14.dp))
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = weight,
                onValueChange = { weight = it; draftDirty = true },
                label = { Text("وزن") },
                placeholder = { Text("مثلاً: 0.5") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                value = height,
                onValueChange = { height = it; draftDirty = true },
                label = { Text("ارتفاع") },
                placeholder = { Text("مثلاً: 30") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
        }
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = width,
                onValueChange = { width = it; draftDirty = true },
                label = { Text("عرض") },
                placeholder = { Text("مثلاً: 20") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                value = length,
                onValueChange = { length = it; draftDirty = true },
                label = { Text("طول") },
                placeholder = { Text("مثلاً: 40") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
        }

        // ── وضعیتestock (quando manage_stock غیرفعال) ──
        if (!manageStock) {
            Text("وضعیت موجودی", style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(top = 10.dp))
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf(
                    "instock" to "موجود",
                    "outofstock" to "ناموجود",
                    "onbackorder" to "پیش‌سفارش",
                ).forEach { (value, label) ->
                    val selected = stockStatus == value
                    OutlinedButton(
                        onClick = { stockStatus = value; draftDirty = true },
                        modifier = Modifier.weight(1f),
                        shape = RoundedCornerShape(10.dp),
                        border = BorderStroke(
                            1.5.dp,
                            if (selected) ShopPrimary else ShopLine,
                        ),
                        colors = ButtonDefaults.outlinedButtonColors(
                            contentColor = if (selected) ShopPrimaryDark else ShopMuted,
                        ),
                        contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = 8.dp),
                    ) {
                        Text(
                            label,
                            fontSize = 11.sp,
                            fontWeight = if (selected) FontWeight.ExtraBold else FontWeight.Normal,
                        )
                    }
                }
            }
        }

        // ── دسته‌بندی‌ها ──
        SectionRow(title = "دسته‌بندی‌ها", modifier = Modifier.padding(top = 14.dp))
        CategoryChips(
            categories = categories,
            selectedIds = categories.map { it.id }.toSet(),
            onToggle = { id ->
                // toggle logic: if already selected → remove, else add
                if (categories.any { it.id == id }) {
                    // remove: rebuild without this id
                    categories = categories.filter { it.id != id }
                } else {
                    categories = categories + Category(id = id, name = categories.firstOrNull { it.id == id }?.name ?: "")
                }
                draftDirty = true
            },
        )

        // ── برچسب‌ها ──
        SectionRow(title = "برچسب‌ها", modifier = Modifier.padding(top = 14.dp))
        TagsInput()

        // ── دکمه‌ها ──
        Spacer(modifier = Modifier.height(20.dp))

        PrimaryButton(
            text = if (saving) "در حال ذخیره…" else if (isCreate) "ساخت محصول" else "ذخیره تغییرات",
            enabled = !saving && storeId != null && name.isNotBlank(),
            onClick = { save() },
        )

        OutlinedButton(
            onClick = onBack,
            enabled = !saving,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("انصراف", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }

        // ── دیالوگ تأیید (approval gate) ──
        if (pendingApproval != null) {
            androidx.compose.material3.AlertDialog(
                onDismissRequest = { pendingApproval = null },
                title = { Text("تأیید عملیات", fontWeight = FontWeight.ExtraBold) },
                text = {
                    Text(
                        if (isCreate)
                            "ساخت محصول جدید نیاز به affirmed دارد. آیا مطمئن هستید؟"
                        else
                            "ذخیره تغییرات محصول نیاز به affirmed دارد. آیا مطمئن هستید؟",
                    )
                },
                confirmButton = {
                    OutlinedButton(
                        onClick = { confirmSave() },
                        enabled = !saving,
                        shape = RoundedCornerShape(10.dp),
                        border = BorderStroke(1.5.dp, ShopPrimary),
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                    ) {
                        Text("تأیید و ذخیره", fontWeight = FontWeight.ExtraBold)
                    }
                },
                dismissButton = {
                    OutlinedButton(
                        onClick = { pendingApproval = null },
                        enabled = !saving,
                        shape = RoundedCornerShape(10.dp),
                    ) {
                        Text("انصراف")
                    }
                },
            )
        }

        Note(
            text = "🔐 نوشتن محصول از گیت تأیید دو مرحله‌ای عبور می‌کند.",
            modifier = Modifier.padding(top = 12.dp),
        )
    }
}