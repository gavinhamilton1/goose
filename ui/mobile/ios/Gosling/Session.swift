import SwiftUI
import UIKit

struct ChatItem: Identifiable {
  enum Kind: Equatable {
    case user
    case goose
    case tool(ToolState)
    case notice
  }
  enum ToolState { case running, succeeded, failed }

  let id: String
  let kind: Kind
  var text: String

  init(_ kind: Kind, _ text: String, id: String = UUID().uuidString) {
    self.id = id
    self.kind = kind
    self.text = text
  }
}

struct Approval: Identifiable {
  let id: String
  let title: String
  let details: String
}

/// The pairing with a laptop, and the live conversation with goose on it.
@MainActor @Observable
final class Session {
  enum Status: Equatable {
    case disconnected
    case connecting
    case connected(String)
  }

  private(set) var laptop = SavedLaptop.load()
  private(set) var status = Status.disconnected
  private(set) var pairingCode: String?
  private(set) var isPairing = false
  private(set) var items: [ChatItem] = []
  private(set) var approvals: [Approval] = []
  private(set) var isWorking = false
  private(set) var isOpening = false
  private(set) var chats: [Chat] = []
  private(set) var isLoadingChats = false
  /// The chat on screen, nil for one that hasn't been started yet.
  private(set) var chat = UserDefaults.standard.string(forKey: "chat") {
    didSet { UserDefaults.standard.set(chat, forKey: "chat") }
  }
  /// Whether a chat is on screen, rather than the list of them.
  private(set) var isInChat = UserDefaults.standard.string(forKey: "chat") != nil
  var problem: String?

  private var phone: Phone?
  private var connection: Connection?
  private var nextPage: String?
  private var refresh: Task<Void, Never>?
  /// What is on screen is about to be sent again, from the beginning.
  private var isStale = false
  /// How often the chat on screen was left.
  private var departures = 0
  private var leftAt: Date?

  func pair(with code: String) async {
    guard !isPairing else { return }
    isPairing = true
    problem = nil
    defer {
      isPairing = false
      pairingCode = nil
    }
    do {
      let screen = CodeRelay { code in
        Task { @MainActor in self.pairingCode = code }
      }
      let paired = try await openPhone().pair(code: code, screen: screen)
      SavedLaptop.save(paired)
      laptop = paired
    } catch {
      problem = explain(error)
      return
    }
    await connect()
  }

  func connect() async {
    guard let laptop, status == .disconnected else { return }
    status = .connecting
    problem = nil
    do {
      let connection = try await openPhone().connect(laptop: laptop)
      guard self.laptop == laptop else { return connection.disconnect() }
      self.connection = connection
      status = .connected("goose \(connection.agent().version)")
      if chat != nil { reopen() }
      refreshChats()
      Task { await follow(connection) }
    } catch {
      connection = nil
      isOpening = false
      status = .disconnected
      problem = explain(error)
    }
  }

  /// The phone may have cut the connection while the app was away without saying so.
  func returned() async {
    let away = leftAt.map { Date.now.timeIntervalSince($0) } ?? 0
    leftAt = nil
    if away > 10, let connection {
      connection.disconnect()
      ended(connection)
    }
    await connect()
  }

  func left() {
    leftAt = .now
  }

  var title: String {
    guard let chat else { return "New chat" }
    return chats.first { $0.id == chat }.map(\.name) ?? "goose"
  }

  func startNewChat() {
    leaveChat()
    isInChat = true
  }

  func open(_ chat: Chat) {
    leaveChat()
    self.chat = chat.id
    isInChat = true
    reopen()
  }

  /// Back to the list. goose keeps working on the chat.
  func closeChat() {
    leaveChat()
    isInChat = false
  }

  private func leaveChat() {
    connection?.leaveChat()
    departures += 1
    chat = nil
    items = []
    approvals = []
    isWorking = false
    isOpening = false
    isStale = false
  }

  private func reopen() {
    guard let connection, let chat else { return }
    isOpening = true
    isStale = true
    do {
      try connection.openChat(chat: chat)
    } catch {
      isOpening = false
      items.append(ChatItem(.notice, explain(error)))
    }
  }

  /// Loads the list again, as far as it was loaded before.
  func refreshChats() {
    refresh?.cancel()
    refresh = Task {
      // Changes come in bursts.
      if !chats.isEmpty { try? await Task.sleep(for: .milliseconds(300)) }
      guard !Task.isCancelled else { return }
      await loadChats(atLeast: chats.count, after: nil)
    }
  }

  func loadMoreChats() async {
    guard let nextPage, !isLoadingChats else { return }
    await loadChats(atLeast: chats.count + 1, after: nextPage)
  }

  private func loadChats(atLeast count: Int, after start: String?) async {
    guard let connection else { return }
    isLoadingChats = true
    defer { isLoadingChats = false }
    do {
      var loaded = start == nil ? [] : chats
      var next = start
      repeat {
        let page = try await connection.listChats(after: next)
        let known = Set(loaded.map(\.id))
        loaded += page.chats.filter { !known.contains($0.id) }
        next = page.next
      } while next != nil && loaded.count < count
      guard self.connection === connection, !Task.isCancelled else { return }
      chats = loaded
      nextPage = next
    } catch {
      if self.connection === connection, !Task.isCancelled { problem = explain(error) }
    }
  }

