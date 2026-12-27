package ai.rustaishop.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopPrimaryDark

enum class ShopTab(val label: String) {
    Chat("چت"),
    Shop("فروشگاه"),
    Assistant("دستیار"),
}

@Composable
fun TopBar(
    selectedTab: ShopTab,
    onTabSelected: (ShopTab) -> Unit,
    modifier: Modifier = Modifier,
    onMenuClick: () -> Unit = {},
    onMoreClick: () -> Unit = {},
    healthLabel: String? = null,
    modelLabel: String? = null,
) {
    val brush = Brush.horizontalGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan))
    Column(
        modifier = modifier.fillMaxWidth().background(brush).padding(horizontal = 10.dp, vertical = 8.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onMenuClick, modifier = Modifier.size(34.dp)) {
                Icon(Icons.Filled.Menu, contentDescription = "منو", tint = Color.White)
            }
            Row(
                modifier = Modifier.weight(1f).fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(Color.White.copy(alpha = 0.14f)).padding(3.dp),
                horizontalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                ShopTab.entries.forEach { tab ->
                    val selected = tab == selectedTab
                    Box(
                        modifier = Modifier.weight(1f).clip(RoundedCornerShape(9.dp))
                            .background(if (selected) Color.White else Color.Transparent)
                            .clickable { onTabSelected(tab) }
                            .padding(vertical = 7.dp, horizontal = 4.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            tab.label,
                            style = MaterialTheme.typography.labelLarge,
                            fontWeight = FontWeight.Bold,
                            color = if (selected) ShopPrimaryDark else Color(0xFFEAF2FF),
                        )
                    }
                }
            }
            IconButton(onClick = onMoreClick, modifier = Modifier.size(34.dp)) {
                Icon(Icons.Filled.MoreVert, contentDescription = "بیشتر", tint = Color.White)
            }
        }
        if (healthLabel != null || modelLabel != null) {
            Row(Modifier.padding(top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                if (healthLabel != null) {
                    Text(healthLabel, style = MaterialTheme.typography.labelSmall, color = Color.White.copy(alpha = 0.95f))
                }
                if (modelLabel != null) {
                    Row(Modifier.padding(start = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Filled.SmartToy, contentDescription = null, tint = Color.White, modifier = Modifier.size(14.dp))
                        Text(modelLabel, style = MaterialTheme.typography.labelSmall, color = Color.White, modifier = Modifier.padding(start = 4.dp))
                    }
                }
            }
        }
    }
}

@Preview(name = "TopBar light", showBackground = true, widthDp = 390)
@Composable
private fun TopBarLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        TopBar(selectedTab = ShopTab.Chat, onTabSelected = {}, healthLabel = "● متصل", modelLabel = "qwen4-35b")
    }
}

@Preview(name = "TopBar dark", showBackground = true, widthDp = 390)
@Composable
private fun TopBarDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        TopBar(selectedTab = ShopTab.Shop, onTabSelected = {}, healthLabel = "● متصل", modelLabel = "qwen4-35b")
    }
}
