package ai.rustaishop.ui.shop

import android.content.Context
import android.graphics.Color as AndroidColor
import android.graphics.Paint
import android.graphics.pdf.PdfDocument
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import ai.rustaishop.core.Order
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive

/** One invoice row, parsed from a WooCommerce `line_items` element. */
private data class InvoiceLine(
    val sku: String,
    val name: String,
    val quantity: Long,
    val unitPrice: String,
    val total: String,
)

private fun parseInvoiceLines(order: Order): List<InvoiceLine> = order.line_items.map { element ->
    val obj = element as? JsonObject
    fun field(key: String) = obj?.get(key)?.jsonPrimitive?.contentOrNull
    InvoiceLine(
        sku = field("sku").orEmpty(),
        name = field("name").orEmpty(),
        quantity = field("quantity")?.toLongOrNull() ?: 0L,
        unitPrice = field("price").orEmpty(),
        total = field("total").orEmpty(),
    )
}

/** Shipping cost of the order: `shipping_total`, else the first line's total. */
private fun invoiceShipping(order: Order): String {
    if (order.shipping_total.isNotBlank() && order.shipping_total != "0") return order.shipping_total
    val first = order.shipping_lines.firstOrNull() as? JsonObject
    return first?.get("total")?.jsonPrimitive?.contentOrNull.orEmpty()
}

/** Money as `۱٬۲۳۴ تومان` when the raw value is a plain number. */
private fun moneyLabel(raw: String): String {
    val n = raw.toDoubleOrNull()?.toLong() ?: return raw.ifBlank { "—" }
    return "${formatFaNumber(n)} تومان"
}

private fun buyerNameOf(order: Order): String {
    val billing = order.billing ?: return "—"
    val name = listOfNotNull(
        billing.first_name.takeIf(String::isNotBlank),
        billing.last_name.takeIf(String::isNotBlank),
    ).joinToString(" ")
    return name.ifBlank { "—" }
}

/**
 * Sales invoice of one order: buyer, line items (code / name / qty /
 * unit price / total), shipping and the grand total, plus a download
 * that writes a real PDF through the system save picker.
 */
@Composable
fun InvoiceScreen(
    order: Order,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val lines = remember(order) { parseInvoiceLines(order) }
    var downloadNote by remember { mutableStateOf<String?>(null) }

    val pdfLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("application/pdf"),
    ) { uri ->
        if (uri != null) {
            downloadNote = if (writeInvoicePdf(context, order, lines, uri)) {
                "✅ فاکتور ذخیره شد."
            } else {
                "❌ ذخیرهٔ فاکتور ممکن نشد."
            }
        }
    }

    Column(modifier.fillMaxSize().padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "برگرد") }
            Text(
                "فاکتور فروش #${order.number ?: order.id}",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.Bold,
                modifier = Modifier.weight(1f),
            )
        }

        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // ── خریدار ──
            Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("خریدار", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
                    InvoiceKV("نام", buyerNameOf(order))
                    order.billing?.phone?.takeIf(String::isNotBlank)?.let { InvoiceKV("تلفن", it) }
                    order.billing?.address_line?.takeIf(String::isNotBlank)?.let { InvoiceKV("آدرس", it) }
                    order.billing?.email?.takeIf(String::isNotBlank)?.let { InvoiceKV("ایمیل", it) }
                    InvoiceKV("تاریخ", order.date_created?.take(10) ?: "—")
                }
            }

            // ── اقلام ──
            Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("اقلام", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        InvoiceHead("کد کالا", 1.2f)
                        InvoiceHead("نام کالا", 2.6f)
                        InvoiceHead("تعداد", 0.8f)
                        InvoiceHead("قیمت واحد", 1.4f)
                        InvoiceHead("قیمت کل", 1.4f)
                    }
                    if (lines.isEmpty()) {
                        Text("اقلامی ثبت نشده است.", style = MaterialTheme.typography.bodySmall, color = ShopMuted)
                    }
                    lines.forEach { line ->
                        Row(
                            Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            InvoiceCell(line.sku.ifBlank { "—" }, 1.2f)
                            InvoiceCell(line.name, 2.6f)
                            InvoiceCell(line.quantity.toString(), 0.8f)
                            InvoiceCell(moneyLabel(line.unitPrice), 1.4f)
                            InvoiceCell(moneyLabel(line.total), 1.4f, bold = true)
                        }
                    }
                }
            }

            // ── جمع‌ها ──
            Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    InvoiceKV("هزینه ارسال", moneyLabel(invoiceShipping(order)))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("جمع کل", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
                        Text(
                            moneyLabel(order.total),
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.ExtraBold,
                            color = ShopPrimary,
                        )
                    }
                }
            }

            OutlinedButton(
                onClick = {
                    downloadNote = null
                    pdfLauncher.launch("invoice-${order.number ?: order.id}.pdf")
                },
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text("⬇ دانلود فاکتور (PDF)")
            }
            downloadNote?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun InvoiceKV(label: String, value: String) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, style = MaterialTheme.typography.bodySmall, color = ShopMuted, modifier = Modifier.weight(1f))
        Text(value, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold, modifier = Modifier.weight(2.4f))
    }
}

