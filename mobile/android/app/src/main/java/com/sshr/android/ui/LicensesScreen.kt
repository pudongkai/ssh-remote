package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp

private val FILES = listOf("licenses/overview.txt", "licenses/rust.txt", "licenses/apache-2.0.txt")

@Composable
fun LicensesScreen(onBack: () -> Unit) {
    BackHandler(onBack = onBack)
    val assets = LocalContext.current.assets
    val paragraphs = remember {
        FILES.flatMap { name -> assets.open(name).bufferedReader().use { it.readText() }.trim('\n').split(Regex("\n\\s*\n")) }
    }
    Page("开源许可", onBack) { padding ->
        LazyColumn(
            Modifier.fillMaxSize().padding(padding),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(paragraphs) { Text(it, style = MaterialTheme.typography.bodySmall) }
        }
    }
}
