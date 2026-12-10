#!/bin/sh
# Opens dist/Amber.app, waits, and checks that Amber is still running and
# that its 3D view started. Leaves a screenshot at $1 (default
# dist/window.png). Runs on a Mac, after make-app.sh.
set -u

root=$(cd "$(dirname "$0")/../.." && pwd)
app="$root/dist/Amber.app"
shot=${1:-"$root/dist/window.png"}
logs=$(mktemp -d)
wait_seconds=25

if ! open -n "$app" --stdout "$logs/out.txt" --stderr "$logs/err.txt"; then
    echo "open could not start the app, so starting the program directly."
    "$app/Contents/MacOS/amber" >"$logs/out.txt" 2>"$logs/err.txt" &
fi
sleep "$wait_seconds"

running=no
if pgrep -f "Amber.app/Contents/MacOS/amber" >/dev/null; then
    running=yes
    screencapture -x "$shot" || echo "No screenshot: screencapture failed."
    pkill -f "Amber.app/Contents/MacOS/amber"
fi

echo "What Amber printed:"
cat "$logs/out.txt" "$logs/err.txt" 2>/dev/null

if [ "$running" = no ]; then
    echo "::error title=Window::Amber closed within $wait_seconds seconds of opening."
    tail -n 15 "$logs/err.txt" 2>/dev/null | while IFS= read -r line; do
        echo "::error title=Amber said::$line"
    done
    exit 1
fi
if grep -q "failed to start" "$logs/err.txt" 2>/dev/null; then
    echo "::error title=Window::$(grep "failed to start" "$logs/err.txt" | head -n 1)"
    exit 1
fi
echo "::notice title=Window::Amber opened and was still running after $wait_seconds seconds, and its 3D view started."
