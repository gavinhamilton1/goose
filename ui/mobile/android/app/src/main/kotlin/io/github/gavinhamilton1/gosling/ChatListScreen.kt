package io.github.gavinhamilton1.gosling

import android.text.format.DateUtils
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import gosling.core.Chat

/** Every chat on the laptop, wherever it was started. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatListScreen(session: Session) {
    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(
                title = { Text("Chats") },
                navigationIcon = { LaptopMenu(session) },
                actions = { TextButton(onClick = session::startNewChat) { Text("New") } },
            )
        },
        bottomBar = {
            if (session.status !is Status.Connected) {
                Surface(color = MaterialTheme.colorScheme.surfaceContainer) {
                    Column(
                        Modifier.fillMaxWidth().navigationBarsPadding().padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) { Reconnect(session) }
                }
            }
        },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding)) {
            if (session.chats.isEmpty()) {
                NoChats(session, Modifier.align(Alignment.Center))
            }
            LazyColumn(Modifier.fillMaxSize()) {
                items(session.chats, key = { it.id }) { chat ->
                    ChatRow(chat) { session.open(chat) }
                    HorizontalDivider()
                }
                item {
                    LaunchedEffect(session.chats.size) { session.loadMoreChats() }
                }
            }
        }
    }
}

@Composable
private fun ChatRow(chat: Chat, open: () -> Unit) {
    val details = listOfNotNull(
        chat.folder.trimEnd('/').substringAfterLast('/').ifEmpty { null },
        chat.updatedAt?.let { DateUtils.getRelativeTimeSpanString(it * 1000).toString() },
    )
    ListItem(
        headlineContent = {
            Text(chat.name, maxLines = 2, overflow = TextOverflow.Ellipsis)
        },
        supportingContent = {
            Text(details.joinToString(" · "), maxLines = 1, overflow = TextOverflow.Ellipsis)
        },
        modifier = Modifier.clickable(onClick = open),
    )
}

@Composable
private fun NoChats(session: Session, modifier: Modifier) {
    if (session.isLoadingChats || session.status == Status.Connecting) {
        CircularProgressIndicator(modifier)
    } else if (session.status is Status.Connected) {
        Text(
            "No chats yet. Chats you start here or on your laptop appear in this list.",
            modifier.padding(32.dp),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
fun Reconnect(session: Session) {
    session.problem?.let { Problem(it) }
    val connecting = session.status == Status.Connecting
    Button(onClick = session::connect, enabled = !connecting) {
        Text(if (connecting) "Connecting…" else "Reconnect")
    }
}

@Composable
private fun LaptopMenu(session: Session) {
    var isOpen by remember { mutableStateOf(false) }
    var isForgetting by remember { mutableStateOf(false) }
    Box {
        TextButton(onClick = { isOpen = true }) { Text("Laptop") }
        DropdownMenu(expanded = isOpen, onDismissRequest = { isOpen = false }) {
            DropdownMenuItem(
                text = { Text(describe(session.status)) },
                onClick = {},
                enabled = false,
            )
            DropdownMenuItem(
                text = { Text("Forget this laptop") },
                onClick = {
                    isOpen = false
                    isForgetting = true
                },
            )
        }
    }
    if (isForgetting) {
        AlertDialog(
            onDismissRequest = { isForgetting = false },
            title = { Text("Forget this laptop?") },
            text = {
                Text("You'll need a new code to pair again. Remove this phone on the laptop too.")
            },
            confirmButton = {
                TextButton(onClick = {
                    isForgetting = false
                    session.forget()
                }) { Text("Forget") }
            },
            dismissButton = {
                TextButton(onClick = { isForgetting = false }) { Text("Cancel") }
            },
        )
    }
}
