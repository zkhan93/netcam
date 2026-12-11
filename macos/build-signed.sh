#!/usr/bin/env bash
# Build netcam.app signed with your team, install it in /Applications, open it.
# Run in Terminal on the Mac itself (not over ssh): signing needs your unlocked
# login keychain. macOS may ask once to let codesign use your key: Always Allow.
#
#   macos/build-signed.sh
#
# Needs macos/Local.xcconfig with DEVELOPMENT_TEAM and NETCAM_BUNDLE_PREFIX.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
[ -f Local.xcconfig ] || { echo "create macos/Local.xcconfig first (see Config.xcconfig)" >&2; exit 1; }
xcodegen -q
log=build/last-build.log
mkdir -p build
if ! xcodebuild -project Netcam.xcodeproj -scheme Netcam -configuration Debug \
  -derivedDataPath build -allowProvisioningUpdates -allowProvisioningDeviceRegistration \
  build >"$log" 2>&1; then
  grep -E "error|BUILD FAILED" "$log" | tail -20
  if grep -q errSecInternalComponent "$log"; then
    echo "Signing failed: the login keychain is locked (this happens over ssh)." >&2
    echo "Run this in Terminal on the Mac itself, or first: security unlock-keychain" >&2
  fi
  echo "Build failed; nothing installed. Full log: macos/$log" >&2
  exit 1
fi
echo "BUILD SUCCEEDED"
app=build/Build/Products/Debug/netcam.app
codesign --verify --deep --strict "$app"
# macOS only activates system extensions from apps in /Applications.
osascript -e 'tell application "netcam" to quit' >/dev/null 2>&1 || true
rm -rf /Applications/netcam.app
cp -R "$app" /Applications/
echo "Installed /Applications/netcam.app"
open /Applications/netcam.app
echo "Now click \"Install camera\" and allow it in System Settings when asked."
