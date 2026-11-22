#!/usr/bin/env bash
# Builds the seed corpora under corpus/<target>/ (git-ignored) from the
# repository's test inputs and, unless SKIP_RESVG=1, the resvg test suite
# (Apache-2.0 OR MIT) at the same pinned commit the reference-suite
# workflow uses. Seeds are inputs only: nothing here is committed.
# No pipefail: `find | head` ends find with SIGPIPE by design.
set -eu
cd "$(dirname "$0")"
root=..
RESVG_REF=${RESVG_REF:-433d0213a98d611793d105e08e141325e13720e3}
svgs=(corpus/.svgs)
mkdir -p corpus/{parse,render,css,path_data,png,image_href,scene} "${svgs[0]}"

cp "$root"/tests/data/regressions/*.svg "$root"/tests/data/*.svg "$root"/tests/data/*.svgz "${svgs[0]}/"
find "$root/assets" "$root/examples" -name '*.svg' -exec cp {} "${svgs[0]}/" \; 2>/dev/null || true

if [[ "${SKIP_RESVG:-0}" != 1 ]]; then
  if [[ ! -d resvg-tests/.git ]]; then
    git init -q resvg-tests
    git -C resvg-tests remote add origin https://github.com/linebender/resvg.git
    git -C resvg-tests sparse-checkout set crates/resvg/tests/tests
  fi
  git -C resvg-tests fetch -q --depth 1 origin "$RESVG_REF"
  git -C resvg-tests checkout -q FETCH_HEAD
  # Flatten into unique names; cap the count to keep corpora small.
  find resvg-tests/crates/resvg/tests/tests -name '*.svg' | head -n 2000 | while read -r f; do
    cp "$f" "${svgs[0]}/resvg-$(echo "$f" | tr '/' '_')"
  done
  find resvg-tests/crates/resvg/tests/tests -name '*.png' -size -16k | head -n 200 | while read -r f; do
    cp "$f" "corpus/png/resvg-$(echo "$f" | tr '/' '_')"
  done
fi

cp "${svgs[0]}"/* corpus/parse/
for f in "${svgs[0]}"/*.svg; do
  name=$(basename "$f")
  # render: first byte is the output size.
  { printf '\x20'; cat "$f"; } > "corpus/render/$name"
  # css: contents of <style> elements.
  perl -0ne 'while (/<style[^>]*>(.*?)<\/style>/sg) { print "$1\n" }' "$f" > "corpus/css/$name.css"
  # path_data: one d="…" per file, first byte is the stroke mode.
  perl -0ne 'my $i = 0; while (/\sd="([^"]*)"/g) { open(my $o, ">", "corpus/path_data/'"$name"'-" . $i++) or die; print $o "\x04$1"; last if $i >= 8 }' "$f"
  # image_href mode 2: the whole file as a nested SVG image.
  { printf '\x02'; cat "$f"; } > "corpus/image_href/$name"
done
find corpus/css -empty -delete
cp "$root"/tests/data/png/*.png corpus/png/
for f in corpus/png/*.png; do { printf '\x00'; cat "$f"; } > "corpus/image_href/png-$(basename "$f")"; done
# scene: byte programs have no natural seeds; libFuzzer starts from empty.
printf '\x10\x04\x40\x20\x00\x00\x08\x08' > corpus/scene/minimal
rm -rf "${svgs[0]}"
for d in corpus/*/; do echo "$d $(find "$d" -type f | wc -l)"; done
