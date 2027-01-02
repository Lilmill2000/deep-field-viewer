#!/usr/bin/env bash
# Has systemd read both units of dfv-server, where they lie and as they are. It starts and installs nothing.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# (systemd-analyze wants the program to be there, and the name to be a unit's.)
sed "s|/usr/local/bin/dfv-server|/bin/true|" dfv-server.service > "$work/dfv-server.service"
mkdir "$work/user"
sed "s|%h/.local/bin/dfv-server|/bin/true|" dfv-server.user.service > "$work/user/dfv-server.service"
systemd-analyze verify --man=no "$work/dfv-server.service"
systemd-analyze verify --man=no --user "$work/user/dfv-server.service"
echo "Both units are ones that $(systemctl --version | head -n 1) reads"
