# Verification

svg-flat parses hostile input, so beyond unit, pixel, adversarial and
golden tests it is checked with several independent tools. This page says
what each one covers, how to run it locally, where it runs in CI and what
it has found. Library code stays zero-dependency: every tool below is
either installed by CI or lives in a standalone, unpublished crate with its
own `Cargo.toml` and lock file, so none of them appear in the library's
dependency graph (and none are counted by the unsafe-code check).

| Tool | Scope | Pull requests (`ci.yml`) | Push to `main` (`ci.yml`) | Weekly (`verification.yml`) | Manual only |
|---|---|---|---|---|---|
| Tests, debug + release | whole suite | Linux | macOS, Windows | latest stable (Linux) | — |
| Grammar fuzzer (`fuzz/`) | whole pipeline, generated SVG | 20k cases | — | 1.2M cases nightly (`fuzz.yml`) | — |
| cargo-fuzz / libFuzzer (`fuzz-libfuzzer/`) | 7 targets, coverage-guided, ASan | — | 30 s per target | — | 20 min per target (`scope: fuzz`) |
| Miri | undefined behaviour, leaks, data races in the interpreter | — | — | unit + `tests/api.rs` | — |
| AddressSanitizer (+ LeakSanitizer) | whole test suite, std rebuilt | — | yes | — | — |
| ThreadSanitizer, MemorySanitizer | whole test suite, std rebuilt | — | — | yes | — |
| cargo-geiger 0.14.0 | no `unsafe` anywhere in the library, `forbid(unsafe_code)` declared | — | — | yes | — |
| Kani 0.68.0 | 9 bounded proofs of small critical functions | — | — | yes (~30 s of proving) | — |
| cargo-mutants 27.1.0 | mutation testing of the parsers and decoders (CI only, never locally) | — | — | — | 8 shards (`scope: mutants`) |
| [compare-resvg](../tools/compare-resvg/README.md) | differential rendering against resvg 0.50.0 | only PRs that change the tool: builds, lints, smoke run on `tests/data`, resvg suite | — | — | resvg suite (`compare-resvg.yml`) |
| Amplification (`examples/amplification.rs`) | peak memory and time per input byte of the security proofs of concept (`tests/data/amplification`), regressions and image bombs, under a 4 GiB `prlimit` (CI only, never locally) | only PRs that change `src/` or its inputs: every file, clean exit, ≤ 2 GiB, ≤ 120 s | — | — | — |

Pinned versions: nightly `nightly-2026-11-22` (in
`fuzz-libfuzzer/rust-toolchain.toml`), cargo-fuzz 0.13.2, libfuzzer-sys
0.4.10. GitHub Actions in the verification jobs are pinned by commit SHA.

GitHub Actions minutes are the budget, so each job runs as rarely as its
risk allows. Pull requests run the fast Linux gates (about 10 billed
minutes) and skip changes to Markdown files (except `README.md`, the crate
docs) and `docs/`. A push to `main`, once per merge, runs the jobs billed
at a premium (macOS ×10, Windows ×2) or that take minutes. A new push
cancels the run it supersedes. `verification.yml` runs weekly, or on
demand with `scope` set to `weekly`, `mutants`, `fuzz` or `all`; a pull
request that changes it runs short versions of its quick jobs, 60 s of
cargo-fuzz per target and one mutants shard, so they are known to work
before they are merged. Before a release, the manual **release gate**
(`release-gate.yml`) runs everything above in one run: every `ci.yml` job
on all three systems, every `verification.yml` job and the grammar fuzz.

## cargo-fuzz (libFuzzer)

`fuzz-libfuzzer/` is a standalone nightly-only crate (its own
`[workspace]`, never published). Each target uses deliberately small
limits (`fuzz_targets/common.rs`) so executions stay fast and limit
boundaries are reachable with short inputs. cargo-fuzz builds with
AddressSanitizer by default, and the release profile keeps overflow checks
and debug assertions on, so silent wrap-arounds become findings.

