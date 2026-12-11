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

**Status (2026-12-10): working.** Built and signed on the Mac (macOS 26.7,
Xcode 26.6, team NEXUSCRAFT LABS) with `build-signed.sh`, installed from
/Applications and approved. `systemextensionsctl` shows
`com.nexuscraftlabs.netcam.camera [activated enabled]`, and AVFoundation lists
the camera "netcam". **Teams and Photo Booth show the Pi's C920 picture.** The
Pi's log shows the Mac subscribing when an app opens the camera and leaving
when it closes, with the C920 turning off in between. The Swift compiled with
no changes from what was written on Linux.

**Microphone: working (2026-12-11).** "netcam mic" is a Core Audio Audio
Server Plug-in (`NetcamMic/`, installed by `install-mic.sh` into
/Library/Audio/Plug-Ins/HAL) built on the shared Rust receiver through the
`netcam_audio_*` C API. It does its own networking: Apple's plug-in sandbox
allows that when Info.plist declares `AudioServerPlugIn_Network`. It
subscribes to the Pi's mic only while an app records, and the audio flows in
Teams.

Lessons from getting Core Audio to publish the device. Its log (`/usr/bin/log`:
zsh's own `log` builtin shadows it over ssh) showed `ObjectGetPropertyData
failed 'who?'` and then dropped the device without saying which property.
The plug-in now logs unknown properties readably. It turned out Core Audio
needs:
- the plug-in's box list and clock-device list (empty is fine);
- the custom-property list on every object (empty);
- device properties like safety offset, latency and can-be-default
  answered in **every** scope, output included, even on an input-only device.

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
3. In **Terminal on the Mac itself** (not over ssh, because signing needs
   your unlocked login keychain), run:
   ```bash
   macos/build-signed.sh
   ```
   It generates the Xcode project, builds the Rust core and the app signed with
   your team, and lets Xcode create the App IDs and development profiles (and
   register the Mac) on first run. It then copies `netcam.app` to
   **/Applications**, because macOS only installs system extensions from there,
   and opens it. If macOS asks whether codesign may use your key, choose
   Always Allow. To work in Xcode instead: `cd macos && xcodegen && open
   Netcam.xcodeproj`.
4. (done by the script)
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
