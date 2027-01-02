#!/bin/sh
# Builds the Arch package of dfv-server, installs it and starts the program, in a container of archlinux:base-devel:
#
#     try.sh FOLDER PACKAGES    FOLDER is this one, PACKAGES holds dfv-server-*-linux-x64.tar.gz
set -eu
mkdir /tmp/arch
cp "$2"/dfv-server-*.tar.gz /tmp/arch
cp "$1/dfv-server.PKGBUILD" /tmp/arch/PKGBUILD
# (makepkg won't run as root.)
useradd builder
chown -R builder /tmp/arch
cd /tmp/arch
su builder -c 'HOME=/tmp/arch makepkg --nodeps'
pacman -U --noconfirm dfv-server-*.pkg.tar.*
dfv-server --version
systemd-analyze verify --man=no dfv-server.service
XDG_RUNTIME_DIR=/tmp systemd-analyze verify --man=no --user /usr/lib/systemd/user/dfv-server.service
[ "$(stat -c %a /etc/dfv-server.env)" = 600 ]
echo "ok: the Arch package"
