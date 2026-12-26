# Benchmark methodology

## November 2026 maintenance comparison

Measurements used release builds on one Linux x86-64 Xeon E-2244G host with
ext4. The Rust comparison pinned both frontends to rustc 1.95.0. Times below
are wall-clock medians in milliseconds. The report includes the raw samples,
output hashes, host configuration and cache-upgrade checks.
[Measurement data](../bench/baselines/2026-11-28-incremental-and-init.json)

| Workload | Frost | Cargo | Ninja 1.13.2 | GNU Make 4.4.1 |
|---|---:|---:|---:|---:|
| This repository, unchanged formatting check | 4.63 | 573.61 | — | — |
| 100 Rust modules, clean | 177.75 | 207.89 | — | — |
| Same crate, no change | 3.19 | 20.24 | — | — |
| Same crate, one module edited | 193.36 | 129.85 | — | — |
| 34 checksum actions, clean | 54.43 | — | 63.79 | 64.30 |
| Same graph, no change | 3.09 | — | 1.60 | 4.34 |
| Same graph, one leaf edited | 15.35 | — | 16.00 | 19.09 |
| Same graph, shared header edited | 51.51 | — | 62.83 | 65.75 |
| Same graph, restore all 34 removed outputs | 5.91 | — | — | — |

For the real repository, `frost test fmt` caches a passing
`cargo fmt --all -- --check` verdict. Seven paired runs alternated invocation
order. After the measurements both commands rejected a deliberately unformatted
source file and passed again after its original bytes were restored. This
measures the time a developer saves on a repeated check. Cargo ran rustfmt each
time. The separate build comparison used nine interleaved iterations, one
dependency-free crate, the same compilation flags and exact executable stdout.

The wide graph used four jobs, seven samples in each tool order and the median
of all 14 samples per tool. Every action concatenated its prerequisites in the
same order and computed a POSIX checksum. All three final output digests
matched. The restoration timing includes rebuilding the output tree from an
existing Frost cache. The harness checked all 34 files against the warm build.
A separate three-leaf smoke run produced equal root artifacts with Bazel 7.6.0.

These results support using Frost to reuse expensive check verdicts and restore
known artifacts. A developer who recompiles this Rust crate on each edit gets a
shorter wait with Cargo. Ninja had the lowest no-op latency on the checksum graph.

### Initialization and old-cache verification

For `frost init --dry-run`, v0.17.3 and the fixed CLI used the same release
profile and lockfile. The source trees were warm and binary order alternated
over 16 pairs. Output was byte-identical in every pair.

| Sources | Mode | v0.17.3 | Fixed |
|---|---|---:|---:|
| 1 | automatic | 2.15 | 1.80 |
| 1 | explicit native | 1.91 | 1.79 |
| 10,000 | automatic | 46.10 | 11.58 |
| 10,000 | explicit native | 11.76 | 11.40 |

Linux inotify recorded 909 directory opens before and 101 after on the large
fixture. Across 22 other auto and explicit invocations, stdout, stderr and exit
status matched for the six source families, mixed languages, generated trees
and build-tool markers. For the Cargo onboarding change, both init modes now
build the Rust 2024 example from issue #308. In all three issue #307 upgrade
cases the first fixed build read edited bytes with the old cache in place.

### Python cache-restore budget

Performance CI uses Linux tmpfs at `/dev/shm`, a warmed local CAS and two linked
actions from the sample project. Each of 21 repetitions removes the output
directory. The per-action timer begins before key calculation and stops after
materialization. The gate requires the median of the 21 larger per-pair
times to stay below 1 ms. CI uploads both action times for every repetition,
including failed budget runs. The functional test checks the number of hits,
the number of executions and the restored bytes.

Three standalone batches measured 0.625, 0.570 and 0.565 ms. A batch run while
compiling the Rust CLI reached 1.242 ms on the same tmpfs. Adding a 5 ms sleep
to each `restore_from_cache` call raised the median to 6.015 ms and failed
the gate. Run the performance job separately from CPU-intensive builds.

```bash
python3 scripts/bench_init.py --before /path/to/v0.17.3/frost --after target/release/frost --out init.json
FROST_BIN=target/release/frost ./frost-bench rust --tools frost,cargo --size 100 --iterations 9 --jobs 4 --out rust.json
FROST_BIN=target/release/frost ./frost-bench run --shape wide --tools frost,ninja,make --sizes 32 --iterations 7 --jobs 4 --out wide.json
python3 scripts/bench_cache_restore.py --workdir /dev/shm --budget-ms 1 --out cache-restore.json
```

## What to benchmark

Do not only benchmark clean builds.

