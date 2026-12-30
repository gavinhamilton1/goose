package io.github.gavinhamilton1.gosling

import android.app.Application
import android.content.Context
import android.os.Build
import android.os.SystemClock
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import gosling.core.Chat
import gosling.core.Connection
import gosling.core.Event
import gosling.core.PairedLaptop
import gosling.core.Phone
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

data class ChatItem(
    val kind: Kind,
    val text: String,
    val id: String = UUID.randomUUID().toString(),
) {
    enum class Kind { USER, GOOSE, TOOL_RUNNING, TOOL_SUCCEEDED, TOOL_FAILED, NOTICE }
}

val Chat.name get() = title.ifEmpty { "Untitled chat" }

data class Approval(val id: String, val title: String, val details: String)

sealed interface Status {
    data object Disconnected : Status
    data object Connecting : Status
    data class Connected(val agent: String) : Status
}

/** The pairing with a laptop, and the live conversation with goose on it. */
class Session(application: Application) : AndroidViewModel(application) {
    private val saved = application.getSharedPreferences("laptop", Context.MODE_PRIVATE)

    var laptop by mutableStateOf(load())
        private set
    var status by mutableStateOf<Status>(Status.Disconnected)
        private set
    var isPairing by mutableStateOf(false)
        private set
    var pairingCode by mutableStateOf<String?>(null)
        private set
    var isWorking by mutableStateOf(false)
        private set
    var isOpening by mutableStateOf(false)
        private set
    var problem by mutableStateOf<String?>(null)
    val items = mutableStateListOf<ChatItem>()
    val approvals = mutableStateListOf<Approval>()
    val chats = mutableStateListOf<Chat>()
    var isLoadingChats by mutableStateOf(false)
        private set

    private val openChat = mutableStateOf(saved.getString("chat", null))

    /** The chat on screen, null for one that hasn't been started yet. */
    var chat: String?
        get() = openChat.value
        private set(value) {
            openChat.value = value
            saved.edit { putString("chat", value) }
        }

    /** Whether a chat is on screen, rather than the list of them. */
    var isInChat by mutableStateOf(chat != null)
        private set

    private var phone: Phone? = null
    private var connection: Connection? = null
    private var nextPage: String? = null
    private var refresh: Job? = null

    /** What is on screen is about to be sent again, from the beginning. */
    private var isStale = false

    /** How often the chat on screen was left. */
    private var departures = 0
    private var leftAt: Long? = null

    fun pair(code: String) {
        if (isPairing) return
        isPairing = true
        problem = null
        viewModelScope.launch {
            try {
                val screen = object : gosling.core.PairingScreen {
                    override fun showCode(code: String) {
                        viewModelScope.launch { pairingCode = code }
                    }
                }
                val paired = openPhone().pair(code, screen)
                save(paired)
                laptop = paired
            } catch (error: Exception) {
                problem = explain(error)
            } finally {
                isPairing = false
                pairingCode = null
            }
            connect()
        }
    }

    fun connect() {
        val laptop = laptop ?: return
        if (status != Status.Disconnected) return
        status = Status.Connecting
        problem = null
        viewModelScope.launch {
            val opened = try {
                openPhone().connect(laptop)
            } catch (error: Exception) {
                status = Status.Disconnected
                problem = explain(error)
                return@launch
            }
            if (this@Session.laptop != laptop) return@launch opened.close()
            connection = opened
            status = Status.Connected("goose ${opened.agent().version}")
            reopen()
            refreshChats()
            follow(opened)
        }
    }

    /** The phone may have cut the connection while the app was away without saying so. */
    fun returned() {
        val away = leftAt?.let { SystemClock.elapsedRealtime() - it } ?: 0
        leftAt = null
        if (away > 10_000) hangUp()
        connect()
    }

    fun left() {
        leftAt = SystemClock.elapsedRealtime()
    }

    val title: String
        get() = when (val id = chat) {
            null -> "New chat"
            else -> chats.find { it.id == id }?.name ?: "goose"
        }

    fun startNewChat() {
        leaveChat()
        isInChat = true
    }

    fun open(chat: Chat) {
        leaveChat()
        this.chat = chat.id
        isInChat = true
        reopen()
    }

    /** Back to the list. goose keeps working on the chat. */
    fun closeChat() {
        leaveChat()
        isInChat = false
    }

    private fun leaveChat() {
        connection?.leaveChat()
        departures++
        chat = null
        items.clear()
        approvals.clear()
        isWorking = false
        isOpening = false
        isStale = false
    }

    private fun reopen() {
        val connection = connection ?: return
        val chat = chat ?: return
        isOpening = true
        isStale = true
        try {
            connection.openChat(chat)
        } catch (error: Exception) {
            isOpening = false
            notice(explain(error))
        }
    }

    /** Loads the list again, as far as it was loaded before. */
    fun refreshChats() {
        refresh?.cancel()
        refresh = viewModelScope.launch {
            // Changes come in bursts.
            if (chats.isNotEmpty()) delay(300)
            loadChats(atLeast = chats.size, after = null)
        }
    }

    fun loadMoreChats() {
        val start = nextPage ?: return
        if (isLoadingChats) return
        viewModelScope.launch { loadChats(atLeast = chats.size + 1, after = start) }
    }

    private suspend fun loadChats(atLeast: Int, after: String?) {
        val connection = connection ?: return
        isLoadingChats = true
        try {
            val loaded = if (after == null) mutableListOf() else chats.toMutableList()
            var next = after
            do {
                val page = connection.listChats(next)
                loaded += page.chats.filter { chat -> loaded.none { it.id == chat.id } }
                next = page.next
            } while (next != null && loaded.size < atLeast)
            if (this.connection !== connection) return
            chats.clear()
            chats += loaded
            nextPage = next
        } catch (error: Exception) {
            if (this.connection === connection) problem = explain(error)
        } finally {
            isLoadingChats = false
        }
    }

