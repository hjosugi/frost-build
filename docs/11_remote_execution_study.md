# Remote execution study

Frost supports [opt-in execution of file actions](#running-file-actions-on-a-trusted-worker)
on trusted REAPI workers. Native compiler discovery, output trees and
automatic toolchain packaging still require the local executor.

## Original interoperability study

The v1 action/CAS model is REAPI-translatable without a cache-format
migration. The external interoperability gate was completed on 28 July 2026
against BuildGrid 0.8.4 and a BuildBox worker.

The checked certificate is
[`2026-07-28-buildgrid-reapi-poc.json`](../bench/baselines/2026-07-28-buildgrid-reapi-poc.json).
[`scripts/reapi_poc.py`](../scripts/reapi_poc.py) is the reusable client and
[`tests/fixtures/reapi`](../tests/fixtures/reapi) is its synthetic action input.

## Model translation

| Frost boundary | REAPI representation | Status |
|---|---|---|
| canonical direct argv, environment and working directory | `Command` | v1 canonicalization exists; adapter required |
| profile, platform and toolchain identity | `Command.platform` / executor platform | platform round trip proved |
| sorted path/digest input trace | Merkle `Directory` input root | recursive SHA-256 encoder proved |
| declared files and owned output directories | `output_paths` + `Tree` / `Directory` | nested output tree proved |
| immutable CAS objects and action records | CAS + Action Cache | upload, execution and cache hit proved |
| local BLAKE3 blob identity | REAPI digest function, normally SHA-256 | dual-digest adapter required |

Frost's constructive dependency trace is the largest semantic difference.
Frost can discover compiler inputs during a local execution, whereas REAPI
requires the complete Merkle input root before `Execute`. A remote adapter must
therefore use the last verified trace, preflight it against the current
workspace, and fall back to local discovery whenever evidence is absent or
stale. A guessed input set is never sufficient.

## External executor certificate

The experiment used a clean checkout of BuildGrid 0.8.4 at commit
`ed56c818e162ee5af82f470b09a9bff35816ec5d`, its PostgreSQL/Redis controller,
and the BuildBox image whose pulled digest was
`sha256:14d5c8129023a687d4f0093eb92d3d5ff03b76b84942910b66456549ab5cf295`.
Podman 6.0.1 provided the local container network. BuildGrid was selected as
the external OSS executor for this bounded proof; running a second
implementation such as BuildBarn would add vendor breadth but is not required
to establish that the mapping works.

Run the client in an environment containing generated REAPI Python modules and
`grpcio` (the official BuildGrid image contains both):

```bash
python scripts/reapi_poc.py \
  --remote http://controller:50051 \
  --input-root tests/fixtures/reapi \
  --timeout 45 \
  --platform OSFamily=linux \
  --platform ISA=x86-64
```

The script performs and asserts all of the following:

1. Query `GetCapabilities`; the server reported REAPI 2.0–2.2, SHA-256 and
   execution enabled.
2. Encode the fixture recursively as deterministic `Directory` messages and
   upload its blobs, `Command` and `Action` with `BatchUpdateBlobs`.
3. Deliberately omit one unique input blob. Execution must fail and identify a
   missing blob; accepting the action or returning an unrelated error fails the
   certificate.
4. Upload that blob and execute `./build.sh` on a worker constrained by
   `OSFamily=linux, ISA=x86-64`.
5. Download and digest-check the returned `Tree`, traverse
   `result/nested/output.txt`, and compare its exact contents.
6. Execute the same action with cache lookup enabled and require
   `cached_result=true`.

The measured successful execution was 1487.287 ms and the Action Cache return
was 23.877 ms on the loopback container network. The output `Tree` and file
digests in the certificate are independently reproducible from the fixture.

## Interoperability finding

BuildBox retries the deliberately absent blob and ultimately exposes it through
the operation as status code 13 (`INTERNAL`), even though its message precisely
identifies the missing digest. A Frost client must not couple recovery to one
vendor's gRPC status value. It should use `FindMissingBlobs` before execution,
validate the missing-digest evidence, upload the named objects, and bound any
retry.

The proof uses `TREE_AND_DIRECTORY` and `output_paths`. Legacy
`output_directories` alone did not make this BuildBox configuration capture the
tree, which is another reason for the adapter to negotiate capabilities rather
than infer behavior from a server name.

## v1 requirements and v2 gaps

The v1 compatibility requirements are already enforced:

- immutable digest objects are separate from action results;
- relative paths, argv and environment are canonical;
- platform, profile, toolchain closure and declared outputs participate in
  action identity;
- restoration requires the recorded output set to match exactly;
- output publication is digest-verified and atomic;
- journals are crash-safe and sandbox failures remain diagnostic.

No new v1 corrective issue is required by this experiment. The remaining work
is isolated to the v2 adapter:

- protobuf/gRPC and ByteStream clients with capability negotiation;
- verified trace to SHA-256 Merkle-tree conversion and missing-blob preflight;
- remote toolchain packaging plus executor platform selection;
- `ActionResult` file, directory, symlink, mode and stdout/stderr translation;
- cancellation, deadline and retry policy;
- remote sandbox equivalence and a local fallback on every transport or
  evidence failure.

Remote execution can now be planned as an adapter over proven boundaries, not
as a reason to weaken or redesign v1 correctness.

## Adapter transport decision (issue #144)

The adapter needs gRPC over HTTP/2 plus TLS. The workspace had no async runtime
and `remote.rs` spoke HTTP/1.1 through a hand-rolled `TcpStream` client, so the
transport was the first thing to settle. Three options were weighed:

| option | cost | risk |
|---|---|---|
| (a) `tonic` + `prost` + `tokio` + `rustls` in an isolated crate | +50 crates, the first async runtime in the tree | lowest protocol risk; the same stack gives the in-process test server |
| (b) hand-written HTTP/2 + HPACK + protobuf over `std::net` | still needs `rustls`/`ring` for HTTPS | large correctness surface: HPACK Huffman, flow control, `grpc-status` trailers, ByteStream chunking |
| (c) out-of-process adapter (a `grpcio` sidecar) | no new Rust crates | a Python runtime and a second failure domain on the remote path |

**(a) was chosen.** The protocol surface is where a remote cache must be boring,
and correctness there is worth a dependency. The stack lives in its own crate,
[`frostbuild-reapi`](../crates/frostbuild-reapi), so it cannot leak into the rest
of the build, and the backend is behind the `reapi` cargo feature (on by
default, droppable with `--no-default-features`) plus the runtime
`--remote-cache` flag. The protocol definitions are the checked-in REAPI v2
protos, with `protoc` from `protoc-bin-vendored` so no host install is assumed.

## Implementation status (issue #144)

| v2 gap | status |
|---|---|
| protobuf/gRPC, capabilities, ByteStream, batching | implemented and tested against an in-process server |
| `FindMissingBlobs` upload reduction | measured: 1000 candidates, 500 present → 500 uploads instead of 1000 (`bench/baselines/2026-09-27-reapi-find-missing.json`) |
| failure injection → local fallback | dropped stream, corrupt blob and short batch are typed errors; the backend counts them and the build runs locally |
| default off | no `--remote-cache`, no connection; `grpc://` / `grpcs://` are opt-in |
| `Execute` / `WaitExecution` client | `Execute` implemented and tested; `WaitExecution` declared |
| verified trace to SHA-256 Merkle tree | the cache uses a synthetic trace key. Execution builds the input tree and hashes the actual command and action |
| remote toolchain packaging and platform selection | declared workspace executables are uploaded. System tools come from the worker image |
| `ActionResult` file/directory/symlink/mode/stdout translation | files, executable bits, stdout and stderr supported. Trees and symlinks stay local |
| Build without the Bytes | deliberately out (v1 materializes fully) |
| dynamic execution | deliberately out (see docs/31) |


## Running file actions on a trusted worker

```sh
frost build --remote-cache grpcs://worker.example/instance --remote-upload --remote-execute --verbose
```

The extra execution flag authorizes sending the command and declared input
contents to this service. The service can supply executable outputs. Only use
a trusted instance provisioned with the same host tools and platform. A
digest verifies transfer integrity and cannot establish compiler identity.
Local and shared-cache hits still precede execution.

On Unix, a single command or genrule can run remotely when it uses plain
workspace files and produces explicitly named files. Input bytes and
executable bits must match their local fingerprints before upload. A
workspace executable must itself be a declared input. The worker receives
`LANG=C`, `LC_ALL=C` and `PATH=/usr/bin:/bin`. Actions with custom environment,
stamps, response files, timeouts, depfiles, order-only inputs, preserved
state, output directories or multiple steps stay local. Sandbox, hermetic,
no-cache and determinism modes also keep execution local. The input set is
limited to 256 MiB and each downloaded file to 256 MiB.

The client uploads missing Merkle nodes, issues Execute, and checks all
output names, file counts and digests before staging the files for publication.
Failed or malformed responses fall back to local execution. Verbose output
reports both execution and fallback. The BuildGrid job runs a real command
twice with a nested input. The CLI tests exercise opt-in, executable mode,
corrupt bytes and unexpected paths.
