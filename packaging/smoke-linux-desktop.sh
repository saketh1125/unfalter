#!/usr/bin/env bash
set -euo pipefail

smoke_home=$(mktemp -d)
smoke_group=$(id -gn nobody)
chown "nobody:$smoke_group" "$smoke_home"
install -d -o nobody -g "$smoke_group" -m 0700 "$smoke_home/runtime"
cd "$smoke_home"

timeout --kill-after=5s 30s runuser -u nobody -- env \
  HOME="$smoke_home" XDG_RUNTIME_DIR="$smoke_home/runtime" GDK_BACKEND=x11 \
  xvfb-run -a dbus-run-session -- bash -eu -c '
    /usr/bin/unfalter-desktop &
    app=$!
    xdotool search --sync --onlyvisible --name "^Unfalter$" &
    window_search=$!
    trap "kill $app $window_search 2>/dev/null || true; wait $app $window_search || true" EXIT
    wait -n "$app" "$window_search"
    kill -0 "$app"
  '