  func send(_ text: String) async {
    guard let connection, !isWorking, !isOpening else { return }
    isWorking = true
    items.append(ChatItem(.user, text))
    let departures = departures
    do {
      var target = chat
      if target == nil {
        target = try await connection.startChat()
        if departures == self.departures { chat = target }
      }
      try connection.sendPrompt(chat: target!, text: text)
    } catch {
      guard departures == self.departures else { return }
      isWorking = false
      items.append(ChatItem(.notice, explain(error)))
    }
  }

  func answer(_ approval: Approval, allow: Bool) {
    approvals.removeAll { $0.id == approval.id }
    attempt { try $0.answer(id: approval.id, allow: allow) }
  }

  func stop() {
    guard let chat else { return }
    approvals = []
    attempt { try $0.stop(chat: chat) }
  }

  /// Forgets the laptop here. The laptop still lists this phone until its owner
  /// removes it there.
  func forget() {
    if let connection {
      connection.disconnect()
      ended(connection)
    }
    SavedLaptop.save(nil)
    laptop = nil
    closeChat()
    chats = []
    nextPage = nil
    problem = nil
    status = .disconnected
  }

  private func attempt(_ action: (Connection) throws -> Void) {
    guard let connection else { return }
    do {
      try action(connection)
    } catch {
      items.append(ChatItem(.notice, explain(error)))
    }
  }

  private func openPhone() throws -> Phone {
    if let phone { return phone }
    let opened = try Phone(
      key: PhoneIdentity(), relaySeed: PhoneIdentity.relaySeed(), label: UIDevice.current.name)
    phone = opened
    return opened
  }

  private func follow(_ connection: Connection) async {
    while let event = await connection.nextEvent() {
      handle(event)
    }
    guard self.connection === connection else { return }
    let wasOpen = !isOpening
    ended(connection)
    // One try, so that a laptop that keeps refusing isn't asked for ever.
    if wasOpen && leftAt == nil { await connect() }
  }

  private func ended(_ connection: Connection) {
    guard self.connection === connection else { return }
    self.connection = nil
    approvals = []
    isWorking = false
    isOpening = false
    status = .disconnected
  }

  private func handle(_ event: Event) {
    if case .chatsChanged = event { return refreshChats() }
    // Said in a chat that was on screen before.
    guard chat != nil else { return }
    if isStale {
      switch event {
      case .opening, .openFailed: isStale = false
      default: return
      }
    }
    switch event {
    case .opening:
      items = []
      approvals = []
      isWorking = false
    case .outdated:
      reopen()
    case .approvalEnded(let id):
      approvals.removeAll { $0.id == id }
    case .chatsChanged:
      break
    case .userText(let text):
      items.append(ChatItem(.user, text))
    case .working:
      isWorking = true
    case .opened:
      isOpening = false
      if !isWorking { endTools() }
    case .openFailed(let message):
      isOpening = false
      chat = nil
      items = [ChatItem(.notice, "This chat couldn't be opened. \(message)")]
    case .text(let text):
      if items.last?.kind == .goose {
        items[items.count - 1].text += text
      } else {
        items.append(ChatItem(.goose, text))
      }
    case .toolStarted(let id, let title):
      items.append(ChatItem(.tool(.running), title, id: id))
    case .toolFinished(let id, let succeeded):
      if let index = items.lastIndex(where: { $0.id == id }) {
        let state: ChatItem.ToolState = succeeded ? .succeeded : .failed
        items[index] = ChatItem(.tool(state), items[index].text, id: id)
      }
    case .approvalNeeded(let id, let title, let details):
      approvals.append(Approval(id: id, title: title, details: details))
    case .finished(let reason):
      turnEnded()
      if reason == "Cancelled" { items.append(ChatItem(.notice, "Stopped.")) }
    case .failed(let message):
      turnEnded()
      items.append(ChatItem(.notice, message))
    }
  }

  private func turnEnded() {
    isWorking = false
    approvals = []
    endTools()
  }

  /// A stopped tool never reports its end.
  private func endTools() {
    for index in items.indices where items[index].kind == .tool(.running) {
      items[index] = ChatItem(.tool(.failed), items[index].text, id: items[index].id)
    }
  }
}

extension Chat: Identifiable {
  var name: String { title.isEmpty ? "Untitled chat" : title }
}

private final class CodeRelay: PairingScreen {
  private let show: @Sendable (String) -> Void
  init(show: @escaping @Sendable (String) -> Void) { self.show = show }
  func showCode(code: String) { show(code) }
}

/// Holds public keys and an address, nothing secret.
private enum SavedLaptop {
  static func load() -> PairedLaptop? {
    guard let saved = UserDefaults.standard.dictionary(forKey: "laptop") as? [String: String],
      let relay = saved["relay"], let id = saved["id"], let pin = saved["pin"]
    else { return nil }
    return PairedLaptop(relay: relay, hostId: id, hostPin: pin)
  }

  static func save(_ laptop: PairedLaptop?) {
    let value = laptop.map { ["relay": $0.relay, "id": $0.hostId, "pin": $0.hostPin] }
    UserDefaults.standard.set(value, forKey: "laptop")
  }
}

private func explain(_ error: Error) -> String {
  switch error {
  case GoslingError.LaptopOffline(let message), GoslingError.NotAccepted(let message),
    GoslingError.Failed(let message):
    message
  default: error.localizedDescription
  }
}
