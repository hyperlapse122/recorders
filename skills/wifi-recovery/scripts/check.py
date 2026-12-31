#!/usr/bin/env python3
"""Explore every state of the Wi-Fi switch in crates/recorders-desktop/src/hotspot/switcher.rs.

    check.py            check the working tree
    check.py --mutants  also show that each rule fails on a broken variant

Exit status 0 means that only the known findings are left. The working tree is not changed.
"""

import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).resolve().parent
ROOT = next(path for path in HERE.parents if (path / "Cargo.lock").is_file())
WORK = ROOT / "target/wifi-recovery"
SWITCHER = "crates/recorders-desktop/src/hotspot/switcher.rs"
RULES = ["RecordBeforeSwitch", "NetworkRestored", "OneSwitcher",
         "UserChoiceKeptAtRecovery", "UserChoiceKeptAfterTransfer"]
# Rules that the current code is known to break. SKILL.md describes each finding.
KNOWN: set[str] = set()

RECORD = "        self.write(&record)?;\n"
RELEASE = "        let released = self.system.release(&record);\n"
RESULT = "        released.and(rejoined)?;\n"
# name: (rules that must fail, [(text in switcher.rs, its broken replacement)])
MUTANTS = {
    "switch before the record is written": (
        ["RecordBeforeSwitch"],
        [
            (RECORD, ""),
            ("        if joined.is_err() {\n", RECORD + "        if joined.is_err() {\n"),
        ],
    ),
    "forget the record when restoring fails": (
        ["NetworkRestored"],
        [(RESULT, "        let _ = released.and(rejoined);\n")],
    ),
    "remove the record before restoring": (
        ["NetworkRestored"],
        [
            (RELEASE, "        fs::remove_file(&path).map_err(failed)?;\n" + RELEASE),
            ("        fs::remove_file(path).map_err(failed)\n", "        Ok(())\n"),
        ],
    ),
    "go on when another process has the lock": (
        ["OneSwitcher"],
        [
            ("        file.try_lock().map_err(|error| match error {\n",
             "        let _ = file.try_lock().map_err(|error| match error {\n"),
            ("            TryLockError::Error(error) => failed(error),\n        })?;\n",
             "            TryLockError::Error(error) => failed(error),\n        });\n"),
        ],
    ),
    "retry a failed way back without the lock": (
        ["OneSwitcher"],
        [("            Hold::Owing => self.lock()?,\n        };\n",
          "            Hold::Owing => return self.restore(),\n        };\n")],
    ),
    "leave a network that the user chose": (
        ["UserChoiceKeptAtRecovery", "UserChoiceKeptAfterTransfer"],
        [("                Ok(true) => Ok(()),\n                Ok(false) =>", "                Ok(_) =>")],
    ),
    "look at the network before leaving the recorder": (
        ["UserChoiceKeptAtRecovery", "UserChoiceKeptAfterTransfer"],
        [
            (RELEASE, "        let elsewhere = self.system.elsewhere(&record);\n" + RELEASE),
            ("match self.system.elsewhere(&record) {", "match elsewhere {"),
        ],
    ),
}


def copy(source: str) -> None:
    """Put the workspace with `source` as switcher.rs into the scratch directory."""
    WORK.mkdir(parents=True, exist_ok=True)
    copy = WORK / "tree"
    shutil.rmtree(copy, ignore_errors=True)
    copy.mkdir()
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copy2(ROOT / name, copy)
    # copy2 keeps the times, so Cargo rebuilds only what changed.
    for name in ("crates", "testing"):
        shutil.copytree(ROOT / name, copy / name)
    # Thousands of flushes to the disk would take most of an hour, and no rule depends on them.
    source = source.replace(".sync_all()", ".metadata()")
    module = f'\n#[cfg(test)]\n#[path = "{HERE.as_posix()}/explore.rs"]\nmod explore;\n'
    (copy / SWITCHER).write_text(source + module)


def build(source: str, name: str) -> pathlib.Path:
    copy(source)
    run = subprocess.run(
        ["cargo", "test", "-q", "--locked", "-p", "recorders-desktop", "--lib", "--no-run", "--message-format=json"],
        cwd=WORK / "tree",
        env={**os.environ, "CARGO_TARGET_DIR": str(WORK / "build")},
        capture_output=True,
        text=True,
    )
    built = [json.loads(line).get("executable") for line in run.stdout.splitlines() if line.startswith("{")]
    if run.returncode or not any(built):
        sys.exit(f"The exploration did not finish.\n{run.stdout[-4000:]}{run.stderr[-4000:]}")
    program = WORK / f"explore-{name.replace(' ', '-')}"
    program.unlink(missing_ok=True)
    shutil.copy2(next(filter(None, built)), program)
    return program


def explore(program: pathlib.Path) -> tuple[str, dict[str, list[str]]]:
    run = subprocess.run(
        [program, "hotspot::switcher::explore::explore", "--exact", "--nocapture"],
        capture_output=True,
        text=True,
    )
    if run.returncode or "\nDONE" not in run.stdout:
        sys.exit(f"The exploration did not finish.\n{run.stdout[-4000:]}{run.stderr[-4000:]}")
    broken: dict[str, list[str]] = {}
    for line in run.stdout.splitlines():
        if line.startswith("BROKEN "):
            broken[line.split()[1]] = steps = []
        elif line.startswith("  ") and broken:
            steps.append(line)
    return re.search(r"EXPLORED (.*)", run.stdout)[1], broken


def drift() -> None:
    text = (HERE.parent / "SKILL.md").read_text()
    for name, compared in re.findall(r"^\| `(crates/[^`]+)` \| `([0-9a-f]+)` \|", text, re.M):
        now = subprocess.run(["git", "hash-object", name], cwd=ROOT, capture_output=True, text=True, check=True).stdout
        if not now.startswith(compared):
            print(f"CHANGED: {name} is now {now[:12]}. Compare it with explore.rs, then update SKILL.md.")


def mutate(source: str, name: str) -> str:
    for old, new in MUTANTS[name][1]:
        if source.count(old) != 1:
            sys.exit(f"The mutant '{name}' no longer fits switcher.rs. Update MUTANTS in check.py.")
        source = source.replace(old, new)
    return source


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mutants", action="store_true", help="also run the broken variants")
    args = parser.parse_args()
    source = (ROOT / SWITCHER).read_text()
    drift()

    print("Working tree")
    size, broken = explore(build(source, "tree"))
    print(f"  {size}")
    ok = True
    for rule in RULES:
        if rule not in broken:
            fixed = rule in KNOWN
            ok &= not fixed
            print(f"  holds   {rule}" + (" (a known finding is gone: remove it from KNOWN)" if fixed else ""))
            continue
        ok &= rule in KNOWN
        print(f"  {'KNOWN ' if rule in KNOWN else 'BROKEN'}  {rule}")
        print("\n".join("  " + step for step in broken[rule]))

    if args.mutants:
        # Cargo builds one after another. The explorations are independent.
        with ThreadPoolExecutor(min(4, os.cpu_count() or 1)) as pool:
            runs = {name: pool.submit(explore, build(mutate(source, name), name)) for name in MUTANTS}
        for name, (rules, _) in MUTANTS.items():
            size, found = runs[name].result()
            print(f"Mutant: {name}\n  {size}")
            for rule in rules:
                ok &= rule in found
                print(f"  {'caught by' if rule in found else 'MISSED by'} {rule}")
    print("OK" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
