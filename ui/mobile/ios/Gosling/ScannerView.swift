import AVFoundation
import SwiftUI
import VisionKit

struct ScannerView: View {
  let found: (String) -> Void
  @State private var isAllowed: Bool?
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    NavigationStack {
      Group {
        if !DataScannerViewController.isSupported {
          ContentUnavailableView(
            "Can't scan on this device", systemImage: "camera",
            description: Text("Enter the code as text instead."))
        } else if isAllowed == false {
          ContentUnavailableView(
            "Camera access is off", systemImage: "camera",
            description: Text("Allow it in Settings, or enter the code as text."))
        } else if isAllowed == true {
          Scanner(found: found).ignoresSafeArea()
        }
      }
      .toolbar {
        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
      }
    }
    .task {
      if DataScannerViewController.isSupported {
        isAllowed = await AVCaptureDevice.requestAccess(for: .video)
      }
    }
  }
}

private struct Scanner: UIViewControllerRepresentable {
  let found: (String) -> Void

  func makeUIViewController(context: Context) -> DataScannerViewController {
    let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])])
    scanner.delegate = context.coordinator
    try? scanner.startScanning()
    return scanner
  }

  func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {}

  func makeCoordinator() -> Coordinator { Coordinator(found: found) }

  final class Coordinator: NSObject, DataScannerViewControllerDelegate {
    private var found: ((String) -> Void)?
    init(found: @escaping (String) -> Void) { self.found = found }

    func dataScanner(
      _ scanner: DataScannerViewController, didAdd added: [RecognizedItem],
      allItems: [RecognizedItem]
    ) {
      for case .barcode(let barcode) in added {
        guard let text = barcode.payloadStringValue, text.hasPrefix("gosling-pair:") else {
          continue
        }
        scanner.stopScanning()
        found?(text)
        found = nil
        return
      }
    }
  }
}
