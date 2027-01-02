#!/bin/sh
# A preview from dfv-server with curl:  thumbnail.sh PICTURE OUT.jpg
# DFV_SERVER (http://127.0.0.1:8790) is its address, DFV_SERVER_TOKEN its token, if it has one.
set -eu
server="${DFV_SERVER:-http://127.0.0.1:8790}"
# --fail-with-body: an error is told in the file that is written, and by curl's exit code.
curl --silent --show-error --fail-with-body \
     ${DFV_SERVER_TOKEN:+--header "Authorization: Bearer $DFV_SERVER_TOKEN"} \
     --data-binary "@$1" --output "$2" \
     "$server/v1/thumbnail?width=256&height=256&format=jpeg"