@Composable
private fun RowScope.InvoiceHead(text: String, weight: Float) {
    Text(
        text,
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.Bold,
        color = ShopMuted,
        modifier = Modifier.weight(weight),
        maxLines = 1,
    )
}

@Composable
private fun RowScope.InvoiceCell(text: String, weight: Float, bold: Boolean = false) {
    Text(
        text,
        style = MaterialTheme.typography.labelSmall,
        fontWeight = if (bold) FontWeight.Bold else FontWeight.Normal,
        modifier = Modifier.weight(weight),
        maxLines = 2,
    )
}

// ---------------------------------------------------------------- PDF

/**
 * Render the invoice onto an A4 page and write it to [uri]. The layout is
 * hand-placed (right-aligned columns) so the RTL table does not depend on
 * the text measuring of the recording canvas.
 */
private fun writeInvoicePdf(context: Context, order: Order, lines: List<InvoiceLine>, uri: Uri): Boolean = runCatching {
    val pageWidth = 595   // A4 at 72 dpi
    val pageHeight = 842
    val margin = 40f
    val contentRight = pageWidth - margin

    val titlePaint = Paint().apply {
        textSize = 18f
        isFakeBoldText = true
        textAlign = Paint.Align.CENTER
        color = AndroidColor.BLACK
    }
    val subPaint = Paint().apply {
        textSize = 11f
        textAlign = Paint.Align.CENTER
        color = AndroidColor.DKGRAY
    }
    val labelPaint = Paint().apply {
        textSize = 11f
        textAlign = Paint.Align.RIGHT
        color = AndroidColor.BLACK
    }
    val headPaint = Paint().apply {
        textSize = 11f
        isFakeBoldText = true
        textAlign = Paint.Align.RIGHT
        color = AndroidColor.DKGRAY
    }
    val totalPaint = Paint().apply {
        textSize = 13f
        isFakeBoldText = true
        textAlign = Paint.Align.RIGHT
        color = AndroidColor.BLACK
    }

    val pdf = PdfDocument()
    val page = pdf.startPage(PdfDocument.PageInfo.Builder(pageWidth, pageHeight, 1).create())
    val canvas = page.canvas

    // Column right edges: sku | name | qty | unit | total (sums to content width).
    val skuX = margin + 105f
    val nameX = skuX + 170f
    val qtyX = nameX + 55f
    val unitX = qtyX + 95f
    val totalX = unitX + 90f

    var y = 64f
    canvas.drawText("فاکتور فروش", pageWidth / 2f, y, titlePaint)
    y += 18f
    canvas.drawText("شماره سفارش: #${order.number ?: order.id}", pageWidth / 2f, y, subPaint)
    y += 16f
    canvas.drawText(order.date_created?.take(10) ?: "", pageWidth / 2f, y, subPaint)

    // Buyer block, right-aligned.
    y += 34f
    fun line(text: String, paint: Paint = labelPaint) {
        y += 16f
        canvas.drawText(text, contentRight, y, paint)
    }
    canvas.drawText("خریدار", contentRight, y, headPaint)
    line("نام: ${buyerNameOf(order)}")
    order.billing?.phone?.takeIf(String::isNotBlank)?.let { line("تلفن: $it") }
    order.billing?.address_line?.takeIf(String::isNotBlank)?.let { line("آدرس: $it") }

    // Table.
    y += 30f
    canvas.drawLine(margin, y, contentRight, y, Paint().apply { strokeWidth = 1f; color = AndroidColor.GRAY })
    y += 6f
    canvas.drawText("کد کالا", skuX, y, headPaint)
    canvas.drawText("نام کالا", nameX, y, headPaint)
    canvas.drawText("تعداد", qtyX, y, headPaint)
    canvas.drawText("قیمت واحد", unitX, y, headPaint)
    canvas.drawText("قیمت کل", totalX, y, headPaint)
    y += 8f
    canvas.drawLine(margin, y, contentRight, y, Paint().apply { strokeWidth = 1f; color = AndroidColor.GRAY })

    fun clip(text: String, max: Int): String =
        if (text.length <= max) text else text.take(max - 1) + "…"

    lines.forEach { item ->
        y += 18f
        canvas.drawText(clip(item.sku.ifBlank { "—" }, 14), skuX, y, labelPaint)
        canvas.drawText(clip(item.name, 26), nameX, y, labelPaint)
        canvas.drawText(item.quantity.toString(), qtyX, y, labelPaint)
        canvas.drawText(moneyLabel(item.unitPrice), unitX, y, labelPaint)
        canvas.drawText(moneyLabel(item.total), totalX, y, labelPaint)
    }

    // Totals.
    y += 24f
    canvas.drawLine(margin, y, contentRight, y, Paint().apply { strokeWidth = 1f; color = AndroidColor.GRAY })
    y += 20f
    canvas.drawText("هزینه ارسال", contentRight, y, labelPaint)
    canvas.drawText(moneyLabel(invoiceShipping(order)), totalX, y, labelPaint)
    y += 26f
    canvas.drawText("جمع کل", contentRight, y, totalPaint)
    canvas.drawText(moneyLabel(order.total), totalX, y, totalPaint)

    pdf.finishPage(page)
    context.contentResolver.openOutputStream(uri)?.use { out -> pdf.writeTo(out) } ?: throw IllegalStateException("no stream")
    pdf.close()
    true
}.getOrDefault(false)
