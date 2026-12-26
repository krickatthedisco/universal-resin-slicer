#!/usr/bin/env python3
"""Asks osv.dev about every library in Cargo.lock, and fails when one has a
known security advisory. Needs nothing but Python and the network.

    python3 packaging/advisories.py
"""

import json
import pathlib
import sys
import tomllib
import urllib.request

LOCK = pathlib.Path(__file__).resolve().parent.parent / "Cargo.lock"


def ask(url, body=None):
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(url, data, {"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as reply:
        return json.load(reply)


def main():
    packages = [
        (p["name"], p["version"])
        for p in tomllib.loads(LOCK.read_text(encoding="utf-8"))["package"]
        if p.get("source", "").startswith("registry+")
    ]
    found = []
    for start in range(0, len(packages), 500):
        batch = packages[start : start + 500]
        queries = [
            {"package": {"ecosystem": "crates.io", "name": name}, "version": version}
            for name, version in batch
        ]
        answers = ask("https://api.osv.dev/v1/querybatch", {"queries": queries})
        for (name, version), answer in zip(batch, answers["results"], strict=True):
            found += [(name, version, v["id"]) for v in answer.get("vulns", [])]
    for name, version, advisory in found:
        about = ask(f"https://api.osv.dev/v1/vulns/{advisory}")
        print(f"{name} {version}: {advisory} {about.get('summary', '')}")
    print(f"{len(packages)} libraries, {len(found)} advisories")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
