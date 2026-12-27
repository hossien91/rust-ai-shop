package ai.rustaishop.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ButtonDefaults

/**
 * Frame D of `design/screens/05-settings-full.html`: agent behaviour.
 *
 * Every control here is drawn disabled, and each says why, because none of
 * them has a route behind it yet: the access mode is chosen in the composer
 * but nothing reads it back, the approval gate applies to *every* write tool
 * with no per-severity policy, and the agent plugin exposes `memory.get` /
 * `memory.set` but no way to clear a session.
 *
 * The approval description is the one thing stated as fact rather than
 * aspiration, because `Approvals` really does mint a single-use token bound
 * to the hash of `(tool, input)` and refuses the call if the arguments
 * change between display and execution.
 */
@Composable
fun AgentSettingsScreen(onBack: () -> Unit, modifier: Modifier = Modifier) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(title = "حالت دسترسی", modifier = Modifier.padding(top = 6.dp))
        // Disabled: the composer's access menu does not persist, so a
        // selection here would look saved and change nothing.
        Seg(
            options = listOf("🔓 کامل", "👁️ فقط‌خواندنی", "❓ بپرس"),
            selectedIndex = 0,
            onSelect = {},
            enabled = false,
            modifier = Modifier.padding(top = 6.dp),
        )
        Text(
            "این گزینه هنوز به رفتار وصل نیست: منوی دسترسی در چت انتخابش را ذخیره نمی‌کند و چیزی آن را نمی‌خواند.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 6.dp),
        )

        SectionRow(title = "سیاست تأیید", modifier = Modifier.padding(top = 16.dp))
        KvRow(label = "ابزارهای نوشتاری", value = "همیشه تأیید")
        KvRow(label = "تأیید خودکار (auto-approve)", value = "پیاده‌سازی نشده")

        Note(
            text = "تأیید با هش آرگومان انجام می‌شود (POST /call)؛ اگر آرگومان بین نمایش و اجرا عوض شود، اجرا متوقف می‌شود.",
            modifier = Modifier.padding(top = 12.dp),
        )

        OutlinedButton(
            onClick = {},
            enabled = false,
            modifier = Modifier.fillMaxWidth().padding(top = 14.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("پاک‌کردن حافظهٔ نشست", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }
        Text(
            "افزونهٔ agent فقط memory.get و memory.set دارد؛ پاک‌سازی نشست ابزار ندارد.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 6.dp),
        )

        PrimaryButton(
            text = "ذخیره تنظیمات دسترسی",
            modifier = Modifier.padding(top = 14.dp),
            enabled = false,
            onClick = {},
        )
        Text(
            "چیزی برای ذخیره وجود ندارد تا وقتی سطح دسترسی به رفتار وصل شود.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 6.dp),
        )
    }
}