    fun send(text: String) {
        val connection = connection ?: return
        if (isWorking || isOpening) return
        isWorking = true
        items += ChatItem(ChatItem.Kind.USER, text)
        val departures = departures
        viewModelScope.launch {
            try {
                val target = chat ?: connection.startChat().also {
                    if (departures == this@Session.departures) chat = it
                }
                connection.sendPrompt(target, text)
            } catch (error: Exception) {
                val reason = explain(error)
                if (departures != this@Session.departures) return@launch
                isWorking = false
                notice(reason)
            }
        }
    }

    fun answer(approval: Approval, allow: Boolean) {
        approvals.removeAll { it.id == approval.id }
        attempt { answer(approval.id, allow) }
    }

    fun stop() {
        val chat = chat ?: return
        approvals.clear()
        attempt { stop(chat) }
    }

    /**
     * Forgets the laptop here. The laptop still lists this phone until its owner
     * removes it there.
     */
    fun forget() {
        hangUp()
        closeChat()
        save(null)
        laptop = null
        chats.clear()
        nextPage = null
        problem = null
        status = Status.Disconnected
    }

    private fun hangUp() {
        connection?.disconnect()
        ended()
    }

    override fun onCleared() {
        connection?.disconnect()
    }

    private fun attempt(action: Connection.() -> Unit) {
        try {
            connection?.action()
        } catch (error: Exception) {
            notice(explain(error))
        }
    }

    private suspend fun openPhone(): Phone = phone ?: withContext(Dispatchers.IO) {
        Phone(PhoneIdentity(getApplication()), relaySeed(getApplication()), "${Build.MANUFACTURER} ${Build.MODEL}")
    }.also { phone = it }

    private suspend fun follow(opened: Connection) {
        while (true) handle(opened.nextEvent() ?: break)
        opened.close()
        if (connection !== opened) return
        val wasOpen = !isOpening
        ended()
        // One try, so that a laptop that keeps refusing isn't asked for ever.
        if (wasOpen && leftAt == null) connect()
    }

    private fun ended() {
        if (connection == null) return
        connection = null
        approvals.clear()
        isWorking = false
        isOpening = false
        status = Status.Disconnected
    }

    private fun handle(event: Event) {
        if (event is Event.ChatsChanged) return refreshChats()
        // Said in a chat that was on screen before.
        if (chat == null) return
        if (isStale) {
            if (event !is Event.Opening && event !is Event.OpenFailed) return
            isStale = false
        }
        when (event) {
            is Event.Opening -> {
                items.clear()
                approvals.clear()
                isWorking = false
            }
            is Event.Outdated -> reopen()
            is Event.ApprovalEnded -> approvals.removeAll { it.id == event.id }
            is Event.ChatsChanged -> Unit
            is Event.UserText -> items += ChatItem(ChatItem.Kind.USER, event.text)
            is Event.Working -> isWorking = true
            is Event.Opened -> {
                isOpening = false
                if (!isWorking) endTools()
            }
            is Event.OpenFailed -> {
                isOpening = false
                chat = null
                items.clear()
                notice("This chat couldn't be opened. ${event.message}")
            }
            is Event.Text -> {
                val last = items.lastOrNull()
                if (last?.kind == ChatItem.Kind.GOOSE) {
                    items[items.lastIndex] = last.copy(text = last.text + event.text)
                } else {
                    items += ChatItem(ChatItem.Kind.GOOSE, event.text)
                }
            }
            is Event.ToolStarted ->
                items += ChatItem(ChatItem.Kind.TOOL_RUNNING, event.title, event.id)
            is Event.ToolFinished -> {
                val kind = if (event.succeeded) {
                    ChatItem.Kind.TOOL_SUCCEEDED
                } else {
                    ChatItem.Kind.TOOL_FAILED
                }
                val index = items.indexOfLast { it.id == event.id }
                if (index >= 0) items[index] = items[index].copy(kind = kind)
            }
            is Event.ApprovalNeeded ->
                approvals += Approval(event.id, event.title, event.details)
            is Event.Finished -> {
                turnEnded()
                if (event.reason == "Cancelled") notice("Stopped.")
            }
            is Event.Failed -> {
                turnEnded()
                notice(event.message)
            }
        }
    }

    private fun turnEnded() {
        isWorking = false
        approvals.clear()
        endTools()
    }

    /** A stopped tool never reports its end. */
    private fun endTools() {
        for (index in items.indices) {
            if (items[index].kind == ChatItem.Kind.TOOL_RUNNING) {
                items[index] = items[index].copy(kind = ChatItem.Kind.TOOL_FAILED)
            }
        }
    }

    private fun notice(text: String) {
        items += ChatItem(ChatItem.Kind.NOTICE, text)
    }

    private fun explain(error: Exception): String {
        if (error is CancellationException) throw error
        return error.message ?: error.toString()
    }

    /** Public keys and an address, nothing secret. */
    private fun load(): PairedLaptop? {
        val relay = saved.getString("relay", null) ?: return null
        val id = saved.getString("id", null) ?: return null
        val pin = saved.getString("pin", null) ?: return null
        return PairedLaptop(relay, id, pin)
    }

    private fun save(laptop: PairedLaptop?) = saved.edit {
        clear()
        if (laptop != null) {
            putString("relay", laptop.relay)
            putString("id", laptop.hostId)
            putString("pin", laptop.hostPin)
        }
    }
}
