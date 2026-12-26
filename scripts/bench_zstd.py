"""Time native C builds of an unmodified upstream Zstandard 1.5.7 tree and edits.

Supply a local source directory. All edits and both build trees live in a
fresh temporary directory. The benchmark does not edit the source checkout.
"""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile
import time

MAIN = r"""
#include <stdio.h>
#include <string.h>
#include "lib/zstd.h"
int main(void) {
    const char text[] = "incremental compression sample";
    char compressed[256], restored[256];
    size_t n = ZSTD_compress(compressed, sizeof compressed, text, sizeof text, 3);
    if (ZSTD_isError(n)) return 1;
    size_t d = ZSTD_decompress(restored, sizeof restored, compressed, n);
    if (d != sizeof text || memcmp(text, restored, d)) return 2;
    printf("%u\n", ZSTD_versionNumber());
    return 0;
}
"""
FLAGS = ["-O2", "-g0", "-DNDEBUG", "-DZSTD_DISABLE_ASM", "-DZSTD_LEGACY_SUPPORT=0"]


def prepare(source, root):
    shutil.copytree(source / "lib", root / "lib")
    (root / "main.c").write_text(MAIN)
    sources = ["main.c"] + sorted(
        str(p.relative_to(root))
        for sub in ("common", "compress", "decompress", "dictBuilder", "deprecated")
        for p in (root / "lib" / sub).glob("*.c")
    )
    if "lib/common/zstd_common.c" not in sources:
        raise ValueError("expected the Zstandard 1.5.7 source directory")
    (root / "frost.toml").write_text(
        '[workspace]\ndefault_targets = ["probe"]\n[toolchain]\ncc = "/usr/bin/gcc"\n'
        '[target.probe]\nkind = "cc_binary"\n'
        f'srcs = {json.dumps(sources)}\ncflags = {json.dumps(FLAGS)}\n'
    )
    (root / "MODULE.bazel").write_text('bazel_dep(name="rules_cc", version="0.2.17")\n')
    (root / "BUILD.bazel").write_text(
        'load("@rules_cc//cc:cc_binary.bzl", "cc_binary")\n'
        'cc_binary(name="probe", '
        f'srcs={json.dumps(sources)} + glob(["lib/**/*.h"]), '
        f'copts={json.dumps(FLAGS)})\n'
    )
    return len(sources)


def run(args, temp):
    roots = {name: temp / name for name in ("frost", "bazel")}
    for root in roots.values():
        count = prepare(args.source, root)
    startup = [args.bazel, "--ignore_all_rc_files", f"--output_user_root={temp}/server"]
    commands = {
        "frost": [args.frost, "--no-frostrc", "build", "--jobs", "4"],
        "bazel": startup + ["build", "//:probe", "--repo_env=CC=/usr/bin/gcc",
                            "--jobs=4", "--spawn_strategy=local", "--noshow_progress"],
    }
    if args.repository_cache:
        commands["bazel"].append(f"--repository_cache={args.repository_cache.resolve()}")
    products = {"frost": ".frost/bin/debug/probe", "bazel": "bazel-bin/probe"}
    samples = {}
    original = {}
    for path in ("lib/common/zstd_common.c", "lib/zstd.h"):
        original[path] = (roots["frost"] / path).read_text()
    leaf = "return ZSTD_VERSION_NUMBER;"
    header = "#define ZSTD_VERSION_RELEASE  7"
    if leaf not in original["lib/common/zstd_common.c"] or header not in original["lib/zstd.h"]:
        raise ValueError("expected unedited Zstandard 1.5.7")

    def pair(case, index, expected):
        for tool in (list(roots) if index % 2 == 0 else list(reversed(roots))):
            root = roots[tool]
            start = time.monotonic_ns()
            process = subprocess.run(commands[tool], cwd=root, capture_output=True)
            elapsed = (time.monotonic_ns() - start) / 1e6
            if process.returncode:
                raise RuntimeError((process.stdout + process.stderr).decode(errors="replace")[-4000:])
            observed = subprocess.check_output([root / products[tool]], cwd=root)
            if observed != f"{expected}\n".encode():
                raise RuntimeError(f"{tool} {case} expected {expected}, got {observed!r}")
            samples.setdefault(case, {}).setdefault(tool, []).append(elapsed)

    try:
        pair("setup", 0, 10507)
        for i in range(args.iterations):
            pair("noop", i, 10507)
        for i in range(1, args.iterations + 1):
            path = "lib/common/zstd_common.c"
            for root in roots.values():
                (root / path).write_text(original[path].replace(leaf, f"return ZSTD_VERSION_NUMBER + {i};"))
            pair("source", i, 10507 + i)
        for i in range(1, args.headers + 1):
            path = "lib/zstd.h"
            for root in roots.values():
                (root / path).write_text(original[path].replace(header, f"#define ZSTD_VERSION_RELEASE  {7+i}"))
            pair("header", i, 10507 + args.iterations + i)
    finally:
        subprocess.run(startup + ["shutdown"], cwd=roots["bazel"], timeout=120, check=False)
    return {
        "source": "Zstandard v1.5.7", "translation_units": count, "jobs": 4, "flags": FLAGS,
        "host": platform.platform(), "logical_cpus": os.cpu_count(), "initial_load": args.load,
        "versions": {name: subprocess.check_output([tool, "--version"], text=True).splitlines()[0]
                     for name, tool in [("frost", args.frost), ("bazel", args.bazel), ("gcc", "/usr/bin/gcc")]},
        "samples_ms": samples,
        "median_ms": {case: {name: statistics.median(times) for name, times in data.items()}
                      for case, data in samples.items() if case != "setup"},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--frost", required=True, type=Path)
    parser.add_argument("--bazel", required=True, type=Path)
    parser.add_argument("--repository-cache", type=Path)
    parser.add_argument("--iterations", type=int, default=7)
    parser.add_argument("--headers", type=int, default=3)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if min(args.iterations, args.headers) < 1:
        parser.error("sample counts must be positive")
    args.frost, args.bazel = args.frost.resolve(), args.bazel.resolve()
    args.load = os.getloadavg()
    with tempfile.TemporaryDirectory(prefix="frost-zstd-") as directory:
        report = run(args, Path(directory))
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report["median_ms"], indent=2))


if __name__ == "__main__":
    main()
