#!/usr/bin/env python3
"""Packs PNG images into a Windows .ico file with PNG-compressed entries.

    make-ico.py OUT.ico IN-16.png IN-32.png ... IN-256.png

Each input must be a square PNG of at most 256 pixels; entries are written in
the order given. Only the Python standard library is used.
"""
import struct
import sys

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def png_size(data, path):
    """Width and height from the IHDR chunk, which always comes first."""
    if data[:8] != PNG_SIGNATURE or data[12:16] != b"IHDR":
        sys.exit(f"{path}: not a PNG file")
    return struct.unpack(">II", data[16:24])


def build_ico(images):
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = len(header) + 16 * len(images)
    entries, blobs = [], []
    for width, height, data in images:
        # 0 stands for 256 in the one-byte width and height fields.
        entries.append(struct.pack("<BBBBHHII", width % 256, height % 256, 0, 0, 1, 32, len(data), offset))
        blobs.append(data)
        offset += len(data)
    return header + b"".join(entries) + b"".join(blobs)


def main(argv):
    if len(argv) < 3:
        sys.exit(__doc__.strip())
    images = []
    for path in argv[2:]:
        with open(path, "rb") as f:
            data = f.read()
        width, height = png_size(data, path)
        if width != height or width > 256:
            sys.exit(f"{path}: {width}x{height}, expected a square image of at most 256 pixels")
        images.append((width, height, data))
    with open(argv[1], "wb") as f:
        f.write(build_ico(images))


if __name__ == "__main__":
    main(sys.argv)
