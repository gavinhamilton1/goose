import SwiftUI

@main
struct GoslingApp: App {
  @State private var session = Session()
  @Environment(\.scenePhase) private var scenePhase

  var body: some Scene {
    WindowGroup {
      NavigationStack {
        if session.laptop == nil {
          PairingView()
        } else {
          ChatView()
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
