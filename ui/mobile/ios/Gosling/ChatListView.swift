import SwiftUI

/// Every chat on the laptop, wherever it was started.
struct ChatListView: View {
  @Environment(Session.self) private var session
  @State private var isForgetting = false

  var body: some View {
    List {
      ForEach(session.chats) { chat in
        Button { session.open(chat) } label: { ChatRow(chat: chat) }
          .onAppear {
            if chat.id == session.chats.last?.id { Task { await session.loadMoreChats() } }
          }
      }
    }
    .listStyle(.plain)
    .refreshable { session.refreshChats() }
    .overlay {
      if session.chats.isEmpty { empty }
    }
    .safeAreaInset(edge: .bottom) {
      if !session.status.isConnected {
        VStack(spacing: 12) { ReconnectView() }
          .padding()
          .frame(maxWidth: .infinity)
          .background(.bar)
      }
    }
    .navigationTitle("Chats")
    .toolbar {
      ToolbarItem(placement: .topBarLeading) {
        Menu("Laptop", systemImage: "laptopcomputer") {
          Text(session.status.text)
          Button("Forget this laptop", systemImage: "trash", role: .destructive) {
            isForgetting = true
          }
        }
      }
      ToolbarItem(placement: .topBarTrailing) {
        Button("New chat", systemImage: "square.and.pencil") { session.startNewChat() }
      }
    }
    .alert("Forget this laptop?", isPresented: $isForgetting) {
      Button("Forget", role: .destructive) { session.forget() }
      Button("Cancel", role: .cancel) {}
    } message: {
      Text("You'll need a new code to pair again. Remove this phone on the laptop too.")
    }
  }

  @ViewBuilder private var empty: some View {
    if session.isLoadingChats || session.status == .connecting {
      ProgressView()
    } else if session.status.isConnected {
      ContentUnavailableView(
        "No chats yet", systemImage: "bubble.left.and.bubble.right",
        description: Text("Chats you start here or on your laptop appear in this list."))
    }
  }
}

private struct ChatRow: View {
  let chat: Chat

  var body: some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(chat.name)
        .foregroundStyle(.primary)
        .lineLimit(2)
      HStack {
        Text(URL(filePath: chat.folder).lastPathComponent).lineLimit(1)
        Spacer()
        if let updated = chat.updatedAt {
          Text(
            Date(timeIntervalSince1970: TimeInterval(updated)),
            format: .relative(presentation: .named))
        }
      }
      .font(.footnote)
      .foregroundStyle(.secondary)
    }
    .padding(.vertical, 4)
    .contentShape(.rect)
    .accessibilityElement(children: .combine)
  }
}

struct ReconnectView: View {
  @Environment(Session.self) private var session

  var body: some View {
    if let problem = session.problem { ProblemLabel(problem) }
    Button(session.status == .connecting ? "Connecting…" : "Reconnect") {
      Task { await session.connect() }
    }
    .buttonStyle(.borderedProminent)
    .disabled(session.status == .connecting)
  }
}

extension Session.Status {
  var isConnected: Bool {
    if case .connected = self { true } else { false }
  }

  var text: String {
    switch self {
    case .disconnected: "Not connected"
    case .connecting: "Connecting…"
    case .connected(let agent): "Connected to \(agent)"
    }
  }
}
