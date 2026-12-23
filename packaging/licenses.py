#!/usr/bin/env python3
"""Writes assets/licenses.txt: the licenses of everything built into Amber.

Amber shows the file under Help -> Licenses and prints it with
`amber --licenses`, and the Linux and macOS downloads carry a copy. Run
this after Cargo.lock or the bundled fonts change:

    python3 packaging/licenses.py          # write the file
    python3 packaging/licenses.py --check  # fail if it is out of date

It asks `cargo metadata` which packages go into Amber on each system it
ships for, and copies each package's own license files. A few packages are
published without one; their project's text is kept in packaging/licenses/.
"""

import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "assets", "licenses.txt")
KEPT = os.path.join(ROOT, "packaging", "licenses")
FONTS = os.path.join(ROOT, "assets", "fonts")
TEXTURES = os.path.join(ROOT, "assets", "textures", "README.md")

# The systems the downloads are built for.
TARGETS = [
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-linux-android",
    "x86_64-linux-android",
]

# File names that hold a package's license or notices.
LICENSE_NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE")

# Packages published without a license file: the text from their project.
UPSTREAM = {
    "accesskit": "accesskit-LICENSE-MIT.txt",
    "dashu-base": "dashu-LICENSE-MIT.txt",
    "dashu-ratio": "dashu-LICENSE-MIT.txt",
    "ecolor": "egui-LICENSE-MIT.txt",
    "eframe": "egui-LICENSE-MIT.txt",
    "egui": "egui-LICENSE-MIT.txt",
    "egui-wgpu": "egui-LICENSE-MIT.txt",
    "egui-winit": "egui-LICENSE-MIT.txt",
    "egui_glow": "egui-LICENSE-MIT.txt",
    "emath": "egui-LICENSE-MIT.txt",
    "epaint": "egui-LICENSE-MIT.txt",
    "epaint_default_fonts": "egui-LICENSE-MIT.txt",
    "jni": "jni-rs-LICENSE-MIT.txt",
    "jni-macros": "jni-rs-LICENSE-MIT.txt",
    "jni-sys-macros": "jni-sys-LICENSE-MIT.txt",
    "ndk": "ndk-LICENSE-MIT.txt",
    "ndk-context": "ndk-LICENSE-MIT.txt",
    "ndk-sys": "ndk-LICENSE-MIT.txt",
    "lyon_geom": "lyon-LICENSE-MIT.txt",
    "lyon_path": "lyon-LICENSE-MIT.txt",
    "lyon_tessellation": "lyon-LICENSE-MIT.txt",
    "profiling": "profiling-LICENSE-MIT.txt",
    "rusty_h264-common": "rusty_h264-LICENSE.txt",
    "rusty_h264-decoder": "rusty_h264-LICENSE.txt",
    "clipboard-win": "clipboard-win-LICENSE.txt",
    "dispatch": "dispatch-LICENSE-MIT.txt",
    "block2": "objc2-LICENSE-MIT.txt",
    "dispatch2": "objc2-LICENSE-MIT.txt",
    "objc-sys": "objc2-LICENSE-MIT.txt",
}


def upstream(name):
    """The kept text for a package published without one, if there is one."""
    if name in UPSTREAM:
        return UPSTREAM[name]
    # objc2 and its framework packages (objc2-app-kit, objc2-foundation...).
    if name == "objc2" or name.startswith("objc2-"):
        return "objc2-LICENSE-MIT.txt"
    return None

# Fonts and icons a package carries, with their own licenses.
CARRIED = {
    "epaint_default_fonts": [
        "fonts/Hack-Regular.txt",
        "fonts/OFL.txt",
        "fonts/UFL.txt",
        "fonts/egui-icons.txt",
        "fonts/emoji-icon-font-mit-license.txt",
    ],
}
CARRIED_KEPT = {
    # The Phosphor icon font inside egui-phosphor.
    "egui-phosphor": ["phosphor-icons-LICENSE.txt"],
}

RULE = "-" * 72
APACHE_END = "END OF TERMS AND CONDITIONS"
OFL_START = "This Font Software is licensed under the SIL Open Font License"
NONE = "(from the project; the package has none)"


def shipped_packages():
    """Every package built into Amber for any of TARGETS, by id."""
    packages = {}
    shipped = set()
    for target in TARGETS:
        meta = json.loads(
            subprocess.run(
                [
                    "cargo",
                    "metadata",
                    "--format-version",
                    "1",
                    "--locked",
                    "--filter-platform",
                    target,
                ],
                cwd=ROOT,
                check=True,
                stdout=subprocess.PIPE,
            ).stdout
        )
        for package in meta["packages"]:
            packages[package["id"]] = package
        nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
        root = meta["resolve"]["root"]
        stack = [root]
        reached = set()
        while stack:
            node = stack.pop()
            if node in reached:
                continue
            reached.add(node)
            for dep in nodes[node]["deps"]:
                # Only what is linked in: not build scripts' or tests' helpers.
                if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                    stack.append(dep["pkg"])
        reached.discard(root)
        shipped |= reached
    return sorted(
        (packages[i] for i in shipped), key=lambda p: (p["name"], version_key(p["version"]))
    )