| Target | Input | Exercises |
|---|---|---|
| `parse` | raw bytes | encodings, `.svgz`/inflate, XML, CSS cascade, reference graph, scene building (cyclic references both rejected and rendered) |
| `render` | size byte + SVG | the above plus rasterization at 1–64 px with 1–3 threads |
| `css` | a style sheet | selector parsing and matching against a fixed document; `Color::parse` |
| `path_data` | mode byte + path data | path parser, transforms, bounds, culled flattening, dashed stroking under an edge budget |
| `png` | raw bytes | the PNG decoder (chunks, CRC, zlib, filters, palettes, `tRNS`, 1–16-bit depths) |
| `image_href` | mode byte + payload | `data:` URIs (base64, percent-encoding), PNG and nested-SVG images, the host `ImageDecoder` hook with fuzzer-chosen sizes (svg-flat has no JPEG decoder of its own; JPEG goes through this hook) |
| `scene` | byte-coded program | the programmatic API: `push_fill` / `push_stroke` / `push_image` / `push_layer` / `pop_layer` with hostile floats, gradients, patterns, clips, masks, blend modes, tight scene / layer limits, two frames through one reused `Rasterizer` |

Run locally (from the repository root):

```sh
rustup toolchain install nightly-2026-11-22 --component rust-src,llvm-tools-preview
cargo install cargo-fuzz --version 0.13.2 --locked
cd fuzz-libfuzzer
./seed-corpora.sh                       # SKIP_RESVG=1 for repository inputs only
cargo fuzz run --fuzz-dir . -O parse corpus/parse -- -max_total_time=300 -timeout=5 -rss_limit_mb=2048
```

Seed corpora are built, not committed: `seed-corpora.sh` collects
`tests/data` (regression inputs, `.svgz`, PNG fixtures) and the logo
assets, and fetches the resvg test suite (Apache-2.0 OR MIT) at the same
pinned commit as the reference-suite workflow, deriving per-target seeds
(whole files, `<style>` contents, `d` attributes, PNGs). The `scene`
target starts from a minimal program.

A crash is written to `artifacts/<target>/`. Minimize it
(`cargo fuzz tmin --fuzz-dir . -O <target> <file>`), reproduce it as a
test in `tests/adversarial.rs` (or, for SVG input, a file in
`tests/data/regressions/`), then fix it.

### Findings

Local runs of about 10 minutes per target (2026-11-22; roughly 7M `png`,
1.3M `css`, 450k `path_data`, 275k `parse`, 220k `render`, 140k
`image_href` executions):

- `scene`: an `ImageCommand` whose transform is nearly singular maps
  device pixels to texel coordinates beyond `i64`; the saturating
  float-to-int cast was followed by `x0 + 1` for the bilinear neighbour,
  an overflow panic in debug builds (and a wrap to `i64::MIN` in release).
  Fixed with saturating neighbour indices; regression test
  `smooth_image_sampling_at_huge_coordinates`.
- All other targets: no crashes, timeouts or out-of-memory reports.

## Amplification

The `amplification` job (`ci.yml`, on pull requests that change `src/`,
`examples/amplification.rs`, its corpora or `ci.yml`) runs
`examples/amplification.rs` once per document in `tests/data/amplification`
(proofs of concept from security reviews: PNG bombs, a 1.2M-cubic path, `<use>` overdraw and
filtered-layer fan-out, convolution, turbulence and transfer chains,
nested and skewed filters, CSS and namespace floods), `tests/data/regressions` and `tests/data/images`, at 1024² with the
default limits, under a 4 GiB address-space cap that Linux enforces. The
step summary and the `amplification` artifact list each file's input size,
peak RSS, RSS per input byte and wall time; a file that exits abnormally,
peaks above 2 GiB or runs longer than 120 s fails the job. On a laptop the worst file peaks at 1.1 GB (100 nested rotated filters) and
the slowest takes 15 s (one million full-canvas draws, bounded by
`max_pixel_work`). Like cargo-mutants, it runs only in CI: macOS does not
enforce memory limits.

