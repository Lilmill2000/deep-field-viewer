#!/usr/bin/env bash
# Starts the container that build.sh made, with the line of docs/SERVER.md, and asks it: its health, a picture, what it
# says without a token. Its name, network and volume are its own, and are removed at the end.
#
#     packaging/server/try_image.sh [IMAGE]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
image="${1:-dfv-server:$(python3 packaging/server/pack.py names | sed -n 's/^version=//p')}"
me="dfv-try-$$"
work="$(mktemp -d)"
trap 'docker rm -f "$me" > /dev/null 2>&1 || true; docker volume rm "$me" > /dev/null 2>&1 || true; rm -rf "$work"' EXIT
stop() { echo "FAILED: $*" >&2; docker logs "$me" 2>&1 | tail -n 20 >&2; exit 1; }
hard=(--read-only --cap-drop ALL --security-opt no-new-privileges --memory 2g --memory-swap 2g --pids-limit 512 -v "$me:/work")

if said="$(timeout 20 docker run --rm "${hard[@]}" "$image" 2>&1)"; then stop "it runs without a token"; fi
echo "without a token: $said"

DFV_SERVER_TOKEN="$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')"
export DFV_SERVER_TOKEN
docker run -d --name "$me" -e DFV_SERVER_TOKEN -p 127.0.0.1::8790 "${hard[@]}" "$image" > /dev/null
for _ in $(seq 60); do
    health="$(docker inspect --format '{{.State.Health.Status}}' "$me")"
    [ "$health" = starting ] || break
    sleep 1
done
[ "$health" = healthy ] || stop "its health is $health: $(docker inspect --format '{{json .State.Health.Log}}' "$me")"
echo "healthy"
DFV_SERVER="http://$(docker port "$me" 8790/tcp | head -n 1)"
export DFV_SERVER
curl -fsS -H "Authorization: Bearer $DFV_SERVER_TOKEN" "$DFV_SERVER/v1/status"; echo
# (The repository's own pictures: a PNG, and a drawing with letters, for the fonts.)
sh packaging/server/examples/thumbnail.sh docs/icon.png "$work/a.jpg" || stop "$(cat "$work/a.jpg")"
python3 packaging/server/examples/thumbnail.py docs/view.jpg "$work/b.jpg"
letters() { echo "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='60'><rect width='200' height='60' fill='white'/><text x='5' y='45' font-family='sans-serif' font-size='40'>$1</text></svg>"; }
letters Deep > "$work/1.svg"
letters "" > "$work/2.svg"
for n in 1 2; do sh packaging/server/examples/thumbnail.sh "$work/$n.svg" "$work/$n.jpg" || stop "$(cat "$work/$n.jpg")"; done
! cmp -s "$work/1.jpg" "$work/2.jpg" || stop "letters aren't drawn: no fonts"
docker stop "$me" > /dev/null
[ "$(docker inspect --format '{{.State.ExitCode}}' "$me")" = 0 ] || stop "stopped, it ended with $(docker inspect --format '{{.State.ExitCode}}' "$me")"
echo "ok: $image"
