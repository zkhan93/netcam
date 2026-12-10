// netcam.app: installs (or removes) the netcam Camera Extension. Once
// installed, "netcam" is a camera in every app; this app doesn't need to run.

import SwiftUI
import SystemExtensions

@main
struct NetcamApp: App {
    var body: some Scene {
        WindowGroup("netcam") {
            ContentView()
        }
        .windowResizability(.contentSize)
    }
}

final class ExtensionInstaller: NSObject, ObservableObject, OSSystemExtensionRequestDelegate {
    @Published var status = "Click Install to add the camera “netcam”."

    private var identifier: String { (Bundle.main.bundleIdentifier ?? "netcam") + ".camera" }

    func install() {
        status = "Installing…"
        let request = OSSystemExtensionRequest.activationRequest(forExtensionWithIdentifier: identifier, queue: .main)
        request.delegate = self
        OSSystemExtensionManager.shared.submitRequest(request)
    }

    func uninstall() {
        status = "Removing…"
        let request = OSSystemExtensionRequest.deactivationRequest(forExtensionWithIdentifier: identifier, queue: .main)
        request.delegate = self
        OSSystemExtensionManager.shared.submitRequest(request)
    }

    func request(
        _ request: OSSystemExtensionRequest, actionForReplacingExtension existing: OSSystemExtensionProperties,
        withExtension ext: OSSystemExtensionProperties
    ) -> OSSystemExtensionRequest.ReplacementAction {
        .replace  // upgrading to a newer build
    }

    func requestNeedsUserApproval(_ request: OSSystemExtensionRequest) {
        status = "Allow netcam in System Settings › General › Login Items & Extensions › Camera Extensions "
            + "(older macOS: Privacy & Security), then come back."
    }

    func request(_ request: OSSystemExtensionRequest, didFinishWithResult result: OSSystemExtensionRequest.Result) {
        switch result {
        case .completed:
            status = "Done. “netcam” is now a camera in FaceTime, Zoom, browsers and every other app."
        case .willCompleteAfterReboot:
            status = "Done after you restart the Mac."
        @unknown default:
            status = "Finished (\(result.rawValue))."
        }
    }

    func request(_ request: OSSystemExtensionRequest, didFailWithError error: Error) {
        status = "Failed: \(error.localizedDescription). Is netcam.app in /Applications?"
    }
}

struct ContentView: View {
    @StateObject private var installer = ExtensionInstaller()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("netcam").font(.largeTitle.bold())
            Text(
                "Adds a camera called “netcam” to this Mac. It shows the network camera "
                    + "(found automatically on your local network) whenever an app uses it."
            )
            .fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Install camera") { installer.install() }
                    .keyboardShortcut(.defaultAction)
                Button("Remove camera") { installer.uninstall() }
            }
            Text(installer.status)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(24)
        .frame(width: 480)
    }
}