The grammar fuzzer (`fuzz/`) and the libFuzzer dictionary
(`fuzz-libfuzzer/svg.dict`) generate number lists whose every entry is
extreme, which single extreme values cannot replace: sums, products and
divisors over such lists overflow (the one `feConvolveMatrix` panic found before release survived 1.2M nightly cases for this reason).

## Miri

Miri interprets the test suite and reports undefined behaviour, memory
leaks and data races. The crate has no `unsafe`, so this mainly guards the
standard library paths it relies on (scoped threads, `Arc`, slices) and
would catch UB if `unsafe` ever crept in through a toolchain or `std`
change.

```sh
rustup toolchain install nightly-2026-11-22 --component miri,rust-src
cargo +nightly-2026-11-22 miri test --lib                       # ~30 s
MIRIFLAGS=-Zmiri-disable-isolation cargo +nightly-2026-11-22 miri test --test api
```

Miri is roughly a thousand times slower than native code, so three unit
tests sample their inputs under `cfg(miri)`: the exhaustive single-byte
corruption loops of the inflate and PNG tests take every 13th / 5th
offset, and the flattening-tolerance test checks only the coarsest
tolerance. The other integration suites (`security`, `adversarial`,
`regressions`, …) render large hostile documents and would take hours;
the sanitizers below run them instead.

**Findings:** none. All 74 unit tests and the 13 API tests pass with no
UB, leak or race report.

## Sanitizers

The whole test suite (unit and integration tests, including the threaded
rasterizer tests in `security`, `golden` and `regressions`) runs under the
nightly sanitizers on Linux, with the standard library rebuilt
instrumented (`-Zbuild-std`) and `SVG_FLAT_TEST_TIME_SCALE=8` for the
timing bounds:

- **AddressSanitizer** (push to `main`): out-of-bounds and use-after-free;
  on Linux it includes LeakSanitizer. libFuzzer runs also use ASan.
- **ThreadSanitizer** (weekly): data races, mainly in the opt-in
  rasterizer threads (`std::thread::scope` bands and the job queue).
  Rebuilding std is required, or TSan reports false races inside std's
  uninstrumented atomics.
- **MemorySanitizer** (weekly): reads of uninitialised memory. Practical
  here because the crate is pure Rust with no C dependencies: with std
  rebuilt, every instruction is instrumented, which MSan requires.

```sh
RUSTFLAGS=-Zsanitizer=thread SVG_FLAT_TEST_TIME_SCALE=8 \
  cargo +nightly-2026-11-22 test -Zbuild-std --target x86_64-unknown-linux-gnu --lib --tests
```

(ASan and TSan also work on `aarch64-apple-darwin`; MSan is Linux-only.)

**Findings:** no sanitizer report. TSan exposed one test bug:
`tests/security.rs` had four timing checks hard-coded to 30 s instead of
the scalable `common::time_bound()`, so `fe_image_fan_out_is_bounded`
failed under instrumentation. They now honour `SVG_FLAT_TEST_TIME_SCALE`.

## Unsafe audit (cargo-geiger)

`#![forbid(unsafe_code)]` and `unsafe_code = "forbid"` already make
`unsafe` a compile error, and the `lint` job checks both are present.
cargo-geiger checks the result independently: it scans every source file
of the build and the CI job (`unsafe-audit`) fails unless svg-flat reports
zero unsafe functions, expressions, impls, traits and methods (used or
not) and declares `forbid(unsafe_code)`.

```sh
cargo install cargo-geiger --version 0.14.0 --locked
cargo geiger --output-format Ascii
```

The scan covers svg-flat and its dependency graph, which is empty. The
fuzz crates (`fuzz/`, `fuzz-libfuzzer/`) and `tools/` are separate
packages outside that graph, so their dependencies (libfuzzer-sys,
criterion, …) are deliberately not counted.

**Findings:** 0/0 unsafe in every category; `forbid(unsafe_code)` found.

## Kani proofs

Kani model-checks a function for *every* input within stated bounds, so
these are proofs rather than samples. The harnesses live in
`#[cfg(kani)] mod kani_proofs` at the end of `src/raster.rs` and
`src/image.rs` (`cfg(kani)` is declared in `[lints.rust]`
`unexpected_cfgs`, so normal builds never see them).

