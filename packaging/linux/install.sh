#!/usr/bin/env bash
# Install netcam as a boot-time Linux service. Run with sudo from the repo:
#   cargo build --release && sudo packaging/linux/install.sh
# By default the receiver finds the camera computer by broadcast on the local
# network. --from HOST subscribes to one host instead (needed across routers);
# it is kept in /etc/default/netcam, and omitting it on upgrades keeps it.
# Uninstall: sudo packaging/linux/install.sh --uninstall
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
[ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }

from=""
if [ "${1:-}" = --from ]; then
  from=${2:?--from needs a host}
fi

if [ "${1:-}" = --uninstall ]; then
  systemctl disable --now netcam.service 2>/dev/null || true
  systemctl --global disable netcam-mic.service 2>/dev/null || true
  rm -f /etc/systemd/user/netcam-mic.service
  rm -f /etc/systemd/system/netcam.service /usr/local/bin/netcam \
        /etc/modprobe.d/netcam.conf /etc/modules-load.d/netcam.conf /etc/default/netcam
  rm -rf /usr/local/share/doc/netcam
  systemctl daemon-reload
  echo "netcam removed (v4l2loopback stays loaded until reboot or: modprobe -r v4l2loopback)"
  exit 0
fi

bin="$repo/target/release/netcam"
[ -x "$bin" ] || { echo "build first: cargo build --release" >&2; exit 1; }

install -m 0755 "$bin" /usr/local/bin/netcam
install -m 0644 "$here/modprobe-netcam.conf" /etc/modprobe.d/netcam.conf
install -m 0644 "$here/modules-load-netcam.conf" /etc/modules-load.d/netcam.conf
install -m 0644 "$here/netcam.service" /etc/systemd/system/netcam.service
# The microphone runs per user (PipeWire is per user); enabled for every user.
install -m 0644 "$here/netcam-mic.service" /etc/systemd/user/netcam-mic.service
systemctl --global enable netcam-mic.service
install -D -m 0644 "$repo/README.md" /usr/local/share/doc/netcam/README.md
if [ -n "$from" ]; then
  printf '# Extra arguments for netcam recv (see netcam recv --help)\nNETCAM_RECV_ARGS="--from %s"\n' "$from" > /etc/default/netcam
elif [ ! -e /etc/default/netcam ]; then
  printf '# Extra arguments for netcam recv, e.g. --from 192.168.1.104\nNETCAM_RECV_ARGS=""\n' > /etc/default/netcam
fi

# Load the module now with netcam's options (reload if loaded with other options).
if [ "$(cat /sys/devices/virtual/video4linux/video10/name 2>/dev/null)" != netcam ] \
   || [ "$(cut -d, -f1 /sys/module/v4l2loopback/parameters/exclusive_caps 2>/dev/null)" != Y ]; then
  systemctl stop netcam.service 2>/dev/null || true
  modprobe -r v4l2loopback 2>/dev/null || { echo "v4l2loopback is busy: close apps using /dev/video10 and retry" >&2; exit 1; }
  modprobe v4l2loopback
fi

systemctl daemon-reload
systemctl enable netcam.service
systemctl restart netcam.service
sleep 1
systemctl --no-pager --lines=5 status netcam.service || true
echo
echo "Installed. The camera \"netcam\" is live now; desktop apps that started"
echo "before it may need: systemctl --user restart wireplumber (as your user), or a re-login."
echo
echo "The microphone \"netcam mic\" starts at your next login. To start it now, as your"
echo "user (not root):  systemctl --user daemon-reload && systemctl --user restart netcam-mic"
