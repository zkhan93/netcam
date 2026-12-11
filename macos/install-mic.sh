#!/usr/bin/env bash
# Build the "netcam mic" Core Audio plug-in, install it, restart Core Audio.
# Run in Terminal on the Mac itself (signing needs your unlocked keychain);
# it asks for your password once, for sudo (installing into /Library and
# restarting coreaudiod).
#
#   macos/install-mic.sh            build + install
#   macos/install-mic.sh --remove   uninstall
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
dest=/Library/Audio/Plug-Ins/HAL/netcam-mic.driver
if [ "${1:-}" = --remove ]; then
  sudo rm -rf "$dest" && sudo killall coreaudiod
  echo "netcam mic removed"; exit 0
fi
[ -f Local.xcconfig ] || { echo "create macos/Local.xcconfig first (see Config.xcconfig)" >&2; exit 1; }
xcodegen -q
xcodebuild -project Netcam.xcodeproj -scheme NetcamMic -configuration Release \
  -derivedDataPath build -allowProvisioningUpdates build | grep -E "error|BUILD (SUCCEEDED|FAILED)" || true
src=build/Build/Products/Release/netcam-mic.driver
codesign --verify --strict "$src"
sudo rm -rf "$dest"
sudo cp -R "$src" "$dest"
sudo killall coreaudiod   # Core Audio restarts by itself and loads the plug-in
sleep 2
echo "Installed $dest. \"netcam mic\" should now be in Sound settings and every app's mic list."
echo "Log: log stream --predicate 'subsystem == \"netcam.mic\"'"