| Harness | Property |
|---|---|
| `crossing_key_round_trips` | the scanline crossing key (an `f32` packed into a sortable `u64`) round-trips every bit pattern, NaN included, and keeps the rank |
| `crossing_key_orders_like_total_cmp` | integer order of keys equals `f32::total_cmp` order, then rank |
| `sort_crossings_sorts` | the bounded insertion sort sorts every input of length ≤ 4 without reaching its fallback (stubbed to panic) |
| `to_u16_saturates` | channel conversion maps NaN and ≤ 0 to 0 and ≥ 1 to 65535, for every `f32` |
| `sanitize_opacity_is_unit` | opacity is in `[0, 1]` for every `f32` |
| `lut_lookup_in_bounds` | gradient lookup-table indexing is in bounds for every `f32` |
| `add_span_in_bounds` | coverage accumulation stays in bounds for every `0 ≤ a < b ≤ width` (widths ≤ 4) and weight `|w| ≤ 1` |
| `sample_in_bounds` | PNG pixel sampling stays in bounds for every valid color type / bit depth, pixel, row sized as the decoder sizes it (widths ≤ 3) and palette / `tRNS` length ≤ 4 |
| `unfilter_in_bounds` | all five PNG row filters stay in bounds for rows ≤ 6 bytes and any bytes-per-pixel 1–8 |

```sh
cargo install --locked kani-verifier --version 0.68.0 && cargo kani setup
cargo kani --lib -Z stubbing
```

Kani 0.68.0 (the latest release) bundles `nightly-2026-08-21`, which
predates the stabilisation of `Vec::from_fn`; `src/lib.rs` enables that
feature under `cfg(kani)` only.

**Findings:** all nine harnesses verify. The first draft of
`add_span_in_bounds` failed with "NaN on subtraction" because it allowed
an infinite coverage weight; real weights are finite and at most 1 in
magnitude, so that is a precondition rather than a bug, and the harness
now states it.

## Mutation testing (cargo-mutants)

cargo-mutants changes one operator or function body at a time and checks
that some test fails. It runs on the modules that see untrusted bytes
first: `inflate.rs`, `xml.rs`, `image.rs`, `encoding.rs` and `lexer.rs`
(832 mutants). `.cargo/mutants.toml` skips the Kani harnesses and
git-ignored files.

**Run it only in CI, never on a developer machine.** A mutant that stops a
parser's cursor (for example `Lexer::bump` → `()`) turns a parse loop into
one that pushes into a `Vec` forever. Local runs on a 16 GB Mac drove two
mutated test processes to 40-80 GiB each and panicked the kernel three
times (watchdog timeouts), and macOS does not enforce `ulimit -v`, so
there is no safe local setting. The same rule applies to any other
open-ended local run; cargo-fuzz keeps its default `-rss_limit_mb`. The
manual `mutants` job (8 shards; `verification.yml` with `scope: mutants`
or the release gate) runs each test process under
`prlimit --as=4294967296` (4 GiB, enforced by Linux, applied through the
cargo runner so rustc is not limited), with `-j 1` and a test timeout of
twice the unmutated baseline (at least 60 s), so a runaway mutant dies
quickly; an allocation failure counts as caught. A fixed timeout is not
used because it also caps the baseline run, which fails the whole shard
once the suite outgrows it on the hosted runner.
The parse loops now also stop when their cursor stalls (see "Findings"),
so these mutants fail tests instead of running away.

### Score and findings

| Run | Caught | Missed | Timeouts | Unviable | Score (caught + timeouts) / viable |
|---|---|---|---|---|---|
| Before new tests (all 5 modules) | 699 | 95 | 28 | 10 | 88.4% |
| After new tests (`image`, `inflate`, `encoding`: 556 mutants; the `lexer` / `xml` shards were stopped, see above) | 526 | 22 | 0 | 8 | 96.0% |

The CI run (manual, and in the release gate) is the authoritative score
from now on (download the `mutants-shard-*` artifacts).

