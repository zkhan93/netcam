#!/usr/bin/env bash
# Runs ON the camera computer (the Pi), with sudo. deploy.sh copies it there.
#   sudo ./install.sh            install/upgrade and start netcam-send
#   sudo ./install.sh --uninstall
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }
if [ "${1:-}" = --uninstall ]; then
  systemctl disable --now netcam-send.service 2>/dev/null || true
  rm -f /etc/systemd/system/netcam-send.service /usr/local/bin/netcam
  systemctl daemon-reload
  echo "netcam-send removed"; exit 0
fi
install -m 0755 "$here/netcam" /usr/local/bin/netcam
install -m 0644 "$here/netcam-send.service" /etc/systemd/system/netcam-send.service
systemctl daemon-reload
systemctl enable netcam-send.service
systemctl restart netcam-send.service
sleep 1
systemctl --no-pager --lines=4 status netcam-send.service || true
echo
echo "netcam-send is running. It waits on UDP 5001 and opens the camera only while"
echo "a receiver is subscribed. Receivers on this network find it automatically."
