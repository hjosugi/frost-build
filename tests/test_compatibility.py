"""Freeze the released CLI independently of the generated current snapshot."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


def surface(text):
    commands = {}
    for line in text.splitlines():
        path, positionals, options = [], [], set()
        for token in line.split():
            if token.startswith("<"):
                positionals.append(token)
            elif token.startswith("-"):
                names, _, value = token.partition("=")
                options.update((name, value) for name in names.split("/"))
            else:
                path.append(token)
        key = " ".join(path)
        if not key or key in commands:
            raise ValueError(f"invalid or duplicate command {key!r}")
        commands[key] = (positionals, options)
    return commands


def changes(before, after):
    current = surface(after)
    for name, (args, options) in surface(before).items():
        if name not in current:
            yield f"removed command {name}"
            continue
        new_args, new_options = current[name]
        if args != new_args:
            yield f"{name} positionals changed from {args} to {new_args}"
        for flag, value in sorted(options - new_options):
            yield f"{name} lost {flag}{'=VALUE' if value else ''}"


class Surface(unittest.TestCase):
    def test_released_commands_still_work(self):
        before = ROOT / "tests/fixtures/cli-v0.17.3.txt"
        after = ROOT / "crates/frostbuild-cli/tests/cli-surface.txt"
        self.assertEqual(list(changes(before.read_text(), after.read_text())), [])

    def test_additions_and_breakage(self):
        old = "frost run <target> <args...> -j/--jobs=VALUE --quiet"
        self.assertEqual(list(changes(old, old + " --other\nfrost new")), [])
        for broken in [
            old.replace("run", "start"), old.replace("-j/", ""),
            old.replace("=VALUE", ""), old.replace("--quiet", "--quiet=VALUE"),
            old.replace("...", ""), old.replace("<target> <args...>", "<args...> <target>"),
        ]:
            self.assertTrue(list(changes(old, broken)), broken)


MANIFEST = """
[toolchain]
cc = "/bin/sh"
cxx = "/bin/sh"
ar = "/bin/sh"

[target.copy]
kind = "genrule"
cmd = "cat seed.txt > ${out}"
inputs = ["seed.txt"]
outputs = ["gen/message"]

[target.bad]
kind = "genrule"
cmd = "exit 7"
inputs = ["seed.txt"]
outputs = ["gen/unused"]
"""


@unittest.skipUnless(os.getenv("FROST_PREVIOUS") and os.getenv("FROST_CANDIDATE"),
                     "set FROST_PREVIOUS and FROST_CANDIDATE for the Unix release probe")
class Upgrade(unittest.TestCase):
    def check_shape(self, old, new, path):
        self.assertIs(type(new), type(old), path)
        if isinstance(old, dict):
            for key, value in old.items():
                self.assertIn(key, new, path)
                self.check_shape(value, new[key], f"{path}.{key}")
        elif isinstance(old, list) and old:
            self.assertTrue(new, path)
            self.check_shape(old[0], new[0], path + "[0]")

    def test_upgrade_with_existing_state(self):
        previous = Path(os.environ["FROST_PREVIOUS"]).resolve(strict=True)
        candidate = Path(os.environ["FROST_CANDIDATE"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "frost.toml").write_text(MANIFEST)
            seed, output = root / "seed.txt", root / "gen/message"
            seed.write_bytes(b"first")

            def invoke(tool, *args, code=0):
                run = subprocess.run([tool, "--no-frostrc", *args], cwd=root,
                                     capture_output=True, text=True, timeout=30)
                self.assertEqual(run.returncode, code, (tool, args, run.stdout, run.stderr))
                return run.stdout

            def probe(tool):
                invoke(tool, "build", "bad", "--no-tui", code=1)
                invoke(tool, "build", "absent", code=2)
                invoke(tool, "build", "--unknown-flag", code=2)
                return {cmd: json.loads(invoke(tool, *cmd.split(), "--json", code=int(cmd == "lint"))) for cmd in
                        ("info", "query targets", "lint", "doctor", "cache stats", "daemon status")}

            def build(tool):
                events = root / "events.ndjson"
                events.unlink(missing_ok=True)
                invoke(tool, "build", "copy", "--no-tui", "--build-event-json", str(events))
                self.assertEqual(output.read_bytes(), seed.read_bytes())
                return {e["event"]: e for e in map(json.loads, events.read_text().splitlines())}

            self.assertEqual(invoke(previous, "--version").strip(), "frost 0.17.3")
            old_fields = probe(previous)
            old_build = build(previous)
            old_hit = build(previous)
            self.assertIn("all_cached", old_hit)
            stat = seed.stat()
            time.sleep(0.02)
            seed.write_bytes(b"other")
            os.utime(seed, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            self.assertEqual(seed.stat().st_mtime_ns, stat.st_mtime_ns)
            new_build = build(candidate)
            new_hit = build(candidate)
            for old, new in [(old_build, new_build), (old_hit, new_hit)]:
                self.check_shape(old, new, "events")
                for name in old:
                    self.assertEqual(old[name]["schema"], new[name]["schema"])
            self.assertEqual(new_build["action_finished"]["result"], "executed")
            new_fields = probe(candidate)
            self.check_shape(old_fields, new_fields, "json")
            for key in ("config", "workspace_root", "output_dir", "bin_dir"):
                self.assertEqual(old_fields["info"][key], new_fields["info"][key])
            self.assertEqual(old_fields["query targets"]["targets"],
                             new_fields["query targets"]["targets"])
            self.assertEqual(old_fields["lint"]["findings"][0]["rule"],
                             new_fields["lint"]["findings"][0]["rule"])


if __name__ == "__main__":
    unittest.main()