Real developer productivity depends on:

```text
1. no-op build
2. small incremental change
3. medium package-level change
4. cross-cutting config change
5. clean build
6. test-only change
7. CI cold cache
8. CI warm cache
9. remote cache hit
10. remote execution with artifact download
```

## Metrics

Collect:

```text
wall_time_ms
cpu_time_ms
planner_time_ms
graph_load_time_ms
action_count_total
action_count_executed
action_count_cached
action_count_pruned
cache_hit_rate
cas_upload_bytes
cas_download_bytes
materialized_output_bytes
critical_path_ms
worker_queue_ms
selected_test_count
skipped_test_count
missed_test_failures
```

## Baselines

Compare against:

```text
naive full rebuild
Bazel local
Bazel remote cache
Bazel remote execution
Buck2 if available
Nx/Turborepo for JS workspace
Ninja for C/C++ workspace
```

## Required fairness

Use the same:

```text
source graph
compiler command
machine
parallelism
cache state
output requirements
```

Do not compare:

```text
FrostBuild with warm cache
vs
Bazel with cold cache
```

## How this POC benchmarks

The POC uses a synthetic graph:

```text
20 independent packages
8 modules per package
1 app target depending on package heads
161 build targets total
```

A change in one leaf module affects:

```text
8 modules in one package
+ app
= 9 build targets
```

So the planner prunes:

```text
161 - 9 = 152 targets
```

Run:

```bash
python3 frost.py bench --workspace sample --jobs 8
```

This compares:

```text
micro-partition incremental build
vs
naive full rebuild of all build targets
```

It is a simulation benchmark. It proves the pruning strategy, not compiler speed.

## Real Frost / Bazel comparison

Install Bazel or Bazelisk, then run:

```bash
BAZEL_BIN=/path/to/bazel scripts/compare_bazel.sh
```

The comparison is not a simulation and does not silently skip when Bazel is
missing. It runs the standard harness against the Frost and Bazel binaries and
fails unless both results have status `ok`. The generator writes a Frost
manifest and a `BUILD.bazel` file for the same linear action graph:

```text
1,000 actions
999 dependency edges
one source input and one shared header per action
the same output-writing shell operation
```

Before timing, the harness parses both generated manifests and rejects any
target-set or dependency-edge mismatch. The report stores the verified graph
contract, its edge digest, both tool versions, all samples, and host/load
metadata. Bazel's cache-restore scenario is explicitly not applicable because
this local harness does not configure an external CAS.

## Standard Ninja / Make / Frost / Bazel baseline harness

Use `frost-bench` when the comparison target is a conventional timestamp based
builder rather than the FrostBuild simulation:

```bash
./frost-bench run --suite standard --tools ninja,make --sizes 1000,10000 --iterations 5 --jobs 8
```

The standard suite generates equivalent chain-shaped workspaces for each tool
and size. It records median-of-5 timings for:

```text
clean
noop
incremental_leaf
hot_header
cache_hit_rebuild
```

During focused iteration, pass a comma-separated subset such as
`--scenarios noop` or `--scenarios noop,incremental_leaf`. The selected
scenario list is recorded in the JSON; omitting the option still runs the
complete standard suite above.

`cache_hit_rebuild` is marked not applicable for Ninja and Make because this
harness does not add an external content-addressed action cache to those tools.
Bazel is measured with `--disk_cache` and `bazel clean --expunge` between
samples, so its action cache is compared on equal terms with Frost's. That keeps
the report honest while preserving the scenario slot for future remote-cache
runners.

Reports include host, platform, Python version, CPU count, load average, CPU
governor, and turbo state. Environment metadata is captured before measured
work begins, so the recorded load average is not the load created by the
benchmark itself. Use `--out bench/baselines/<date>-<host>.json` to commit a
reproducible baseline artifact.

From a clean clone, run every current benchmark report with:

```bash
scripts/reproduce.sh
```

The script writes timestamped reports under `bench/results/` and regenerates the
sample Frost POC workspace before running `frost.py bench`, so it does not depend
on stale local output.

## Current baseline

The committed `bench/baselines/2026-07-20-E14-frost-bazel.json` is a real
Frost 0.2.0 / Bazel 9.1.0 run captured on 2026-07-20 with 8 jobs, performance
governor, turbo enabled, and the verified 1,000-action/999-edge graph. The
starting one-minute load average was 10.96, so these numbers must not be
generalized to an idle host.

Median timings in milliseconds:

```text
tool    clean      noop     incremental_leaf   hot_header
frost   5212.958   55.335   61.136             3036.959
bazel   17349.777  175.482  176.730            8639.148
```

