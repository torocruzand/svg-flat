#!/bin/sh
# Assembles the GitHub Pages site into a directory (default: _site).
#
# The static files in site/ are copied as they are. The PNG images that
# need a raster (og-image.png for link previews, favicon-32.png and
# apple-touch-icon.png) are rendered from SVG by svg-flat itself, through
# the `render` example, and then recompressed: the example writes stored
# (uncompressed) PNG, which is 3 MB for a 1200 × 630 card.
#
# Run from the repository root: sh site/build.sh [output-dir]
set -eu

out="${1:-_site}"
mkdir -p "$out/assets"
cp site/index.html site/favicon.svg site/robots.txt site/sitemap.xml "$out/"
cp assets/*.svg "$out/assets/"

cargo build --quiet --release --example render
render() {
  cargo run --quiet --release --example render -- "$@"
}
render site/social-card.svg "$out/og-image.png" 1200 630
render site/favicon.svg "$out/favicon-32.png" 32 32
render site/favicon.svg "$out/apple-touch-icon.png" 180 180

# Recompress the IDAT data with zlib level 9; every other chunk is kept.
python3 -I - "$out/og-image.png" "$out/favicon-32.png" "$out/apple-touch-icon.png" <<'PY'
import struct, sys, zlib

SIG = b"\x89PNG\r\n\x1a\n"

def chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

for path in sys.argv[1:]:
    data = open(path, "rb").read()
    if data[:8] != SIG:
        sys.exit(f"{path}: not a PNG")
    pos, chunks, idat = 8, [], b""
    while pos < len(data):
        (size,) = struct.unpack(">I", data[pos:pos + 4])
        kind, body = data[pos + 4:pos + 8], data[pos + 8:pos + 8 + size]
        pos += 12 + size
        if kind == b"IDAT":
            idat += body
        else:
            chunks.append((kind, body))
    if not chunks or chunks[0][0] != b"IHDR":
        sys.exit(f"{path}: IHDR is not first")
    packed = chunk(b"IDAT", zlib.compress(zlib.decompress(idat), 9))
    rest = b"".join(chunk(k, b) for k, b in chunks[1:])
    open(path, "wb").write(SIG + chunk(*chunks[0]) + packed + rest)
PY
