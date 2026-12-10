// netcam Camera Extension entry point. macOS loads this system extension and
// every app that lists cameras (FaceTime, Zoom, Chrome, Safari, OBS, Photo
// Booth) sees a camera named "netcam".

import CoreMediaIO
import Foundation

let providerSource = NetcamProviderSource(clientQueue: nil)
CMIOExtensionProvider.startService(provider: providerSource.provider)
CFRunLoopRun()
