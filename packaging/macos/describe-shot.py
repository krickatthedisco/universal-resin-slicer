#!/usr/bin/env python3
"""Says how much of a screenshot shows Amber's window, for CI.

    python3 packaging/macos/describe-shot.py shot.png

The runner's screenshots cannot always be downloaded, so this counts the
pixels in Amber's dark background and its orange accent and prints the
shares as a GitHub notice. Shrink the picture first (`sips -Z 480`): the
reader is plain Python. It reads 8-bit PNGs that are not interlaced.
"""

import struct
import sys
import zlib

BACKGROUND = [(28, 31, 36), (30, 33, 37)]
ACCENT = [(176, 92, 32)]


def read_png(path):
    with open(path, "rb") as file:
        data = file.read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    at = 8
    idat = []
    width = height = depth = kind = interlace = None
    while at < len(data):
        length, tag = struct.unpack(">I4s", data[at : at + 8])
        body = data[at + 8 : at + 8 + length]
        at += 12 + length
        if tag == b"IHDR":
            width, height, depth, kind, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif tag == b"IDAT":
            idat.append(body)
        elif tag == b"IEND":
            break
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(kind)
    if depth != 8 or interlace != 0 or channels is None:
        raise ValueError(f"unsupported PNG: depth {depth}, colour type {kind}, interlace {interlace}")
    raw = zlib.decompress(b"".join(idat))
    stride = width * channels
    rows = []
    previous = bytearray(stride)
    at = 0
    for _ in range(height):
        method = raw[at]
        line = bytearray(raw[at + 1 : at + 1 + stride])
        at += 1 + stride
        for i in range(stride):
            left = line[i - channels] if i >= channels else 0
            up = previous[i]
            corner = previous[i - channels] if i >= channels else 0
            if method == 1:
                line[i] = (line[i] + left) & 255
            elif method == 2:
                line[i] = (line[i] + up) & 255
            elif method == 3:
                line[i] = (line[i] + (left + up) // 2) & 255
            elif method == 4:
                guess = left + up - corner
                a, b, c = abs(guess - left), abs(guess - up), abs(guess - corner)
                near = left if a <= b and a <= c else (up if b <= c else corner)
                line[i] = (line[i] + near) & 255
        rows.append(line)
        previous = line
    pixels = []
    for line in rows:
        for x in range(width):
            p = line[x * channels : x * channels + channels]
            pixels.append((p[0], p[0], p[0]) if channels < 3 else (p[0], p[1], p[2]))
    return width, height, pixels


def near(pixel, colours, slack):
    return any(all(abs(a - b) <= slack for a, b in zip(pixel, colour)) for colour in colours)


def main():
    path = sys.argv[1]
    try:
        width, height, pixels = read_png(path)
    except (OSError, ValueError, zlib.error) as err:
        print(f"::warning title=Screenshot::Could not read {path}: {err}")
        return
    total = len(pixels)
    dark = sum(near(p, BACKGROUND, 10) for p in pixels)
    accent = sum(near(p, ACCENT, 18) for p in pixels)
    colours = len({(p[0] // 16, p[1] // 16, p[2] // 16) for p in pixels})
    print(
        f"::notice title=Screenshot::{width}x{height} after shrinking: "
        f"{100 * dark / total:.1f}% Amber's dark background, "
        f"{100 * accent / total:.2f}% its orange accent, {colours} colours."
    )


if __name__ == "__main__":
    main()
