package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.ui.theme.ShopAmber
import ai.rustaishop.ui.theme.ShopAmberBg
import ai.rustaishop.ui.theme.ShopAmberLine
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopSuccess
import ai.rustaishop.ui.theme.ShopSuccessBg
import ai.rustaishop.ui.theme.ShopWarningBg

/**
 * Shared bits of the quick-settings sub-pages (design `04-settings-quick`
 * and `05-settings-full`): the section heading, the amber note, the two
 * button styles, the status pill and the back row.
 *
 * They live here rather than in each screen so a page added later looks
 * like the ones already built instead of re-deriving the same styles.
 */

/** `› بازگشت` — the back affordance every sub-page opens with. */
@Composable
internal fun BackRow(onBack: () -> Unit, modifier: Modifier = Modifier) {
    Text(
        "› بازگشت",
        style = MaterialTheme.typography.labelLarge,
        fontWeight = FontWeight.ExtraBold,
        color = ShopPrimaryDark,
        modifier = modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onBack)
            .padding(vertical = 4.dp),
    )
}

/** `.sec`: the small blue section heading, with an optional trailing slot. */
@Composable
internal fun SectionRow(
    title: String,
    modifier: Modifier = Modifier,
    action: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier = modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            title,
            fontSize = 12.sp,
            fontWeight = FontWeight.ExtraBold,
            color = ShopPrimaryDark,
            modifier = Modifier.weight(1f),
        )
        action?.invoke()
    }
}

/**
 * `.st`: the status pill. [tone] picks the palette — the same three the
 * mockups use (`st-on` / `st-off` / `st-amber`).
 */
internal enum class PillTone { On, Off, Amber }

@Composable
internal fun PillBadge(text: String, tone: PillTone, modifier: Modifier = Modifier) {
    val (background, foreground) = when (tone) {
        PillTone.On -> ShopSuccessBg to ShopSuccess
        PillTone.Off -> ShopChip to ShopPrimaryDark
        PillTone.Amber -> ShopWarningBg to ShopAmber
    }
    Surface(modifier = modifier, shape = RoundedCornerShape(50), color = background) {
        Text(
            text,
            fontSize = 9.5.sp,
            fontWeight = FontWeight.Bold,
            color = foreground,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp),
        )
    }
}

/** `.note`: the amber callout under a settings block. */
@Composable
internal fun Note(text: String, modifier: Modifier = Modifier) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        color = ShopAmberBg,
        border = BorderStroke(1.dp, ShopAmberLine),
    ) {
        Text(
            text,
            fontSize = 10.5.sp,
            color = ShopAmber,
            lineHeight = 19.sp,
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
        )
    }
}

/**
 * `.seg`: the segmented choice used for تم and اندازهٔ متن (and later for
 * the agent's access mode). One of [options] is always selected, so the
 * control never sits in an ambiguous state.
 */
@Composable
internal fun Seg(
    options: List<String>,
    selectedIndex: Int,
    onSelect: (Int) -> Unit,
    modifier: Modifier = Modifier,
    /**
     * `false` renders the control in place but inert. A setting with no
     * route behind it still has to be visible — hiding it would leave the
     * page silently incomplete — but it must not look tappable.
     */
    enabled: Boolean = true,
) {
    Row(
        modifier = modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        options.forEachIndexed { index, label ->
            val on = index == selectedIndex
            Box(
                modifier = Modifier
                    .weight(1f)
                    .clip(RoundedCornerShape(12.dp))
                    .background(
                        when {
                            !enabled -> MaterialTheme.colorScheme.surfaceContainer
                            on -> ShopPrimary
                            else -> MaterialTheme.colorScheme.surface
                        },
                    )
                    .border(
                        1.5.dp,
                        when {
                            !enabled -> ShopLine
                            on -> ShopPrimary
                            else -> ShopLine
                        },
                        RoundedCornerShape(12.dp),
                    )
                    .then(if (enabled) Modifier.clickable { onSelect(index) } else Modifier)
                    .padding(vertical = 8.dp, horizontal = 4.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    label,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.Bold,
                    color = when {
                        !enabled -> ShopMuted
                        on -> Color.White
                        else -> ShopMuted
                    },
                )
            }
        }
    }
}

/**
 * `.btnp`: the gradient primary button.
 *
 * Disabled it goes flat grey rather than vanishing, so a control that has
 * no backend yet still reads as a control — and the reason sits next to it.
 */
@Composable
internal fun PrimaryButton(
    text: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    Box(
        modifier = modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(
                if (enabled) {
                    Brush.horizontalGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan))
                } else {
                    Brush.horizontalGradient(listOf(ShopMuted, ShopMuted))
                },
            )
            .clickable(enabled = enabled, onClick = onClick)
            .padding(vertical = 11.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text,
            fontSize = 12.sp,
            fontWeight = FontWeight.ExtraBold,
            color = if (enabled) Color.White else Color.White.copy(alpha = 0.85f),
        )
    }
}
