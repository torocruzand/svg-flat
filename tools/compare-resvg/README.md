# compare-resvg

Differential testing of svg-flat against [resvg](https://github.com/linebender/resvg):
renders every SVG with both, compares the pixels and writes a report sorted
worst first, with a side-by-side image of every file that differs.

This is a standalone development crate (its own `[workspace]` and lock
file, never published). Its dependencies (resvg 0.50.0, usvg 0.50.0,
tiny-skia 0.12.0, png 0.18.1, pinned exactly) never reach the library, which
stays dependency-free.

## Usage

```sh
cd tools/compare-resvg
cargo run --release -- [--width W --height H | --scale S] [--threshold N] [--limit N]
                       [--out DIR] [--timeout SECS] [--max-rss-mb MB] <svg file or dir>...
```

| Option | Default | Meaning |
|---|---|---|
| `--scale S` | 1 | Render at S times the intrinsic size |
| `--width W`, `--height H` | — | Render at a fixed size; one alone keeps the aspect ratio |
| `--threshold N` | 3 | A pixel *differs* when a channel differs by more than N (0-255) |
| `--limit N` | all | Compare only the first N files (sorted by path) |
| `--out DIR` | `compare-resvg-out` | Where `comparison-report.md` and `images/` go |
| `--timeout SECS` | 10 | Time limit per renderer and file |
| `--max-rss-mb MB` | 2048 | Memory limit per renderer and file (Linux and macOS) |

Directories are searched recursively for `.svg` and `.svgz` files. Files
named directly are used whatever their extension.

The exit status is 0 when svg-flat neither panicked, crashed, hung nor ran
out of memory on any file, 1 when it did (a library bug), and 2 on usage
or I/O errors. Differences and resvg failures never fail the run.

To compare against the resvg test suite (the commit the weekly reference
workflow uses):

```sh
git init -q resvg && cd resvg
git remote add origin https://github.com/linebender/resvg.git
git sparse-checkout set crates/resvg/tests/tests
git fetch -q --depth 1 --filter=blob:none origin 433d0213a98d611793d105e08e141325e13720e3
git checkout -q FETCH_HEAD && cd ..
cargo run --release -- --out suite resvg/crates/resvg/tests/tests
```

The whole suite (1801 files) takes about 10 s on a laptop. The
`compare-resvg` workflow runs the same thing on demand and uploads the
report and images.

## How the comparison works

- **Same canvas.** resvg renders first and picks the size (intrinsic size
  times `--scale`, or `--width`/`--height`); svg-flat then renders at
  exactly that size. If resvg fails, svg-flat sizes the canvas itself.
  Both start from a transparent background and `currentColor` black.
  With both `--width` and `--height`, resvg stretches the document to the
  canvas while svg-flat applies the root `preserveAspectRatio`, so pick
  sizes with the document's aspect ratio.
- **Like-for-like features.** resvg is built without text and system
  fonts (svg-flat draws text only through a host glyph outliner, and the
  tool provides none), and `href`s to files are never loaded, as in
  svg-flat. resvg keeps its raster image decoders, so JPEG, GIF and WebP
  images show up as real differences (svg-flat decodes PNG and SVG only).
- **Isolation.** Each renderer runs on each file in its own child process
  (this binary with `--worker`), with `catch_unwind` inside. A panic, an
  abort, a stack overflow, a hang past `--timeout` or memory growth past
  `--max-rss-mb` is recorded for that file and the run continues.
- **Bounded memory.** Canvases are capped at 4096 px per side and 4 MP in
  total (larger documents are scaled down, keeping the aspect ratio, and
  counted in the report); inputs over 32 MiB are skipped. Files are
  processed one at a time and their pixels dropped once compared, so the
  parent holds at most two canvases and one side-by-side image.

## Reading the report

`comparison-report.md` starts with a summary table, then timing, then the
files only one renderer could render, then every file, worst first: files
only one renderer could render, then by the share of differing pixels and
the mean error, then files neither could render.

Metrics are computed on premultiplied RGBA, so differences in fully
transparent areas never count and colour differences are weighted by
coverage:

| Metric | Meaning |
|---|---|
| max | Largest difference of any channel of any pixel (0-255). Anti-aliasing alone usually gives 30-80 on some edge pixel, so a high `max` with a tiny `% > N` is an edge, not a bug. |
| MAE | Mean absolute difference over all channels of all pixels (0-255). Below about 0.5 is usually edge noise. |
| % > N | Share of pixels with any channel differing by more than `--threshold`. The main sort key. |
| parse / render ms | Time inside each worker: parsing, then everything from scene building to the finished pixmap. Process start-up and file reading are excluded. |

The timing table sums only files both renderers rendered, so the ratio
(`svg-flat / resvg`, below 1 means svg-flat is faster) compares the same
work. Treat it as a rough indication: most test files render in well
under a millisecond.

Side-by-side images (`images/*.png`, written only for files that differ)
show `[svg-flat | resvg | heatmap]`. Transparent areas are drawn over a
checkerboard. In the heatmap, pixels within the threshold show resvg's
image dimmed; differing pixels run from dark red (just over the threshold)
through yellow to white (the largest difference in that file).

A difference is not automatically an svg-flat bug: resvg has its own
deviations from browsers. Cross-check suspicious files against the
reference images with `examples/reference_suite.rs`.

## How this differs from `examples/reference_suite.rs`

| | `examples/reference_suite.rs` | `tools/compare-resvg` |
|---|---|---|
| Compares against | the suite's reference PNGs (expected output) | resvg 0.50.0 itself, rendered live |
| Inputs | a directory of `*.svg` + `*.png` pairs | any SVG files or directories |
| Metric | share of pixels off by more than 40/255; match at ≤ 1% | max diff, mean error, share of pixels off by more than `--threshold` (3) |
| Output | TSV and a text summary | Markdown report, side-by-side and heatmap images |
| Sizes | the reference image's size | any `--scale` / `--width` / `--height` |
| Timing | svg-flat only | both renderers, with the ratio |
| Isolation | `catch_unwind`, in process | one process per renderer and file, with time and memory limits |
| Dependencies | none (library example) | resvg and friends (standalone crate) |

Use the reference suite to measure correctness against expected images,
and compare-resvg to find where svg-flat and a mature renderer disagree on
arbitrary input (including real-world files with no reference image), and
how their speed compares.
