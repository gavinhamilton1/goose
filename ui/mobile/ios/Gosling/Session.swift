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
  var problem: String?

  private var phone: Phone?
  private var connection: Connection?
  private var chat: String?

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
      Task { await follow(connection) }
    } catch {
      status = .disconnected
      problem = explain(error)
    }
  }

  func send(_ text: String) async {
    guard let connection, !isWorking else { return }
    isWorking = true
    items.append(ChatItem(.user, text))
    do {
      if chat == nil { chat = try await connection.startChat() }
      try connection.sendPrompt(chat: chat!, text: text)
    } catch {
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
    connection?.disconnect()
    SavedLaptop.save(nil)
    laptop = nil
    items = []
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
    if isWorking {
      items.append(ChatItem(.notice, "The connection was lost, so goose stopped working on this."))
    }
    self.connection = nil
    chat = nil
    approvals = []
    isWorking = false
    status = .disconnected
  }

  private func handle(_ event: Event) {
    switch event {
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
      isWorking = false
      approvals = []
      if reason == "Cancelled" { items.append(ChatItem(.notice, "Stopped.")) }
    case .failed(let message):
      isWorking = false
      approvals = []
      items.append(ChatItem(.notice, message))
    }
  }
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