For this generated local workload, the measured Bazel/Frost ratios were 3.33x
clean, 3.17x no-op, 2.89x leaf-only incremental, and 2.84x shared-header
rebuild. Bazel ran without an external CAS, so no remote-cache comparison is
claimed.

### Frost / Bazel across graph shapes (#159)

The comparison above measured one linear chain on a loaded host; #159 re-ran
current Frost against current Bazel across shapes, with Bazel's disk cache and
Frost's daemon on and off. `--shape linear|wide|packages` selects the graph. The
three new shapes come from one node model, so every tool emits the same node set
and edges, and the generator rejects a manifest whose edges drift from it.
`wide` is a broad fan-out joined by a bounded-fanout tree; `packages` is eight
nested packages chained within and across package boundaries. `frost-daemon`
measures the `build --daemon` path beside plain `frost`, and Bazel runs with
`--disk_cache` so `cache_hit_rebuild` is measured rather than marked
unavailable.

```bash
BAZEL_BIN=/path/to/bazel scripts/compare_bazel.sh
# or one shape directly:
./frost-bench run --suite standard --shape wide \
  --tools frost,frost-daemon,ninja,make,bazel \
  --sizes 1000,2000 --iterations 3 --jobs 4 \
  --out bench/baselines/<date>-issue-159-frost-bazel-wide.json
```

