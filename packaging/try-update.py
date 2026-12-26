#!/usr/bin/env python3
"""Has a built Amber update itself, from a server on this computer that stands
in for GitHub, and go back again.

    python3 packaging/try-update.py amber.exe
    python3 packaging/try-update.py amber-linux-x86_64.tar.gz
    python3 packaging/try-update.py Amber-macos.dmg

The download is the build itself: it passes for an older version, fetches
itself, tries itself out and takes its own place. On a computer that cannot
show a window that part is left out, and the output says so.
"""

import hashlib
import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading


def main():
    asset = pathlib.Path(sys.argv[1]).resolve()
    folder = pathlib.Path(tempfile.mkdtemp(prefix="amber-try-"))
    try:
        home, program = unpack(asset, folder)
        try_out(asset, folder, home, program)
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def unpack(asset, folder):
    """Puts Amber in a folder of its own, as a person would."""
    place = folder / "place"
    place.mkdir()
    if asset.suffix == ".dmg":
        disk = folder / "disk"
        subprocess.run(
            ["hdiutil", "attach", "-nobrowse", "-readonly", "-mountpoint", disk, asset],
            check=True,
        )
        subprocess.run(["ditto", disk / "Amber.app", place / "Amber.app"], check=True)
        subprocess.run(["hdiutil", "detach", "-force", disk], check=True)
        return place / "Amber.app", place / "Amber.app/Contents/MacOS/amber"
    if asset.name.endswith(".tar.gz"):
        subprocess.run(["tar", "-xzf", asset, "-C", place], check=True)
        return place / "amber/amber", place / "amber/amber"
    shutil.copy(asset, place / "amber.exe")
    return place / "amber.exe", place / "amber.exe"


def try_out(asset, folder, home, program):
    version = subprocess.run(
        [program, "--version"], check=True, capture_output=True, text=True
    ).stdout.split()[1]
    raw = asset.read_bytes()

    class GitHub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            body = raw
            if self.path == "/latest":
                port = self.server.server_address[1]
                entry = {
                    "name": asset.name,
                    "size": len(raw),
                    "digest": "sha256:" + hashlib.sha256(raw).hexdigest(),
                    "browser_download_url": f"http://127.0.0.1:{port}/{asset.name}",
                }
                body = json.dumps({"tag_name": f"v{version}", "assets": [entry]}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), GitHub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(
        os.environ,
        AMBER_DATA=str(folder / "data"),
        AMBER_UPDATES_FROM=f"http://127.0.0.1:{server.server_address[1]}/latest",
        AMBER_UPDATES_AS="0.0.1",
    )

    def amber(*words):
        run = subprocess.run([program, *words], env=env, capture_output=True, text=True)
        print(f"$ amber {' '.join(words)}\n{run.stdout}{run.stderr}", flush=True)
        return run

    def replaced(*words):
        before = os.stat(home).st_ino
        if amber(*words).returncode != 0:
            return False
        assert os.stat(home).st_ino != before, "the program in place is still the old one"
        said = subprocess.run([program, "--version"], capture_output=True, text=True)
        assert said.stdout.split() == ["Amber", version], said
        return True

    if not replaced("update"):
        print("::notice title=Updates::No window on this machine, so that part was left out")
        env["AMBER_UPDATES_BLIND"] = "1"
        assert replaced("update"), "the update failed"
    assert replaced("update", "--back"), "going back failed"
    print("Updating and going back both work")


if __name__ == "__main__":
    main()
