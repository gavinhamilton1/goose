import SwiftUI

@main
struct GoslingApp: App {
  @State private var session = Session()
  @Environment(\.scenePhase) private var scenePhase

  private var isInChat: Binding<Bool> {
    Binding(get: { session.isInChat }, set: { if !$0 { session.closeChat() } })
  }

  var body: some Scene {
    WindowGroup {
      NavigationStack {
        if session.laptop == nil {
          PairingView()
        } else {
          ChatListView()
            .navigationDestination(isPresented: isInChat) {
              // Each chat has its own draft and place in the text.
              ChatView().id(session.chat)
            }
        }
      }
      .environment(session)
      .task(id: scenePhase) {
        switch scenePhase {
        case .active: await session.returned()
        case .background: session.left()
        default: break
        }
      }
    }
  }
}
