# Bazel gap analysis: what FrostBuild adopts, already solves, or rejects

Decision record, July 2026. Sources: bazel.build docs, blog.bazel.build, the
bazelbuild/bazel issue tracker and community postmortems. Bazel is the most
capable C/C++ monorepo engine in production; this document maps each of its
capabilities and each of its chronic pain points to a FrostBuild decision:
**adopt** (lean subset), **already solved by design**, or **reject with
rationale**. The companion strategy docs are
[00](00_world_fastest_build_tools.md), [01](01_architecture_nix_bazel_micro_partition.md)
and [02](02_two_x_strategy.md).

## Capability decisions

| Bazel capability | Decision | FrostBuild form |
|---|---|---|
| Platforms, toolchains, cross-compilation (`--platforms`, `cc_toolchain`, exec/target configs) | **Adopt — shipped** | `[platform.<name>]` toolchain overlays + `--platform`; per-platform output trees, graph caches and journal namespaces; sysroot expansion; real device builds verified by an aarch64 E2E test. The full feature-configuration DSL (features/action_configs templating) is rejected: the whole resolved toolchain hashes into every action key instead. |
| Query languages (`query`/`cquery`/`aquery`: `deps`, `rdeps`, `somepath`, `allpaths`, file→target, `kind`/`attr` filters, `--output`) | **Adopt — shipped, minus the expression language** | `frost query deps/rdeps/somepath/allpaths/owners` reads the stored graph. `owners` is the file→target direction, over declared action inputs including the generated headers a genrule dependency contributes; a header discovered only through a depfile is build state, which `explain` reports. `allpaths` is bounded by `--limit` and says when it stopped, because the count is exponential on stacked diamonds. `--kind` and `--attr NAME=PATTERN` (deps, srcs, outputs, sandbox, timeout) filter every function against closed sets, so a typo fails rather than widening the answer. `--output text\|json\|label-kind\|dot`; `--json` remains the older spelling of `--output json`. The expression language (`deps(//foo) except //bar`) is rejected: composition belongs to the shell. `compdb`, `plan`, `explain` and the Chrome trace cover the common action-query uses, and affected-test selection is an `rdeps` special case. |
| Remote cache / remote execution (REAPI), Build without the Bytes | **Cache and file-action execution** ([07](07_remote_cache_study.md)/[11](11_remote_execution_study.md)) | The REAPI v2 cache adapter shipped in #144: `--remote-cache grpc://…` speaks gRPC/protobuf, verifies every blob and falls back to local. The HTTP backend now also speaks `https://` with host-native trust roots and an `?authorization=` header, and uploads run on a background publisher off the critical path. Explicit `--remote-execute` supports Unix commands and genrules with declared file outputs. Native compiler actions and directory outputs stay local. BwoB's multi-year "output not found" bug tail is the cautionary tale for keeping v1 fully materialized; output-group selection and the deferred-materialization boundary are specified in [34](34_output_groups_and_deferred_materialization.md). |
| `aquery` (resolved action introspection) | **Adopt — shipped** | `frost query actions` reports the action closure's ids, argv, environment, declared/order-only inputs, outputs and owned directories as text or JSON. It is configuration-free (the graph is), so `frost plan` remains the configuration-aware dry run. `frost journal export` carries the key material a cache-miss comparison needs. |
| Response files / long argument lists (`--min_param_file_size`) | **Adopt — shipped** | `response_file = "off" \| "auto" \| "always"` on a target writes an `@file` when the expanded argv crosses `response_file_threshold` (default 128 KiB). The mode is action-key material; `--sandbox` keeps argv inline because its visible set is declared. See [06](06_manifest_spec.md). |
| Build Event Protocol | **Adopt — opt-in subset** | `--build-event-protocol FILE` writes a BEP-shaped NDJSON subset (`started`, `actionExecuted`, `testResult`, `finished`) for dashboards that already speak that shape. It is explicitly not a protobuf compatibility claim; the native `--build-event-json` stream stays the contract, and `--invocation-id` correlates both. |
| Execution-requirement tags (`no-cache`, `no-sandbox`, `local`, …) | **Adopt, but typed** | Bazel's stringly tags are a documented mess (bazel#25399, bazel#6038, bazel#10205). FrostBuild uses typed manifest fields (`sandbox = false` exists today; `cache`/`network` follow the same pattern). |
| Build stamping (`--workspace_status_command`, volatile/stable split) | **Adopt** | The volatile/stable file trick is the industry's best answer to "embed the git SHA without breaking incrementality" and is small to implement. |
| Test encyclopedia: sharding protocol, flaky retries, cached results | **Adopt — shipped** | Test results are cached actions with `(cached)` reporting. `shard_count` gives each target N independently cached, scheduled and stamped shard actions, exporting `TEST_SHARD_INDEX`, `TEST_TOTAL_SHARDS`, `TEST_SHARD_STATUS_FILE` and the googletest spellings; `flaky_retries` reruns a failing test a bounded number of times, reports the pass as **flaky** and deliberately does not cache it, while `--runs-per-test` suppresses retries so a repeated-pass hunt cannot hide a flake. A shard whose runner ignored the protocol is the author's declared risk, not silently multiplied work. |
| Visibility / `package_group` | **Shipped** | A `visibility` list on targets and named `[visibility.*]` groups, enforced at manifest load. Public by default rather than private: frost has workspaces in the world, and `frost lint` names the crossings instead of breaking them. |
| Execution log & cache-miss forensics (`--execution_log_compact_file`) | **Adopt (mostly shipped)** | The journal already records per-action keys/inputs/reasons; `frost explain` surfaces why-rebuilt. A journal-diff subcommand closes the gap. |
| `select()` / configurable attributes | **Shipped (tiny subset)** | `[target.NAME.platform.PLAT]` overrides `srcs`/`deps`/`includes` and adds to `cflags`/`ldflags`, keyed on declared platforms only. No predicate language, and a section cannot change a target's kind or outputs — a platform chooses what a target is built from, never what it is. |
| Configuration transitions (Starlark, split transitions) | **Reject** | A major source of Bazel's configured-graph blowup and memory pain. FrostBuild's fixed axes (platform × profile) cover the C/C++ need; host tools keep building for host in the same invocation because genrules/tests run host-side. |
| Aspects (user-programmable graph walks) | **Reject** | Requires the providers/rules meta-platform. FrostBuild ships the useful walks built in: compdb, graph, trace, explain. |
| bzlmod / external dependency management | **Reject full system; pinned-fetch subset shipped** | Registry+MVS+extensions took Bazel three major versions and still churns (bazel#23023). Root-level `[fetch.NAME]` pins one HTTP(S) tar.gz/ZIP by SHA-256, optionally strips one prefix, publishes atomically into a non-overlapping vendor directory and stores the verified archive in CAS. Targets opt in with `fetches`; every materialized file enters their action keys. `frost fetch` is the only network path (`--force`/`--offline` are explicit), while a build with missing state fails with the exact fetch command to run. Archive prerequisites are named explicitly with `requires`. The manifest has no registry, version solver, Git fetch or implicit build-time download. |
| Persistent workers, dynamic execution | **Defer — measured, design fixed** ([31](31_persistent_workers.md)) | Measured for javac and tsc: a warm worker removes most of a cold JVM/Node compiler's cost, while native TypeScript 7 removes it without one. Workers wait for per-request input materialization, since the bwrap sandbox is per-process; when they land they speak Bazel's worker protocol, key workers by toolchain closure/environment/cwd, reuse only by input digest and rerun cold under `--check-determinism`. Dynamic execution stays v2 behind remote `Execute` (#144), per-action cancellation and a determinism-gated publication rule. |
| Starlark rules/macros platform | **Reject** | The core complexity bet FrostBuild inverts: declarative TOML with a fixed, well-chosen rule vocabulary. Escape hatches are genrules and commands, not an embedded language. |

## Migration surface

`frost import-bazel` asks Bazel to expand macros/globs and imports its documented
query XML for a conservative `cc_library`/`cc_binary`/`cc_test` subset. It
generates package manifests, rewrites labels, supports dry-run and refuses to
overwrite. It rejects `select()`, external repositories and every known native
attribute whose semantics Frost cannot yet preserve. This is a migration
scaffold, not Starlark compatibility or configured-toolchain extraction; the
full contract and stop list are in [23](23_bazel_migration.md). Once imported,
native targets use the same `run`, `dev` (successful-build process restart),
debugger and IDE paths as handwritten Frost targets. Before import,
`frost bazel-dev` keeps Bazel's graph/server/cache authoritative and layers the
same success-only process-tree restart policy over `bazel build`/`bazel run`.
This is restart hot reload, not a BEP module-patch protocol.

## Pain points already solved by design

These are Bazel's highest-thumbs chronic issues and the architectural bet that
avoids each. They are the *reason* FrostBuild's core looks the way it does;
regressions against this table are architecture bugs.

| Bazel pain (evidence) | Root cause | FrostBuild counter-design |
|---|---|---|
| Multi-GB JVM heaps, OOMs, `-Xmx` tuning folklore (bazel discussions #18700) | Whole Skyframe graph retained on a GC heap; RAM trades against incrementality | Graph state is an mmap'd on-disk store; the daemon holds pages, not a heap. No GC, no ceiling flag. |
| Analysis phase dominates wall time; Skymeld only overlaps it (bazel#2906, #13593) | Analysis is *program execution*: Starlark runs to produce the action graph | The action graph is data: manifest parse + fingerprint check, O(changes) warm, mmap-loaded cold. |
| Flag flip wipes the single-slot analysis cache; separate `--output_base` workaround (bazel#14179, #10902, #16804) | One analysis cache slot per server | Configuration (platform, profile, toolchain hash) keys every action; debug↔release↔device switches are lookups, and all states stay warm concurrently. Verified by E2E. |
| Sandbox slowness, worst on macOS (bazel#8230, #10130, #16711) | Per-action symlink forest, O(inputs) syscalls | bubblewrap bind-mounts: O(mounts) per action. (And the reason macOS sandboxing is explicitly out of scope in [09](09_platform_support.md).) |
| Silent host-toolchain autodetection breaks hermeticity (bazel discussions #18332, #9213) | Legacy autoconfig fallback | No autodetect fallback: drivers are declared, and every driver binary hashes into every action key — an apt-upgraded gcc is a cache miss, not staleness. |
| Cold start / server handshake failures (bazel#3602, #5858) | Fast requires a warm JVM server | Native binary, ms startup; the daemon is an optimization, not a requirement — the mmap store keeps serverless invocations warm. |
| "Just run bazel clean" incremental escapes (bazel#12462, #11200, #13135) | Mutable convenience output trees desync from graph state | Outputs are content-addressed in the CAS and re-materialized from the journal; determinism-check mode turns nondeterminism into an error instead of latent cache poison. |
| Ecosystem churn: WORKSPACE→bzlmod forced migration, `--incompatible_*` matrices (bazel#23023) | Extensibility platform + LTS breakage policy | One binary, versioned boring manifest, no external ruleset ecosystem to churn. |
| IDE integration requires third-party "de-Bazeling" aspects (hedronvision extractor) | Post-analysis actions hidden behind wrappers | Actions store real compiler argv; `frost compdb` is first-party and lossless. |
| Windows/macOS friction: path limits, symlink farms, sandbox tax | Linux-first primitives ported literally | **Shipped** (#146, [09](09_platform_support.md)): `--hermetic` materializes each action's declared visible set with a probed reflink → hardlink → copy strategy (hardlink → copy on Windows) instead of porting the Linux sandbox; paths beyond `MAX_PATH`, case-only output collisions and Windows-unstorable names have explicit, tested rules. Device builds for such targets also work from a Linux host via `[platform.*]` cross toolchains. |

## What Bazel still does better

Honest ledger, kept current so the project never argues against a strawman:
mature remote execution at fleet scale, dynamic execution racing, a decade of
rule ecosystems for dozens of languages, full BEP schemas (frost ships only an
opt-in subset), coverage pipelines, and organizational features (visibility
everywhere, `package_group`s at Google scale). The v2 remote work and the language-adapter
research ([10](10_language_adapters.md)) are scoped against this list.
