package io.github.gavinhamilton1.gosling

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatScreen(session: Session) {
    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(
                title = { Text("goose") },
                navigationIcon = {
                    TextButton(
                        onClick = session::startNewChat,
                        enabled = session.items.isNotEmpty() && !session.isWorking &&
                            !session.isOpening,
                    ) { Text("New chat") }
                },
                actions = { LaptopMenu(session) },
            )
        },
        bottomBar = { Controls(session) },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)) {
            if (session.items.isEmpty() && !session.isOpening) {
                Empty(session.status, Modifier.align(Alignment.Center))
            } else {
                Conversation(session)
            }
        }
    }
}

@Composable
private fun Conversation(session: Session) {
    // Laid out from the bottom, so new text stays in view.
    LazyColumn(
        Modifier.fillMaxSize(),
        reverseLayout = true,
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp, Alignment.Bottom),
    ) {
        if (session.isOpening || (session.isWorking && session.approvals.isEmpty())) {
            item { CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp) }
        }
        items(session.items.asReversed()) { Item(it) }
    }
}

@Composable
private fun Item(item: ChatItem) {
    when (item.kind) {
        ChatItem.Kind.USER -> Box(
            Modifier.fillMaxWidth().padding(start = 48.dp),
            contentAlignment = Alignment.CenterEnd,
        ) {
            Surface(
                color = MaterialTheme.colorScheme.primaryContainer,
                shape = RoundedCornerShape(18.dp),
            ) { Text(item.text, Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) }
        }
        ChatItem.Kind.GOOSE -> SelectionContainer { Text(formatted(item.text)) }
        ChatItem.Kind.TOOL_RUNNING -> Tool("Running", item.text)
        ChatItem.Kind.TOOL_SUCCEEDED -> Tool("Done", item.text)
        ChatItem.Kind.TOOL_FAILED -> Tool("Failed", item.text)
        ChatItem.Kind.NOTICE -> Text(
            item.text,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

@Composable
private fun Tool(state: String, title: String) {
    Text(
        "$state: $title",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 2,
        overflow = TextOverflow.Ellipsis,
    )
}

@Composable
private fun Empty(status: Status, modifier: Modifier) {
    Column(
        modifier.padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Mascot(88.dp)
        Text(describe(status), style = MaterialTheme.typography.titleMedium)
        if (status is Status.Connected) {
            Text(
                "Ask goose to do something on your laptop.",
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

private fun describe(status: Status) = when (status) {
    Status.Disconnected -> "Not connected"
    Status.Connecting -> "Connecting…"
    is Status.Connected -> "Connected to ${status.agent}"
}

@Composable
private fun Controls(session: Session) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(
            Modifier
                .fillMaxWidth()
                .windowInsetsPadding(
                    WindowInsets.safeDrawing.only(
                        WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom,
                    ),
                )
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            session.approvals.firstOrNull()?.let { ApprovalCard(session, it) }
            if (session.status is Status.Connected) {
                Composer(session)
            } else {
                session.problem?.let { Problem(it) }
                val connecting = session.status == Status.Connecting
                Button(onClick = session::connect, enabled = !connecting) {
                    Text(if (connecting) "Connecting…" else "Reconnect")
                }
            }
        }
    }
}

@Composable
private fun Composer(session: Session) {
    var draft by rememberSaveable { mutableStateOf("") }
    Row(
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OutlinedTextField(
            value = draft,
            onValueChange = { draft = it },
            placeholder = { Text("Message goose") },
            maxLines = 6,
            shape = RoundedCornerShape(24.dp),
            modifier = Modifier.weight(1f),
        )
        if (session.isWorking) {
            Button(
                onClick = session::stop,
                colors = ButtonDefaults.buttonColors(MaterialTheme.colorScheme.error),
            ) { Text("Stop") }
        } else {
            Button(
                onClick = {
                    session.send(draft)
                    draft = ""
                },
                enabled = draft.isNotBlank() && !session.isOpening,
            ) { Text("Send") }
        }
    }
}

@Composable
private fun ApprovalCard(session: Session, approval: Approval) {
    Card {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("goose needs your permission", style = MaterialTheme.typography.titleMedium)
            Text(
                approval.details.ifEmpty { approval.title },
                fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 200.dp)
                    .verticalScroll(rememberScrollState()),
            )
            Row {
                OutlinedButton(onClick = { session.answer(approval, allow = false) }) {
                    Text("Don't allow")
                }
                Spacer(Modifier.weight(1f))
                Button(onClick = { session.answer(approval, allow = true) }) {
                    Text("Allow once")
                }
            }
        }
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