def version_key(version):
    parts = []
    for piece in version.replace("-", ".").replace("+", ".").split("."):
        parts.append((0, int(piece), "") if piece.isdigit() else (1, 0, piece))
    return parts


def read(path):
    with open(path, encoding="utf-8", errors="replace") as file:
        text = file.read()
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").split("\n")]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


def license_files(package):
    """(label, text) for each license text that goes with a package."""
    folder = os.path.dirname(package["manifest_path"])
    names = sorted(
        name
        for name in os.listdir(folder)
        if name.upper().startswith(LICENSE_NAMES) and os.path.isfile(os.path.join(folder, name))
    )
    named = package.get("license_file")
    if named and os.path.basename(named) not in names:
        names.append(named)
    texts = [(name, read(os.path.join(folder, name))) for name in names]
    texts = chosen_texts(package.get("license") or "", texts)
    kept = upstream(package["name"])
    if not texts and kept:
        texts.append((f"{kept} {NONE}", read(os.path.join(KEPT, kept))))
    for name in CARRIED.get(package["name"], []):
        texts.append((name, read(os.path.join(folder, name))))
    for kept in CARRIED_KEPT.get(package["name"], []):
        texts.append((f"{kept} (from the project)", read(os.path.join(KEPT, kept))))
    return texts


# When a package offers a choice, Amber takes the first of these it offers.
PREFERRED = [
    "MIT",
    "MIT-0",
    "0BSD",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "BSL-1.0",
    "Unlicense",
    "CC0-1.0",
    "Apache-2.0",
]


def split_top(expression, word):
    """Splits an SPDX expression at `word` outside parentheses."""
    parts, depth, start = [], 0, 0
    tokens = expression.replace("(", " ( ").replace(")", " ) ").split()
    for index, token in enumerate(tokens):
        if token == "(":
            depth += 1
        elif token == ")":
            depth -= 1
        elif token == word and depth == 0:
            parts.append(tokens[start:index])
            start = index + 1
    parts.append(tokens[start:])
    return [" ".join(part) for part in parts]


def unwrap(expression):
    expression = expression.strip()
    while expression.startswith("(") and expression.endswith(")"):
        inner = expression[1:-1]
        if inner.count("(") != inner.count(")"):
            break
        expression = inner.strip()
    return expression


def chosen_licenses(expression):
    """The licenses Amber takes a package under, from its SPDX expression."""
    expression = unwrap(expression.replace("/", " OR "))
    if not expression:
        return set()
    parts = split_top(expression, "AND")
    if len(parts) > 1:
        chosen = set()
        for part in parts:
            chosen |= chosen_licenses(part)
        return chosen
    options = [unwrap(option) for option in split_top(expression, "OR")]
    if len(options) > 1:
        for preferred in PREFERRED:
            if preferred in options:
                return {preferred}
        return chosen_licenses(options[0])
    # One license, perhaps with an exception: "Apache-2.0 WITH LLVM-exception".
    return {expression.split(" WITH ")[0].strip()}


def kind_of(name, text):
    """The license a file holds, or None when it is a notice or not clear."""
    upper = name.upper()
    for hint, kind in [
        ("APACHE", "Apache-2.0"),
        ("MIT0", "MIT-0"),
        ("MIT-0", "MIT-0"),
        ("MIT", "MIT"),
        ("GPL", "GPL"),
        ("ZLIB", "Zlib"),
        ("0BSD", "0BSD"),
        ("UNICODE", "Unicode-3.0"),
        ("BOOST", "BSL-1.0"),
        ("CC0", "CC0-1.0"),
    ]:
        if hint in upper:
            return kind
    if upper.startswith(("NOTICE", "COPYRIGHT")):
        return None
    flat = squash(text)
    found = set()
    if "Apache License" in flat and "Version 2.0" in flat:
        found.add("Apache-2.0")
    if "Permission is hereby granted, free of charge" in flat:
        found.add("MIT")
    if "Redistribution and use in source and binary forms" in flat:
        found.add("BSD")
    if "Boost Software License" in flat:
        found.add("BSL-1.0")
    if "UNICODE LICENSE" in flat.upper() and "UNICODE, INC." in flat.upper():
        found.add("Unicode-3.0")
    if "This is free and unencumbered software released into the public domain" in flat:
        found.add("Unlicense")
    if "altered source versions must be plainly marked" in flat:
        found.add("Zlib")
    return found.pop() if len(found) == 1 else None