The September wide and packages fixtures used different action bodies across
tools. Their Frost cache-restore samples left generated files in `out/` and
timed an already-built tree. Use the [November measurements](#november-2026-maintenance-comparison)
for comparisons of those operations.

The reports are checked in as
[`2026-09-27-issue-159-frost-bazel-{linear,wide,packages}.json`](../bench/baselines/)
and are produced by the nightly `graph-shapes` Performance job. They were
captured on a clean 4-CPU GitHub runner whose starting load average is recorded
in each report (2.47 linear, 4.20 linear/2000, 6.89 packages). Median
milliseconds at 1,000 targets:

```text
linear     tool          clean   noop   leaf   header   cache hit
           frost           800      5     15      692         144
           frost-daemon    911     24     16      759         191
           ninja           684      7      8      806         n/a
           make            902    196    193     1028         n/a
           bazel (disk)   9802    447    410     4804        6629

wide
           frost           922      6     29      911           6
           frost-daemon   1008     24     35      991          24
           ninja           288      8     10      327         n/a
           make            530    196    201      553         n/a
           bazel (disk)   7619    394    443     2768        5636

packages
           frost          1952      6     26     1926           6
           frost-daemon   2089     28     31     2049          28
           ninja           676      8     10      794         n/a
           make            910    232    239     1038         n/a
           bazel (disk)  10548    412    429     5581        6409
```

Recorded, not spun: Bazel's absolute numbers include Bazelisk and server startup
per invocation and a cold analysis, and its disk cache is a local one, so its
clean and header rows are dominated by startup rather than compilation. Frost's
no-op and one-leaf rebuilds are the rows it is designed for; the daemon path is
slightly slower than the in-process path here at these sizes. Nothing here is a
new performance claim, and the linear shape at 2,000 targets is in the reports
beside the 1,000-target numbers.

The committed `bench/baselines/2026-07-05-E14.json` was captured on
2026-07-05 with 8 jobs, CPU governor `performance`, and turbo enabled.

Median timings in milliseconds:

```text
tool   size   clean      noop      incremental_leaf   hot_header
ninja  1000   1065.252   5.867     7.519              1041.167
make   1000   1229.647   129.719   126.531            1266.797
ninja  10000  11655.407  49.755    57.099             11618.390
make   10000  30857.041  2104.566  2144.258           31991.726
```

On this synthetic chain, Ninja is much faster than Make for no-op and single
leaf incremental checks at 10k targets. Full-chain clean and hot-header rebuilds
remain dominated by action process fan-out; those are the scenarios FrostBuild
must avoid through pruning, caching, or coarser action batching before claiming
end-to-end wins.

Ninja no-op decomposition for the generated 10k workspace was captured with
`ninja -d stats` because `strace` was not available on this machine:

```text
.ninja parse      1       11.0 ms
.ninja_log load   1        5.0 ms
.ninja_deps load  1        0.0 ms
node stat         20003  176.8 ms
```

The high-level takeaway is that no-op cost is primarily dependency graph
loading plus filesystem metadata checks; FrostBuild's no-op path should
therefore track graph-load time and stat/cache lookup counts separately from
action execution time.

## Java / Gradle / Maven harness

The Java suite compares source-unit and batched Frost command adapters with
Gradle and Maven:

```bash
FROST_BIN=target/release/frost \
GRADLE_BIN=/path/to/gradle \
./frost-bench java \
  --tools frost-unit,frost-batch,gradle,maven \
  --size 100 --iterations 3 --jobs 8 \
  --out bench/baselines/<date>-<host>-java.json
```

It generates the same independent Java source set, compiles with JDK release
21, verifies every expected `.class`, and compares the aggregate class digest.
Scenarios are `clean`, `noop`, and `incremental_leaf`. The two Frost layouts
make the micro-partition trade-off measurable: one JVM per source exposes
maximum pruning but expensive clean process fan-out; one batch minimizes JVM
startup but recompiles the full source set after a change. Configuration bytes,
lines and declared partition count are recorded as basic usability evidence.
Measured tools run round-robin, and their order reverses on every iteration, to
avoid systematically giving one frontend the same thermal or filesystem-cache
position. The checked comparison includes a median-of-3 four-tool report and an
alternating-order median-of-15 focused Frost/Gradle report.

Packaging is measured separately with `frost-jar`, `gradle-jar` and
`maven-jar`. Each produces one JAR containing the same required class binary
names. Validation hashes the class entry names and bytes, excluding container
metadata and compression so semantically equivalent JARs can be compared. This
report also records manifest bytes/lines as adoption-cost evidence.
See [17_java_gradle_maven_comparison.md](17_java_gradle_maven_comparison.md).

## Rust / Cargo harness

The Rust suite compares one direct Frost `rustc` crate action with Cargo's
ordinary incremental dev build:

```bash
FROST_BIN=target/release/frost ./frost-bench rust \
  --tools frost,cargo --size 100 --iterations 7 --jobs 8 \
  --out bench/baselines/<date>-<host>-rust.json
```

It generates the same 100 modules plus entry point, pins both frontends to the
same rustc and equivalent dev codegen settings, and isolates Cargo from any
user-global `CARGO_TARGET_DIR`. Clean samples delete each frontend's output and
rustc incremental state; no-op and one-module-change samples retain their
normal compiler cache. After every timed build, the harness executes the binary
and checks exact stdout against an independently maintained expected sum.

Binary bytes may differ because Cargo adds crate metadata, so semantic execution
digests are the equality gate. Tool order reverses each iteration. The checked
median-of-7 report and median-of-15 close-result confirmation are analyzed in
[19_rust_cargo_comparison.md](19_rust_cargo_comparison.md).

## Go / `go build` harness

The Go suite distinguishes a wrapper from a native package boundary:

```bash
FROST_BIN=target/release/frost ./frost-bench go \
  --tools frost-native,frost-go,go \
  --size 100 --iterations 7 --jobs 8 \
  --out bench/baselines/<date>-<host>-go.json
```

All three frontends receive the same dependency-free main package. Isolated Go
caches are reset to a runtime-only seed before clean samples, preventing
cross-frontend package-cache reuse without rebuilding the standard runtime.
`frost-go` invokes the incumbent and measures wrapper overhead.
`frost-native` invokes the selected distribution's package compiler and linker
with a declared runtime export closure.

Every timed build is followed by executable validation and an exact normalized
`go version -m` metadata check. The close clean result is repeated for 15
alternating samples with only Frost native and `go build`. Method, both clean
results, current limits and usability cost are in
[20_go_build_comparison.md](20_go_build_comparison.md).

## TypeScript / native `tsc` harness

```bash
TSC_BIN=/path/to/typescript-7/native/tsc NODE_BIN=/path/to/node \
FROST_BIN=target/release/frost ./frost-bench typescript \
  --tools frost,tsc --size 100 --iterations 7 --jobs 8 \
  --checkers 1 --frost-checkers 4 --tsc-checkers 2 \
  --out bench/baselines/<date>-<host>-typescript.json
```

Both frontends use the same native compiler, strict incremental project and
source graph. The harness copies the compiler-side standard declarations into
each workspace, fingerprints the executable, declares the declarations as
Frost inputs, compares every emitted JavaScript name and byte, and executes the
entrypoint after every timed build. `--checkers` controls both frontends;
frontend-specific overrides are valid only after a recorded parallel sweep.
The checked sweep uses forward and reverse setting order so page-cache and
thermal position do not select the winner. Method, results and limits are in
[21_typescript_tsc_comparison.md](21_typescript_tsc_comparison.md).

The companion `typescript-projects` command generates independent composite
projects plus one root project-reference solution. Frost schedules one compiler
action per project; direct `tsc --build` owns the solution. It records both the
outer action limit and checker workers per process so `jobs × checkers`
oversubscription is visible, then validates all JavaScript/declaration bytes and
executes every project.

## Python wheel harness

```bash
FROST_BIN=target/release/frost ./frost-bench python \
  --tools frost,python-build,uv --size 100 --iterations 7 --jobs 4 \
  --out bench/baselines/<date>-<host>-python-wheel.json
```

The three frontends package the same pure-Python source tree. `python-build`
and `uv` both call `setuptools.build_meta` without build isolation; Frost uses
the deterministic built-in `pack-wheel`. Every timed wheel is checked for
exact source names/bytes, core identity metadata, pure-Python compatibility
tag, complete SHA-256/size `RECORD`, and exact execution after extraction.
Optional backend metadata and ZIP layout remain outside the equality contract
and complete-archive digests are reported separately. Clean samples remove
workspace output/backend state while retaining installed tools and uv's cache.
Results and current unsupported packaging semantics are analyzed in
[24_python_wheel_comparison.md](24_python_wheel_comparison.md).

## FastCDC / DeltaCDC CAS harness

The low-level Rust harness separates output hashing, immutable whole-blob
publication, exact restore, exact-chunk restore, one-byte delta publication and
delta restore:

```bash
cargo run --release --locked -p frostbuild-bench --bin frost-bench-rs -- \
  cas --size-mib 64 --iterations 7 \
  --out bench/baselines/<date>-<host>-cas.json
```

The fixture is deterministic pseudo-random data. Whole objects are deleted
before chunk measurements; the newly changed chunk is deleted before *each*
delta measurement. Serial and automatic-parallel modes run in alternating
order within every iteration, so neither mode always receives the warmer page
cache or cooler CPU. The report retains every sample plus OS/architecture,
logical CPU count, `RAYON_NUM_THREADS`, starting load average, CPU governor,
turbo state when discoverable, and temp root.

The checked
[`2026-07-21-E14-cas.json`](../bench/baselines/2026-07-21-E14-cas.json)
used a 64 MiB fixture and median-of-7 on 8 logical CPUs. It began at load
average 11.13 / 16.35 / 20.54, governor `powersave`, with the fixture under
`/tmp`:

| Verified CAS path | Serial median | Parallel median | Speedup |
|---|---:|---:|---:|
| Cold blob + FastCDC publish | 136.920 ms | 96.996 ms | 1.41x |
| Exact-chunk restore | 73.910 ms | 39.210 ms | 1.89x |
| Delta-backed chunk restore | 75.647 ms | 40.196 ms | 1.88x |

The exact whole-blob restore median was 39.537 ms; a one-byte update plus
parallel chunk/delta publication was 126.105 ms. Across the initial artifact
and seven one-byte versions, 86.75% of logical chunk bytes were reused and the
seven retained residual patches totaled 518 bytes. This is evidence that
bounded chunk parallelism helps on this machine. It is not an SSD durability
benchmark (`fsync` is outside the current local CAS contract), a remote-transfer
measurement, or evidence that DeltaCDC beats whole-blob compression on every
corpus.

The Python corpus harness emits `frost-deltacdc-v2` reports with exact byte
counts and per-plan CPU seconds split into chunking, base selection, encode and
decode/verification. For a full-transfer plan `f` and a delta plan `d`, the
reported network break-even value is:

```text
break_even_bytes_per_second =
    (f.bytes - d.bytes) / (d.cpu_seconds - f.cpu_seconds)
```

The value is absent when the delta saves no bytes or consumes no additional
CPU. Reports from the older aggregate-CPU schema cannot support this comparison
and must be rerun rather than retrofitted.

The representative rerun and remote calibration are now checked:

```bash
python build-cache-delta/pkg/harness/calibrate_remote.py \
  build-cache-delta/pkg/results/deltacdc/2026-07-28-lua-O2-v2.json \
  build-cache-delta/pkg/results/deltacdc/2026-07-28-rg-debug-v2.json \
  --reapi-proof bench/baselines/2026-07-28-buildgrid-reapi-poc.json \
  --out bench/baselines/2026-07-28-deltacdc-remote.json
```

The model evaluates 1/10/100/1000 Mbit/s with the observed 23.877 ms BuildGrid
Action Cache latency applied equally to both plans. Lua breaks even at
23.787799 Mbit/s and ripgrep at 4.668801 Mbit/s. This is enough to reject
default remote DeltaCDC on the tested CPU/protocol; it is not a WAN latency
measurement or a universal corpus result. See
[26_deltacdc_remote_calibration.md](26_deltacdc_remote_calibration.md).

## Warm daemon no-op harness

The Rust harness separates three latencies that must not be conflated:

```bash
cargo run --release --locked -p frostbuild-bench --bin frost-bench-rs -- \
  daemon-noop --frost /absolute/path/to/release/frost --iterations 31 \
  --out bench/baselines/<date>-<host>-daemon-noop.json
```

It generates and builds a one-target native workspace, starts an in-process
daemon, warms all paths, then rotates standalone CLI, `frost build --daemon`
CLI and direct framed-socket certificate requests. Every sample must report
`up to date`; the direct request names a nonexistent fallback program, proving
a hit did not spawn another process. The report keeps raw samples, before/after
load, governor and temp root, and evaluates server and end-to-end 5-ms gates
separately.

The checked local report is
[`2026-07-22-issue-25-daemon-noop.json`](../bench/baselines/2026-07-22-issue-25-daemon-noop.json).
At starting load average 5.49 / 20.14 / 27.78 on 8 logical CPUs with the
performance governor, its medians were 2.043 ms standalone CLI, 1.711 ms daemon
CLI and 0.238 ms daemon socket roundtrip. Both the server and user-visible
end-to-end 5-ms gates pass for this one-target certificate, and daemon mode is
1.19x faster than standalone. This proves the former second-process
architecture is gone; it does not imply sub-5-ms for a 10k-file certificate or
under arbitrary contention. The report keeps the earlier workload distinct
from the checked 10k standalone result.

## 10k daemon versus Ninja harness

The large-graph harness generates one 10,000-target linear genrule graph with
equal commands and declared inputs for Frost and Ninja:

```bash
cargo run --release --locked -p frostbuild-bench --bin frost-bench-rs -- \
  daemon-graph --frost /absolute/path/to/release/frost \
  --targets 10000 --iterations 31 \
  --out bench/baselines/<date>-<host>-daemon-10k.json
```

After building both graphs it starts the daemon and warms every path. No-op
iterations rotate standalone Frost, end-to-end daemon CLI, direct framed
socket and Ninja so no path always runs first. The harness then changes the
last source once per iteration and alternates Frost/Ninja order, measuring a
one-file, one-action leaf rebuild without silently treating that result as a
no-op win. Every no-op must explicitly report no work, and the direct socket
uses a nonexistent fallback executable to prove the response stayed inside
the daemon.

The watcher shortcut is installed only after the ordinary checksummed
certificate validates graph, toolchain, key environment and every recorded
input/output identity. It additionally requires all file evidence to be an
existing, non-symlink path below the workspace and outside `.git`. A quick hit
still checks the certificate identity, toolchain and client environment, then
waits for a marker event that drains earlier watcher events. Source, manifest
or `.frost` output events invalidate the proof. Missing/external/symlinked
evidence, arbitrary `pass_env`, watcher errors and marker timeouts all use the
complete certificate or child-build fallback instead.

The checked report is
[`2026-07-23-issue-25-daemon-10k.json`](../bench/baselines/2026-07-23-issue-25-daemon-10k.json).
It used Ninja 1.13.2, 8 logical CPUs, the performance governor and a starting
load average of 14.73 / 14.39 / 10.03:

| 10k linear graph, median of 31 | Time | Ninja / Frost |
|---|---:|---:|
| Frost standalone no-op | 26.712 ms | 2.19x |
| Frost daemon CLI no-op | **2.271 ms** | **25.78x** |
| Frost direct socket no-op | 0.203 ms | 289.13x |
| Ninja no-op | 58.556 ms | 1.00x |
| Frost daemon leaf change | 411.679 ms | — |
| Ninja leaf change | 63.338 ms | — |

This passes #25's exact 10k daemon median below 5 ms and greater-than-2x Ninja
gates on the recorded host. It is not evidence that Frost wins a changed leaf;
the same report shows the opposite, and no claim should omit that result or the
recorded load.

### Decomposing the leaf change (#152)

Since #152 the report is `frost-daemon-graph-v2`. Every leaf-change sample
runs with `FROST_PHASE_TIMINGS` set, so the client, the daemon that answers it
and the child build the daemon starts each append one line of consecutive,
non-overlapping phase laps. The harness nests them — client ⊃ daemon ⊃ build —
and reports the parts outside every process's own clock (exec, dynamic
loading, exit, the socket round trip) as explicit `*.outside` / `transport`
residuals, so each sample's phases sum to its measured end-to-end time.
Nested per-action costs (`action.digest_inputs`, `action.key`, …) are
reported separately as `details`. Output modification times taken outside the
timed region prove that each tool rewrote exactly one output, and the changed
artifact's bytes and digest are recorded and checked against the command.

