#!/bin/sh
# Tries the engine's packages as somebody who has just fetched them (goal G9 of docs/ENGINE_DESIGN.md), in a container
# as it comes:
#
#     try.sh FOLDER    FOLDER holds dfv-server-*-linux-*.tar.gz and deepfield-*-linux-*.tar.gz; it is only read
#
# The examples in curl, Python and C are run as they lie in the packages. Python, curl, a C compiler and pkg-config are
# installed first, so this runs in containers only.
set -eu
folder="$(cd "$1" && pwd)"
work="$(mktemp -d)"
server=
trap 'kill $server 2> /dev/null || true; rm -rf "$work"' EXIT
cd "$work"
stop() { echo "FAILED: $*" >&2; [ ! -f log.txt ] || tail -n 20 log.txt >&2; exit 1; }

# shellcheck source=/dev/null
. /etc/os-release
echo "$PRETTY_NAME, $(uname -m), $(ldd --version 2>&1 | head -n 1)"
case "$ID" in
    debian | ubuntu) apt-get update -qq && apt-get install -yqq --no-install-recommends python3 curl gcc libc6-dev pkg-config > /dev/null 2>&1 ;;
    fedora) dnf install -yq python3 curl gcc pkgconf-pkg-config gzip tar > /dev/null 2>&1 ;;
    arch) pacman -Sy --noconfirm --needed python curl gcc pkgconf > /dev/null 2>&1 ;;
    *) stop "What to install on $ID isn't known here" ;;
esac

for f in "$folder"/dfv-server-*.tar.gz "$folder"/deepfield-*.tar.gz; do tar -xzf "$f"; done
mv dfv-server-* server
mv deepfield-* library

# A picture of 640 x 480 pixels that needs nothing to make: 921,600 digits.
{ printf 'P6\n640 480\n255\n'; seq 1 200000 | tr -d '\n' | head -c 921600; } > a.ppm
jpeg() { [ "$(od -An -tx1 -N3 "$1" | tr -d ' \n')" = ffd8ff ] || stop "$1 is no JPEG: $(head -c 300 "$1")"; }

DFV_SERVER_TOKEN="$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')"
export DFV_SERVER_TOKEN
./server/dfv-server --work "$work/jobs" > log.txt 2>&1 &
server=$!
n=0
until ./server/dfv-server check > /dev/null 2>&1; do
    n=$((n + 1))
    [ "$n" -lt 50 ] || stop "no answer after 10 seconds"
    kill -0 "$server" 2> /dev/null || stop "the server has ended"
    sleep 0.2
done
curl -fsS -H "Authorization: Bearer $DFV_SERVER_TOKEN" http://127.0.0.1:8790/v1/status; echo

sh server/examples/thumbnail.sh a.ppm curl.jpg || stop "the example in curl: $(cat curl.jpg)"
jpeg curl.jpg
python3 server/examples/thumbnail.py a.ppm python.jpg || stop "the example in Python"
jpeg python.jpg
[ "$(sha256sum < curl.jpg)" = "$(sha256sum < python.jpg)" ] || stop "curl and Python got different pictures"
# A broken file is an answer, and the server is there afterwards.
printf 'P6\n640 480\n255\n' > cut.ppm
python3 server/examples/thumbnail.py cut.ppm no.jpg > said.txt 2>&1 && echo "(a file without pixels gave a picture)" || tail -n 1 said.txt
./server/dfv-server check || stop "the server is gone after a broken file"

PKG_CONFIG_PATH="$work/library/lib/pkgconfig"
export PKG_CONFIG_PATH
for example in library/examples/*.c; do
    # shellcheck disable=SC2046
    gcc -Wall -Wextra -Werror "$example" -o example $(pkg-config --cflags --libs deepfield) -Wl,-rpath,"$work/library/lib" -lpthread || stop "$example: not compiled"
    ./example a.ppm c.jpg || stop "$example"
    jpeg c.jpg
done
kill "$server"
wait "$server" || stop "the server ended with $?"
server=
echo "ok: curl, Python and C"