Surviving mutants that mattered became tests (security and limit logic
first): the exact `max_input_bytes`, `max_nodes` and `max_depth`
boundaries; `MAX_IMAGE_PIXELS` itself (`4096 * 4096` → `4096 + 4096`
survived); IHDR compression / filter / interlace fields, duplicate IHDR,
zero dimensions and PLTE length; 1-, 2-, 4- and 16-bit sample scaling;
the RGB `tRNS` color key; zlib CM / CINFO / check bits and gzip magic /
method; dynamic DEFLATE block counts (HLIT 30, HDIST 30); a match
reaching back to the first output byte (`>` → `>=` rejected valid
streams); the predefined XML entities `&gt;`, `&quot;`, `&apos;`; signed
exponents and numbers finite as `f64` but infinite as `f32`; CSS
identifiers.

The runaway lexer mutants also led to a library change: every loop whose
only exit is a cursor moving forward (number and length lists, color
components, transforms, path data, CSS selectors and media queries, the
XML tokenizer and start tags) checks that the cursor advanced
(`lexer::Progress`), and list loops cap their length by the input length.

Remaining survivors, and why they stay:

- Equivalent mutants: `|` → `^` when combining disjoint bit fields
  (base64, Adler-32); deleting the `0..=143` arm of the fixed Huffman
  table (the default arm gives the same length 8); `from > len` → `>=` in
  the XML `find` helper (an empty tail finds nothing either way);
  `> data.len()` → `>=` / `==` on the accumulated IDAT size, which can
  never reach the input size; zero-size Adam7 passes, which contribute
  nothing whichever way the filter goes; the duplicate-attribute scan
  threshold, which only switches between two equivalent algorithms.
- Checks backed by a later one: with `w == 0 || h == 0` weakened, a
  zero-size image is still rejected when its `Pixmap` is built.
- Not yet covered: the dynamic-Huffman code-length checks (repeat counts,
  incomplete-code detection), which need hand-built dynamic DEFLATE
  streams; they are exercised by the `.svgz` fixtures and the `parse` /
  `png` fuzz targets, and remain candidates for future tests. Several
  XML tokenizer survivors change only which error a malformed document
  reports.

## Differential testing against resvg (compare-resvg)

[`tools/compare-resvg`](../tools/compare-resvg/README.md) renders any set
of SVG files with svg-flat and with resvg 0.50.0 at the same size, and
writes `comparison-report.md` (sorted worst first, with timings for both)
plus a `[svg-flat | resvg | heatmap]` image for every file that differs.
Each renderer runs on each file in its own child process with a time and
memory limit, so it doubles as a crash and hang detector for both
libraries. It complements `examples/reference_suite.rs`, which compares
against the suite's expected images rather than another renderer.

```sh
cd tools/compare-resvg
cargo run --release -- --out report path/to/svgs
```

The `compare-resvg` workflow builds and lints it, runs its unit tests and
runs it on the `tests/data` inputs, then on the pinned resvg test suite,
and uploads the report. It runs on demand and on pull requests that change
the tool.

**Findings** (resvg suite at commit 433d021, 1801 files, intrinsic size,
threshold 3): svg-flat never panicked, crashed or hung; both rendered 1751
files. 27 are pixel-identical, 1326 differ in at most 1% of pixels
(anti-aliasing at edges) and 397 in more than 1% (71 with the threshold
at 40). svg-flat rejects 47 documents resvg renders (reference cycles and
external references, rejected by design); resvg rejects 3 that svg-flat
renders (zero and negative size, a non-UTF-8 encoding). Of the non-text
files differing in more than 1% of pixels, 328 match the suite's
reference image in svg-flat (resvg 0.50 deviates, or the difference is
within the reference tolerance) and 53 miss it in both comparisons
(the known filter-space, JPEG/GIF/WebP and resvg-specific clusters listed
in `docs/ARCHITECTURE.md`). On the files both rendered, svg-flat took
0.66× resvg's time (737 ms vs 1110 ms in total). Running the tool on the
`tests/data` regression inputs found that resvg 0.50 panics
(`Option::unwrap()` on `None`) on `filter-offset-overflow.svg`.