```bash
cargo build --release --locked -p frostbuild-cli -p frostbuild-bench
target/release/frost-bench-rs daemon-graph --frost "$PWD/target/release/frost" \
  --ninja /usr/bin/ninja --targets 10000 --iterations 31 \
  --out bench/baselines/<date>-issue-152-daemon-10k-after.json
target/release/frost-bench-rs check-daemon-graph --leaf-max-ratio 2.0 \
  bench/baselines/<date>-issue-152-daemon-10k-after.json
```

`check-daemon-graph` fails a report with a missing phase, a sample whose
phases do not sum to its end-to-end time, anything but one executed and
`targets - 1` cached actions, an unverified artifact, or a daemon CLI no-op
that is not below 5 ms and more than 2x Ninja; `--leaf-max-ratio` adds the
leaf-change ceiling. The nightly Performance job runs it without that ceiling
(a shared runner's noise should not turn a nightly red on its own) and with a
`baseline_ref` input builds an older commit and measures it first on the same
runner.

Reports:
[`2026-09-25-issue-152-daemon-10k-before.json`](../bench/baselines/2026-09-25-issue-152-daemon-10k-before.json)
(0.13.2 plus the phase instrumentation alone) and
[`2026-09-25-issue-152-daemon-10k-after.json`](../bench/baselines/2026-09-25-issue-152-daemon-10k-after.json)
(the same plus the changes below), Ninja 1.13.2, measured back to back on one
8-CPU host shared with other work, plus
[`2026-09-27-issue-152-daemon-10k-clean-runner.json`](../bench/baselines/2026-09-27-issue-152-daemon-10k-clean-runner.json)
from the nightly job on a clean 4-CPU runner:

| 10k linear graph, median of 31 | Before | After |
|---|---:|---:|
| Frost daemon leaf change (end to end) | **670.848 ms** | **208.164 ms** |
| Ninja leaf change, same run | 99.665 ms | 102.674 ms |
| Frost / Ninja leaf change | 6.73x | 2.03x |
| Frost daemon CLI no-op / Ninja no-op | 4.754 ms / 81.094 ms (17.06x) | 4.232 ms / 76.698 ms (18.12x) |
| phase `daemon.fast_noop` (daemon certificate check) | 20.080 ms | 0.043 ms |
| phase `build.certificate_check` (child certificate check) | 24.435 ms | 0.041 ms |
| phase `build.graph_load` (child graph load) | 49.123 ms | 43.972 ms |
| phase `build.engine_load` (journal + hash cache load) | 40.896 ms | 43.645 ms |
| phase `build.engine.preflight` (cache preflight) | 50.610 ms | 56.664 ms |
| phase `build.engine.workers` (scheduler / chain walk) | 232.160 ms | 7.415 ms |
| phase `build.engine.hashcache_save` (hash cache save) | 29.446 ms | 0.069 ms |
| phase `build.render_drain` (renderer drain) | 26.667 ms | 15.231 ms |
| phase `daemon.child_outside` (child exec / exit (residual)) | 21.806 ms | 17.129 ms |
| load average at start | 10.76 / 5.05 / 2.02 | 14.31 / 7.58 / 3.21 |

Where the time went before: of a 671 ms leaf change, the scheduler
walked the 9,999 cached actions of the chain one at a time — stat, key and
output check per action under the scheduler lock — for 232 ms;
the daemon and then the child each validated the same stale no-op certificate
(45 ms together); and the child decoded the journal and hash cache
and rewrote the whole cache. What changed, in order of effect:

1. **Partial preflight.** The all-or-nothing cache preflight now returns a
   verdict per action, from one parallel stat of every unique path and one
   parallel key recomputation, with an action certified only if every
   in-closure producer is certified too. Only the rest are scheduled.
2. **Directory listings, not directory mtimes, stamp the graph store.** A
   directory's mtime also moves when its listing does not (a temporary file
   created and removed, a save-by-rename), and a moved mtime recompiles the
   10k-target manifest. In an intermediate 7-sample run without this change
   the child recompiled on most leaf changes (445 ms median graph load); the
   listing (names, kinds, symlink targets) is exactly what globbing and
   package discovery read, and tests pin that an added, removed or re-kinded
   entry or a retargeted symlink still invalidates the stored graph.
