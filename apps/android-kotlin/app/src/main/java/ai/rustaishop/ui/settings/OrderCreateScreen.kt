package ai.rustaishop.ui.settings

import androidx.compose.foundation.KeyboardActions
import androidx.compose.foundation.KeyboardOptions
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
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.keyboardImeAction
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.LenientLongSerializer
import ai.rustaishop.core.Order
import ai.rustaishop.core.Product
import ai.rustaishop.core.StringOrNumberSerializer
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopInput
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Manual new-order screen.
 *
 * Fields: billing name (first+last), email, phone, full address;
 * a product picker with quantity stepper; live total parsed from string prices;
 * customer note.
 *
 * Writes via store.orders.create and then passes through the hosts
 * two-step approval gate (mint -> confirm -> onCreated()).
 *
 * Validation: at least one line item and a last name are required.
 */
@Composable
fun OrderCreateScreen(
    client: ApiClient,
    onBack: () -> Unit,
    onCreated: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()

    var loading by remember { mutableStateOf(false) }
    var errorFa by remember { mutableStateOf[String?](null) }
    var noticeFa by remember { mutableStateOf[String?](null) }
    var storeId by remember { mutableStateOf[String?](null) }
    var pendingApproval by remember { mutableStateOf[ai.rustaishop.core.ApprovalRequest?](null) }

    /** Form fields */
    var name by remember { mutableStateOf("") }
    var familyName by remember { mutableStateOf("") }
    var email by remember { mutableStateOf("") }
    var phone by remember { mutableStateOf("") }
    var address1 by remember { mutableStateOf("") }
    var city by remember { mutableStateOf("") }
    var postcode by remember { mutableStateOf("") }
    var note by remember { mutableStateOf("") }
    var saveError by remember { mutableStateOf[String?](null) }

    /** Product picker state */
    var productId by remember { mutableStateOf(0L) }
    var productQuery by remember { mutableStateOf("") }
    var productLoading by remember { mutableStateOf(true) }
    var products by remember { mutableStateOf[List[Product]](emptyList()) }
    var selectedItems by remember { mutableStateOf[List[ItemEntry]](emptyList()) }
    var draftDirty by remember { mutableStateOf(false) }

    /** Live total in tomans */
    var liveTotal by remember { mutableStateOf(0L) }

    val perPage = 20
    val minQuantity = 1L
    val maxQuantity = 99L

    /** Live total updater: sum of (price x qty) where prices are strings like "990000" */
    fun recomputeTotal() {
        var sum = 0L
        for (it in selectedItems) {
            val priceStr = (it.product.price.ifBlank { it.product.regular_price }.ifBlank { it.product.price })
                .replace("\\u200c", "").replace(" ", "")
            val n = priceStr.toLongOrNull() ?: 0L
            sum += n * it.quantity
        }
        liveTotal = sum
    }

    fun addProductToOrder(product: Product, qty: Long) {
        var found = false
        var updated = selectedItems.map { entry ->
            if (entry.product.id == product.id) {
                found = true
                entry.copy(quantity = entry.quantity + qty)
            } else entry
        }
        if (!found) {
            selectedItems = selectedItems + ItemEntry(
                product = product,
                quantity = qty,
            )
        }
        recomputeTotal()
    }

    fun removeItem(idx: Int) {
        selectedItems = selectedItems.filter { it != selectedItems[idx] }
        recomputeTotal()
    }

    /** Load products once. */
    LaunchedEffect(Unit) {
        val id = storeId ?: return
        scope.launch {
            productLoading = true
            when (val result = client.call(
                tool = "store.products.list",
                input = buildJsonObject { put("per_page", perPage) },
                serializer = ListSerializer(Product.serializer()),
                plugin = id,
            )) {
                is CallResult.Ok -> {
                    products = result.value
                    productLoading = false
                }
                is CallResult.Error -> {
                    errorFa = result.messageFa
                    productLoading = false
                }
                is CallResult.ApprovalRequired -> productLoading = false
            }
        }
    }

    /** OutlinedTextField wrapper with error support. */
    fun outlinedField(
        label: String,
        value: String,
        onValueChange: (String) -> Unit,
        placeholder: String,
        keyboardType: KeyboardType = KeyboardType.Text,
        singleLine: Boolean = true,
    ) {
        OutlinedTextField(
            value = value,
            onValueChange = onValueChange,
            label = { Text(label) },
            placeholder = { Text(placeholder) },
            keyboardType = keyboardType,
            singleLine = singleLine,
            keyboardActions = KeyboardActions(onSearch = {}),
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(12.dp),
        )
    }

    /** Filter products as the user types. */
    val filteredProducts: List<Product> = products.filter {
        productQuery.isBlank() || product.name.contains(productQuery, ignoreCase = true)
    }

    /** Render a single chosen item row. */
    fun renderChosenItem(entry: ItemEntry, idx: Int) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                entry.product.name,
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Bold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(0.7f),
            )
            Text(
                "\\u00d7" + entry.quantity.toString(),
                style = MaterialTheme.typography.bodySmall,
                color = ShopMuted,
                modifier = Modifier.weight(0.15f),
            )
            OutlinedButton(
                onClick = { removeItem(idx) },
                shape = RoundedCornerShape(8.dp),
                border = androidx.compose.foundation.BorderStroke(1.dp, ShopMuted),
                colors = androidx.compose.material3.ButtonDefaults.outlinedButtonColors(
                    contentColor = ShopMuted,
                ),
            ) {
                Text("\\u0647\\u0645\\u0642", fontSize = 9.sp, fontWeight = FontWeight.Normal)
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

        Column(
            modifier = Modifier.padding(top = 4.dp, bottom = 8.dp),
        ) {
            Text(
                "سفارش جدید",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.ExtraBold,
                color = ShopPrimaryDark,
            )
            Text(
                "افزودن محصولات و ثبت سفارش",
                style = MaterialTheme.typography.bodySmall,
                color = ShopMuted,
            )
        }

        SectionRow(title = "اطلاعات Bill")
        {
            OutlinedTextField(
                label = { Text("نام") },
                value = name,
                onValueChange = { name = it; draftDirty = true },
                placeholder = { Text("نام") },
                keyboardType = KeyboardType.Text,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                label = { Text("اسم خانوادگی") },
                value = familyName,
                onValueChange = { familyName = it; draftDirty = true },
                placeholder = { Text("اسم خانوادگی") },
                keyboardType = KeyboardType.Text,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                label = { Text("ایمیل") },
                value = email,
                onValueChange = { email = it; draftDirty = true },
                placeholder = { Text("ایمیل") },
                keyboardType = KeyboardType.Email,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                label = { Text("تلفن") },
                value = phone,
                onValueChange = { phone = it; draftDirty = true },
                placeholder = { Text("تلفن") },
                keyboardType = KeyboardType.Phone,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
        }

        SectionRow(title = "آدرس Bill")
        {
            OutlinedTextField(
                label = { Text("آدرس۱") },
                value = address1,
                onValueChange = { address1 = it; draftDirty = true },
                placeholder = { Text("آدرس۱") },
                keyboardType = KeyboardType.Text,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                label = { Text("شهر") },
                value = city,
                onValueChange = { city = it; draftDirty = true },
                placeholder = { Text("شهر") },
                keyboardType = KeyboardType.Text,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedTextField(
                label = { Text("کد پستی") },
                value = postcode,
                onValueChange = { postcode = it; draftDirty = true },
                placeholder = { Text("کد پستی") },
                keyboardType = KeyboardType.Number,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
        }

        SectionRow(title = "یادداشت")
        {
            OutlinedTextField(
                label = { Text("یادداشت سفارش") },
                value = note,
                onValueChange = { note = it; draftDirty = true },
                placeholder = { Text("یادداشت سفارش") },
                keyboardType = KeyboardType.Text,
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
        }

        SectionRow(title = "محصول")
        {
            OutlinedTextField(
                value = productQuery,
                onValueChange = { productQuery = it; draftDirty = true },
                label = { Text("جستجوی محصول") },
                placeholder = { Text("جستجوی محصول") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            OutlinedButton(
                onClick = { /* trigger product load if empty */ },
                shape = RoundedCornerShape(12.dp),
                border = androidx.compose.foundation.BorderStroke(1.dp, ShopInput),
                colors = androidx.compose.material3.ButtonDefaults.outlinedButtonColors(
                    contentColor = ShopPrimary,
                ),
            ) {
                Text("انتخاب", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
            }
            if (productLoading) {
                Text("در حال بارگذاری...", style = MaterialTheme.typography.bodySmall, color = ShopMuted)
            } else {
                val filtered = products.filter { productQuery.isBlank() || product.name.contains(productQuery, ignoreCase = true) }
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    filtered.forEach { product ->
                        OutlinedButton(
                            onClick = { addProductToOrder(product, 1) },
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(8.dp),
                            border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
                            colors = androidx.compose.material3.ButtonDefaults.outlinedButtonColors(
                                contentColor = ShopPrimary,
                            ),
                        ) {
                            Text(product.name + " - " + product.price .. " تومان", fontSize = 10.sp)
                        }
                    }
                }
            }
        }

        SectionRow(title = "اخر")
        {
            Text("جمع pozostał: " + liveTotal.toString(), style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
            OutlinedButton(
                onClick = {
                    if (liveTotal > 0L && familyName.isNotBlank()) {
                        val input = buildJsonObject {
                            put("line_items", buildJsonArray {
                                for (item <- selectedItems) {
                                    put(buildJsonObject {
                                        put("product_id", item.product.id)
                                        put("quantity", item.quantity)
                                    })
                                }
                            })
                            put("billing", buildJsonObject {
                                put("first_name", name)
                                put("last_name", familyName)
                                put("email", email)
                                put("phone", phone)
                                put("address_1", address1)
                                put("city", city)
                                put("postcode", postcode)
                            })
                            put("customer_note", note)
                        }
                        client.call(tool = "store.orders.create", input = input, serializer = Order.serializer())
                    }
                },
                enabled = !loading,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            ) {
                if (loading) {
                    Text("در حال ثبت...", style = MaterialTheme.typography.bodyMedium)
                } else {
                    Text("ثبت سفارش", fontWeight = FontWeight.ExtraBold, fontSize = 14.sp)
                }
            }
        }
    }
}
