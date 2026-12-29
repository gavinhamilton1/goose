import SwiftUI

struct ChatView: View {
  @Environment(Session.self) private var session
  @State private var draft = ""
  @State private var isForgetting = false

  var body: some View {
    ScrollView {
      LazyVStack(alignment: .leading, spacing: 14) {
        ForEach(session.items) { ItemView(item: $0) }
        if (session.isWorking && session.approvals.isEmpty) || session.isOpening {
          ProgressView().padding(.vertical, 4)
        }
      }
      .padding()
    }
    .defaultScrollAnchor(.bottom)
    .scrollDismissesKeyboard(.interactively)
    .overlay {
      if session.items.isEmpty && !session.isOpening { empty }
    }
    .safeAreaInset(edge: .bottom) { controls }
    .navigationTitle("goose")
    .navigationBarTitleDisplayMode(.inline)
    .toolbar {
      ToolbarItem(placement: .topBarLeading) {
        Button("New chat", systemImage: "square.and.pencil") { session.startNewChat() }
          .disabled(session.items.isEmpty || session.isWorking || session.isOpening)
      }
      ToolbarItem(placement: .topBarTrailing) {
        Menu("Laptop", systemImage: "laptopcomputer") {
          Text(statusText)
          Button("Forget this laptop", systemImage: "trash", role: .destructive) {
            isForgetting = true
          }
        }
      }
    }
    .alert("Forget this laptop?", isPresented: $isForgetting) {
      Button("Forget", role: .destructive) { session.forget() }
      Button("Cancel", role: .cancel) {}
    } message: {
      Text("You'll need a new code to pair again. Remove this phone on the laptop too.")
    }
  }

  private var statusText: String {
    switch session.status {
    case .disconnected: "Not connected"
    case .connecting: "Connecting…"
    case .connected(let agent): "Connected to \(agent)"
    }
  }

  private var empty: some View {
    VStack(spacing: 12) {
      Image("Mascot")
        .resizable()
        .scaledToFit()
        .frame(width: 88)
        .clipShape(.rect(cornerRadius: 20))
        .accessibilityHidden(true)
      Text(statusText).font(.headline)
      if case .connected = session.status {
        Text("Ask goose to do something on your laptop.").foregroundStyle(.secondary)
      }
    }
  }

  @ViewBuilder private var controls: some View {
    VStack(spacing: 12) {
      if let approval = session.approvals.first {
        ApprovalView(approval: approval)
      }
      if case .connected = session.status {
        composer
      } else {
        if let problem = session.problem { ProblemLabel(problem) }
        Button(session.status == .connecting ? "Connecting…" : "Reconnect") {
          Task { await session.connect() }
        }
        .buttonStyle(.borderedProminent)
        .disabled(session.status == .connecting)
      }
    }
    .padding()
    .frame(maxWidth: .infinity)
    .background(.bar)
  }

  private var composer: some View {
    HStack(alignment: .bottom, spacing: 10) {
      TextField("Message goose", text: $draft, axis: .vertical)
        .lineLimit(1...6)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Color(.secondarySystemBackground), in: .rect(cornerRadius: 20))
      if session.isWorking {
        Button("Stop", systemImage: "stop.circle.fill") { session.stop() }
          .labelStyle(.iconOnly)
          .font(.system(size: 34))
          .tint(.red)
      } else {
        Button("Send", systemImage: "arrow.up.circle.fill") {
          let text = draft
          draft = ""
          Task { await session.send(text) }
        }
        .labelStyle(.iconOnly)
        .font(.system(size: 34))
        .disabled(
          session.isOpening || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
      }
    }
  }
}

private struct ItemView: View {
  let item: ChatItem

  var body: some View {
    switch item.kind {
    case .user:
      Text(item.text)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Color.accentColor.opacity(0.18), in: .rect(cornerRadius: 18))
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 48)
    case .goose:
      Text(formatted)
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    case .tool(let state):
      Label {
        Text(item.text).lineLimit(2)
      } icon: {
        switch state {
        case .running: ProgressView()
        case .succeeded: Image(systemName: "checkmark.circle").accessibilityLabel("Done")
        case .failed: Image(systemName: "xmark.circle").accessibilityLabel("Failed")
        }
      }
      .font(.subheadline)
      .foregroundStyle(.secondary)
    case .notice:
      Text(item.text)
        .font(.footnote)
        .foregroundStyle(.secondary)
    }
  }

  private var formatted: AttributedString {
    let options = AttributedString.MarkdownParsingOptions(
      interpretedSyntax: .inlineOnlyPreservingWhitespace)
    return (try? AttributedString(markdown: item.text, options: options))
      ?? AttributedString(item.text)
  }
}

private struct ApprovalView: View {
  @Environment(Session.self) private var session
  let approval: Approval

  var body: some View {
    VStack(alignment: .leading, spacing: 12) {
      Label("goose needs your permission", systemImage: "hand.raised.fill")
        .font(.headline)
      ScrollView {
        Text(approval.details.isEmpty ? approval.title : approval.details)
          .font(.footnote.monospaced())
          .textSelection(.enabled)
          .frame(maxWidth: .infinity, alignment: .leading)
      }
      .frame(maxHeight: 200)
      .fixedSize(horizontal: false, vertical: true)
      HStack {
        Button("Don't allow") { session.answer(approval, allow: false) }
          .buttonStyle(.bordered)
        Spacer()
        Button("Allow once") { session.answer(approval, allow: true) }
          .buttonStyle(.borderedProminent)
      }
    }
    .padding()
    .background(Color(.secondarySystemBackground), in: .rect(cornerRadius: 16))
  }
}
