# netcam for macOS

`netcam.app` installs a **Camera Extension**: a CoreMediaIO system extension
(macOS 13+). After that, a camera called **netcam** appears in FaceTime, Zoom,
Chrome, Safari, OBS, Photo Booth and every other app, like a USB webcam. The
app itself doesn't need to stay open.

The extension contains the same Rust receiver as Linux (`libnetcam.a`, through
the C API in `../include/netcam.h`). So the network, RTP/JPEG and decoding code
is shared and not rewritten in Swift. While any app uses the camera, the
extension broadcasts a subscription on the local network. The netcam sender on
the Pi answers, and the frames go to the app. With no sender, apps see the
"NO SIGNAL" card. When the last app closes the camera, the Pi turns its camera
off again.

**Status:** written on Linux, **never compiled**. The Rust library and C API
are built and tested on Linux (`tests/c/run.sh`), and `libnetcam.a` builds for
both Mac architectures. The Swift, the Xcode project and the signing setup
still need a first build on a Mac. Expect a few small fixes.

## What you need

- A Mac with macOS 13 Ventura or later, and Xcode 15 or later.
- The paid **Apple Developer Program** membership (you have it). Camera
  extensions need the System Extension entitlement, which free accounts can't
  sign.
- Rust: `curl https://sh.rustup.rs -sSf | sh`. XcodeGen: `brew install xcodegen`.

## Build and install (first time)

1. Clone this repo onto the Mac.
2. Create `macos/Local.xcconfig` (git ignores it, so your team stays out of the
   public repo):
   ```
   DEVELOPMENT_TEAM = JZ9GK56X46
   NETCAM_BUNDLE_PREFIX = com.nexuscraftlabs
   ```
   `DEVELOPMENT_TEAM` is your Team ID (developer.apple.com → Account →
   Membership details). `NETCAM_BUNDLE_PREFIX` is a reverse-DNS name you own.
3. Generate the Xcode project and build:
   ```bash
   cd macos && xcodegen && open Netcam.xcodeproj
   ```
   In Xcode, under Signing & Capabilities for **both** targets, check that the
   team is selected. Xcode's automatic signing registers the bundle IDs and the
   app group (`<TeamID>.<prefix>.netcam.camera`) for you. Then Product → Build.
   The extension target first runs `build-rust.sh`, which makes a universal
   `libnetcam.a`.
4. Copy the built `netcam.app` into **/Applications**. macOS only installs
   system extensions from apps in /Applications. (Product → Show Build Folder
   in Finder → Products/Debug/netcam.app.)
5. Open it from /Applications and click **Install camera**. macOS asks you to
   allow it in System Settings → General → Login Items & Extensions → Camera
   Extensions (on macOS 13: Privacy & Security). Allow it.
6. Open FaceTime or Photo Booth and pick **netcam** as the camera. It shows the
   Pi's camera (or "NO SIGNAL" if the Pi's sender isn't running).

To see the extension's log:
```bash
log stream --predicate 'subsystem == "netcam.camera"'
```
To check it's installed: `systemextensionsctl list`.

## Things that may need fixing on the first build

- **Embedding:** XcodeGen should put the extension in
  `netcam.app/Contents/Library/SystemExtensions/`. If it doesn't, add a "Copy
  Files" build phase to the Netcam target with destination "System
  Extensions", containing `NetcamCamera`.
- **Local Network privacy (macOS 15+):** if no picture arrives, check whether
  macOS blocked the extension's local network access. Look for the netcam
  entry in System Settings → Privacy & Security → Local Network, and look in
  the log. If system extensions can't be granted it, the fallback is
  LemurCam's design: the host app (or a small login item) runs the receiver
  and pushes frames into a *sink* stream on the extension.
- **UDP 5000 busy:** only one netcam receiver can run per Mac.
- **Distribution to other Macs:** archive with a Developer ID certificate,
  then notarize (`xcrun notarytool submit … --wait` and `xcrun stapler
  staple`).

## Files

| File | What |
|---|---|
| `project.yml` | XcodeGen spec: the app target `Netcam` and the system-extension target `NetcamCamera`. |
| `build-rust.sh` | Builds `../target/universal-apple-darwin/release/libnetcam.a` (arm64 + x86_64). |
| `NetcamApp/NetcamApp.swift` | SwiftUI app: Install / Remove camera (OSSystemExtensionRequest). |
| `CameraExtension/main.swift` | Extension entry point. |
| `CameraExtension/NetcamCamera.swift` | Provider, device "netcam", stream; runs the Rust receiver while an app streams, and turns frames into CMSampleBuffers ('2vuy', 1280×720 @ 30). |
| `CameraExtension/Info.plist`, `*.entitlements` | Mach service name, app group, sandbox and network entitlements. |