3. **One certificate validation per edit.** The daemon remembers the stamp of
   a certificate it rejected and passes its digest to the child, which skips a
   second validation of the same file.
4. **Smaller writes and parallel decodes.** The hash cache appends changed
   entries (`FRSTHC03`) instead of rewriting every entry; the journal and the
   hash cache decode their frames in parallel; a plain renderer no longer
   receives one event per certified action.

The leaf change is 3.22x faster on the same host (1.98x against the 411.679 ms
of the #25 report), and the no-op gate holds. The same-run ratio to Ninja was
2.03x there, on a host under load from other jobs; a 9-sample run on the same
host while it was quiet measured 71.991 ms against Ninja's 46.961 ms (1.53x).
The ratio is now settled on a clean runner: the 2026-09-27 nightly
`daemon-graph` job, on a 4-CPU GitHub runner with a starting load average of
3.23, measured a 105.655 ms Frost daemon leaf change against Ninja's
69.342 ms — **1.52x**, median of 31 — below the ≤ 2.0x the issue asked for.
The report is checked in as
[`2026-09-27-issue-152-daemon-10k-clean-runner.json`](../bench/baselines/2026-09-27-issue-152-daemon-10k-clean-runner.json).

None of these moves a correctness boundary: action keys, the final digest
gate, the crash-safe journal, CAS verification and the watcher shortcut are
unchanged, and every action the preflight cannot prove is decided by the same
per-action path as before.

## Resource-aware scheduling calibration

The #155 fixture contains four independent 120 ms Python actions, each
declaring one CPU token and 600 MiB. Four workers and CPU tokens are available,
but the 1,200 MiB RAM budget admits exactly two actions at once. The harness
changes a declared salt before every run so the actions execute instead of
being restored from cache, reads real `build --stats` makespan, then asks
`simulate --json` for the critical-path/journal point over the durations that
run recorded:

```bash
python3 scripts/bench_resource_scheduling.py \
  --frost /absolute/path/to/cargo-target/release/frost --iterations 7 \
  --out bench/baselines/<date>-issue-155-resource-scheduling.json
```

The checked
[`2026-08-25-issue-155-resource-scheduling.json`](../bench/baselines/2026-08-25-issue-155-resource-scheduling.json)
records every raw sample, host/load and tool versions. On its 8-CPU host the
real median was 289 ms and the resource-aware simulation was 287 ms (ratio
1.007). Both recorded peaks are the expected two CPU tokens and 1,200 MiB, with
two admission waits. This calibrates the declared-resource model for this
controlled sleep fixture; it does not model or claim memory-bandwidth, I/O or
CPU-frequency contention for real compilers.

## How to make the benchmark real

Replace simulated `.fb` sources with actual adapters:

```text
TypeScript:
  extend the checked native-tsc project with project references and watch
  measure equal bundling artifacts separately with esbuild/bun

Rust:
  extend the checked single-crate harness with cargo metadata
  cover multi-crate dependencies, features, build scripts and tests

Go:
  extend the checked package compiler/linker boundary with go list -deps -json
  cover imports/modules, build constraints, cgo, embed and tests

Python:
  extend the checked pure-wheel contract to PEP 517 metadata/extensions
  parse imports and pytest collection

Docker:
  treat layers as artifact partitions
```

Then benchmark on a real monorepo.

## Native C comparison with Zstandard

The Native C comparison workflow builds Zstandard 1.5.7 using each tool's
`cc_binary` rule. It downloads pinned inputs into a temporary directory and
publishes the raw samples as `native-zstd`. To repeat on Linux, point at a
local source tree and the Bazel 9.4.0 binary.

```sh
cargo build --locked --release -p frostbuild-cli
python3 scripts/bench_zstd.py /path/to/zstd-1.5.7 --frost target/release/frost \
  --bazel /path/to/bazel --out zstd.json
```

Four local jobs compile the library with GCC. The first build includes setup,
repository resolution and server startup, so it is recorded separately.
The script then alternates the order within each pair. Every sample must
compress and decompress a known payload and print the expected version.
The source and shared header edits change that number every time. The
checks run outside the timer. Each tool supplies its own default toolchain
flags in addition to the listed options. Compare elapsed time on one runner
and inspect raw samples before making a claim about developer latency.

[CI run 51925729292](https://github.com/hjosugi/frost-build/actions/runs/51925729292)
tested commit `4b5a4e9` on a four-vCPU Linux runner with GCC 15.2 and
34 translation units. The [raw samples](../bench/baselines/2026-12-26-native-zstd.json)
include initial load, flags, tool versions and the single setup run.
The Frost version string predates the release of these changes.

| Incremental build | Pairs | Frost median | Bazel 9.4.0 median |
|---|---:|---:|---:|
| No edits | 7 | 4.816 ms | 161.298 ms |
| One C source | 7 | 412.374 ms | 538.439 ms |
| Shared header | 3 | 10,891.259 ms | 12,733.039 ms |

The header comparison has only three pairs. The run gives no estimate for
distributed builds, larger monorepos or other languages.
