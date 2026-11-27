# gpu-scene-bench baseline

Per-frame cost of re-flattening and re-rendering one parsed document, the
workload of an animation or GPU host that redraws every frame. Workloads
are defined in `src/lib.rs`: `icon` (stroked 24×24 icon at 256 px),
`logo` (`assets/svg-flat-logo.svg` at 512 px) and `chart` (600 gradient
bars, 200 translucent single-child groups, 40 polylines at 512 px).

```sh
cargo bench --bench frames      # criterion timings
cargo run --release             # heap allocations per steady-state frame
```

Machine: Apple Silicon laptop, single thread, release build. Timings are
criterion medians; expect a few percent of run-to-run noise.

## Before (main at 261d0f4)

| frame | time | allocations | bytes allocated |
|---|---:|---:|---:|
| flatten/icon | 7.50 µs | 72 | 4 556 |
| render/icon | 757 µs | 784 | 902 568 |
| flatten/logo | 18.0 µs | 219 | 16 588 |
| render/logo | 522 µs | 617 | 3 211 256 |
| flatten/chart | 398 µs | 5 587 | 753 736 |
| render/chart | 9.71 ms | 7 301 | 3 914 064 |

## After (per-document caches and frame reuse)

`*_into` rows reuse one `VectorScene`, `Rasterizer` and `Pixmap` across
frames.

| frame | time | allocations | bytes allocated |
|---|---:|---:|---:|
| flatten/icon | 2.35 µs | 65 | 2 312 |
| flatten_into/icon | 2.13 µs | 64 | 1 864 |
| render/icon | 791 µs | 781 | 901 576 |
| render_into/icon | 785 µs | 758 | 69 448 |
| flatten/logo | 7.45 µs | 173 | 6 968 |
| flatten_into/logo | 7.12 µs | 170 | 5 176 |
| render/logo | 517 µs | 497 | 3 192 360 |
| render_into/logo | 508 µs | 469 | 28 992 |
| flatten/chart | 288 µs | 4 214 | 316 976 |
| flatten_into/chart | 285 µs | 4 205 | 202 288 |
| render/chart | 9.61 ms | 1 382 | 3 206 944 |
| render_into/chart | 9.67 ms | 1 361 | 45 496 |

## Deltas and findings

* **Flatten** is 2.4–2.7× faster for the icon and logo (−62 % to −69 %)
  and 26 % faster for the chart: geometry and gradient stops come from the
  document cache instead of being reparsed every frame. `flatten_into`
  saves a further 1–10 % and a third of the chart's flatten bytes.
* **Render bytes per frame** drop from 0.9–3.2 MB to 29–69 KB with
  `render_into` (the base layer, pixmap, scan rows and fill points are
  reused). The chart's render allocations fall from 7 301 to 1 382: its
  200 single-child opacity groups no longer allocate a layer each.
* **Render time** is within noise of the baseline (this machine shows
  ±5 % run to run; interleaved runs of `render/icon` gave 755–805 µs
  for the baseline and 785–843 µs after). Rasterization is dominated by
  coverage and blending, which these changes do not touch.
* Remaining per-frame allocations are stroke expansion (one outline
  vector per polygon) and the scene builder's per-element style state.

Pruned after measuring: boxing `StrokeCommand` (it would add an
allocation per stroke for 112 → 88 bytes), and mapping stroke outlines
to device space in place (the standard library already reuses the
allocation, so it changed nothing).
