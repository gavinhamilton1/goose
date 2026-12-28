import SwiftUI

struct PairingView: View {
  @Environment(Session.self) private var session
  @State private var code = ""
  @State private var isScanning = false

  var body: some View {
    ScrollView {
      VStack(spacing: 24) {
        Image("Mascot")
          .resizable()
          .scaledToFit()
          .frame(width: 120)
          .clipShape(.rect(cornerRadius: 28))
          .accessibilityHidden(true)
        if session.isPairing {
          waiting
        } else {
          start
        }
      }
      .padding(24)
      .frame(maxWidth: 480)
      .frame(maxWidth: .infinity)
    }
    .sheet(isPresented: $isScanning) {
      ScannerView { scanned in
        isScanning = false
        Task { await session.pair(with: scanned) }
      }
    }
  }

  private var start: some View {
    VStack(spacing: 20) {
      Text("Pair with your laptop")
        .font(.title.bold())
      Text("Share goose from your laptop, then scan the code it shows.")
        .multilineTextAlignment(.center)
        .foregroundStyle(.secondary)
      if let problem = session.problem {
        ProblemLabel(problem)
      }
      Button {
        isScanning = true
      } label: {
        Label("Scan code", systemImage: "qrcode.viewfinder")
          .frame(maxWidth: .infinity)
      }
      .buttonStyle(.borderedProminent)
      .controlSize(.large)

      VStack(spacing: 12) {
        TextField("Or enter the code as text", text: $code)
          .textFieldStyle(.roundedBorder)
          .textInputAutocapitalization(.never)
          .autocorrectionDisabled()
          .submitLabel(.go)
          .onSubmit(pairWithText)
        Button("Pair", action: pairWithText)
          .disabled(code.isEmpty)
      }
      Text("A paired phone can run commands on your laptop. Only pair your own.")
        .font(.footnote)
        .multilineTextAlignment(.center)
        .foregroundStyle(.secondary)
    }
  }

  @ViewBuilder private var waiting: some View {
    if let code = session.pairingCode {
      VStack(spacing: 16) {
        Text("Does your laptop show this code?")
          .font(.headline)
        Text(code)
          .font(.system(size: 52, weight: .bold, design: .rounded))
          .monospacedDigit()
        Text("If it does, approve this phone on your laptop. If not, refuse it.")
          .multilineTextAlignment(.center)
          .foregroundStyle(.secondary)
      }
    } else {
      ProgressView("Contacting your laptop…")
    }
  }

  private func pairWithText() {
    let entered = code
    code = ""
    Task { await session.pair(with: entered) }
  }
}

struct ProblemLabel: View {
  let text: String
  init(_ text: String) { self.text = text }

  var body: some View {
    Label(text, systemImage: "exclamationmark.triangle.fill")
      .font(.callout)
      .foregroundStyle(.red)
      .frame(maxWidth: .infinity, alignment: .leading)
  }
}