def chosen_texts(expression, texts):
    """Only the texts of the licenses Amber takes the package under, and its
    notices. Everything stays when that cannot be told."""
    chosen = chosen_licenses(expression)
    if not chosen:
        return texts
    bsd = {"BSD-2-Clause", "BSD-3-Clause", "0BSD"}
    kept = []
    for name, text in texts:
        kind = kind_of(name, text)
        if kind is None or kind in chosen or (kind == "BSD" and chosen & bsd):
            kept.append((name, text))
    if not any(kind_of(name, text) is not None for name, text in kept):
        return texts
    return kept


def squash(text):
    return " ".join(text.split())


def build():
    out = []
    out.append("Amber's licenses")
    out.append("================")
    out.append("")
    out.append(
        "Amber is free software under the MIT License, the first text below.\n"
        "It is built with the open-source libraries and fonts listed after it,\n"
        "whose licenses ask that these notices go with every copy. Where a\n"
        "library offers a choice of licenses, Amber takes it under the MIT\n"
        "License if that is one of them, or else the shortest permissive one,\n"
        "and only that text is here. Texts that repeat are given once.\n"
        "This file is made by packaging/licenses.py; do not edit it by hand."
    )
    out.append("")
    out.append(RULE)
    # No version number, so a release does not change the file.
    out.append("Amber")
    out.append("")
    out.append(read(os.path.join(ROOT, "LICENSE")))

    out.append("")
    out.append(RULE)
    out.append("Fonts that come with Amber for the Text tool (assets/fonts)")
    # Each font's notice, then the license they share, once.
    bodies = []
    for name in sorted(os.listdir(FONTS)):
        if name.endswith("-OFL.txt"):
            text = read(os.path.join(FONTS, name))
            notice, mark, body = text.partition(OFL_START)
            out.append("")
            out.append(f"{name[: -len('-OFL.txt')]}:")
            out.append(notice.strip() if mark else text)
            if mark and squash(mark + body) not in [squash(b) for b in bodies]:
                bodies.append(mark + body)
    for body in bodies:
        out.append("")
        out.append(body)

    out.append("")
    out.append(RULE)
    out.append("Scanned textures that come with Amber for the Texture tool (assets/textures)")
    out.append("")
    out.append(
        "Surfaces scanned by Poly Haven (https://polyhaven.com) and given to\n"
        "everyone under CC0 1.0: no rights reserved. They need no notice; this\n"
        "says where each came from and who scanned it."
    )
    out.append("")
    for line in read(TEXTURES).splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) != 3 or not cells[0].endswith(".png"):
            continue
        title, _, link = cells[1].partition("](")
        out.append(f"{cells[0]}: {title.lstrip('[')} by {cells[2]}, {link.rstrip(')')}")

    shown = {}
    apache = {}
    missing = []
    for package in shipped_packages():
        name = f"{package['name']} {package['version']}"
        out.append("")
        out.append(RULE)
        header = name
        if package.get("license"):
            header += f" ({package['license']})"
        out.append(header)
        if package.get("repository"):
            out.append(package["repository"])
        texts = license_files(package)
        if not texts:
            missing.append(name)
        # A text taken from the project names no one for this version, so
        # say who the package itself names.
        if package.get("authors") and any(label.endswith(NONE) for label, _ in texts):
            out.append("Authors: " + ", ".join(package["authors"]))
        for label, text in texts:
            out.append("")
            key = squash(text)
            if key in shown:
                out.append(f"{label}: the same text as {shown[key]} above.")
                continue
            here = f"{name}'s {label.split(' ')[0]}"
            shown[key] = here
            # Apache License texts differ mostly in their appendix: give the
            # terms once, and an appendix only where a package filled it in.
            terms, end, appendix = text.partition(APACHE_END)
            if end and "Apache License" in terms:
                if squash(terms) in apache:
                    out.append(
                        f"{label}: the Apache License 2.0, the same terms as {apache[squash(terms)]} above."
                    )
                    if "[yyyy]" not in appendix and appendix.strip():
                        out.append("")
                        out.append(appendix.strip("\n"))
                    continue
                apache[squash(terms)] = here
            out.append(f"{label}:")
            out.append("")
            out.append(text)
    out.append("")
    if missing:
        sys.exit(
            "No license text for: "
            + ", ".join(missing)
            + ". Add the project's text to packaging/licenses/ and to UPSTREAM."
        )
    return "\n".join(out)


def main():
    text = build()
    if "--check" in sys.argv[1:]:
        try:
            current = read_raw(OUT)
        except FileNotFoundError:
            current = ""
        if current != text:
            sys.exit(f"{OUT} is out of date: run python3 packaging/licenses.py")
        print(f"{OUT} is up to date.")
        return
    with open(OUT, "w", encoding="utf-8", newline="\n") as file:
        file.write(text)
    print(f"Wrote {OUT} ({len(text) // 1024} KB).")


def read_raw(path):
    with open(path, encoding="utf-8", newline="") as file:
        return file.read()


if __name__ == "__main__":
    main()
