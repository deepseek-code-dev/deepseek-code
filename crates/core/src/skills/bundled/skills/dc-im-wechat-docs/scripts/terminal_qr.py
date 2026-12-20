"""Render the last complete dcl WeChat terminal QR without decoding its contents."""
import struct
import sys
import tempfile
import zlib
from pathlib import Path


def latest_qr(lines):
    rows = []
    latest = None
    for line in lines:
        row = line.rstrip("\r\n")
        if not rows:
            if not (29 <= len(row) <= 185 and len(row) % 4 == 1 and set(row) == {"█"}):
                continue
        elif len(row) != len(rows[0]) or not set(row) <= set("█▀▄ "):
            rows = []
            continue
        rows.append(row)
        if len(rows) * 2 == len(row) + 1:
            if row == "▀" * len(row):
                latest = rows
            rows = []
    if latest is None:
        raise SystemExit("No complete dcl login QR found in this output.")
    return latest


def chunk(kind, data):
    return (struct.pack(">I", len(data)) + kind + data
            + struct.pack(">I", zlib.crc32(kind + data)))


def render(rows, scale=10):
    # Dense1x2 prints white foreground on black. The last half-row is padding.
    width = len(rows[0])
    side = width * scale
    header = struct.pack(">IIBBBBB", side, side, 8, 0, 0, 0, 0)
    pixels = bytearray()
    for y in range(width):
        white = ("█▀", "█▄")[y % 2]
        line = b"".join((b"\xff" if c in white else b"\x00") * scale for c in rows[y // 2])
        pixels.extend((b"\x00" + line) * scale)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: terminal_qr.py LOGIN_STDOUT")
    with Path(sys.argv[1]).open(encoding="utf-8") as stream:
        image = render(latest_qr(stream))
    folder = Path("temp")
    folder.mkdir(exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=folder, prefix="wechat-", suffix=".png", delete=False) as out:
        out.write(image)
        print(Path(out.name).resolve())
