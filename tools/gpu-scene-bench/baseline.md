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
