#!/usr/bin/env python3
"""Fails when the repository holds something that must not be public.

Checks every tracked file, or with --history every file and message of every
commit that HEAD reaches. The rules are in check-public.json. Blocked words are
stored as hashes, so that the list does not publish them. Add one with:

    printf 'some words' | scripts/check-public.py --hash
"""

import argparse
import json
import re
import subprocess
import sys
import unicodedata
from functools import lru_cache
from hashlib import sha256
from pathlib import Path, PurePosixPath

BLOCKED_TYPES = set("""
.a .aab .aar .apk .bin .der .dex .dfu .dll .dylib .elf .exe .fw .hex .img .ipa .jks .key .keystore
.mobileprovision .mp3 .ogg .opus .ota .p12 .pcap .pcapng .pem .pfx .pklg .rom .so .uf2 .wav .zip
""".split())
PRIVATE_KEY = re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\sA-Za-z0-9+/=\\]{64,}-----END")
SECRET = re.compile(
    r"(?:AKIA|ASIA)[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36,}|github_pat_\w{40,}"
    r"|xox[baprs]-[A-Za-z0-9-]{20,}|AIza[\w-]{35}|eyJ[\w-]{10,}\.eyJ[\w-]{10,}\."
    r"|^[ \t]*(?:export[ \t]+)?(?:NOTE_APP_KEY|NOTE_AUTH_AES_KEY_HEX|PLAUD_RESPONSE_KEY|CARGO_REGISTRY_TOKEN)"
    r"[ \t]*=[ \t]*['\"]?[A-Za-z0-9+/_=-]{12}",
    re.ASCII | re.MULTILINE,
)
WORD = re.compile(r"[^\W_]+")
CAMEL = re.compile(r"([a-z0-9])(?=[A-Z])")


def git(*args, data=None):
    return subprocess.run(["git", *args], input=data, stdout=subprocess.PIPE, check=True).stdout


def term_hash(term):
    return sha256(b"plaud:" + term.encode()).hexdigest()


def variants(word):
    # Korean particles are attached to the word.
    if unicodedata.name(word[0], "").startswith("HANGUL "):
        return [word[:length] for length in range(min(2, len(word)), len(word) + 1)]
    return [word]


class Check:
    def __init__(self, rules):
        self.terms = set(rules["blockedTerms"])
        self.binaries = set(rules["reviewedBinaries"])
        self.images = set(rules["blockedImages"])

    @lru_cache(maxsize=200_000)
    def blocked(self, term):
        return term_hash(term) in self.terms

    def blocked_term(self, text):
        for version in {text, CAMEL.sub(r"\1 ", text)}:
            before = []
            for word in WORD.findall(version.lower()):
                for variant in variants(word):
                    if any(self.blocked(" ".join([*before[start:], variant])) for start in range(len(before) + 1)):
                        return True
                before = [*before, word][-2:]
        return False

    def problems(self, path, data):
        digest = sha256(data).hexdigest()
        text = f"{path}\n{data.decode('utf-8', errors='replace')}"
        if PRIVATE_KEY.search(text):
            yield "private key"
        if SECRET.search(text):
            yield "credential"
        if self.blocked_term(text):
            yield "blocked term"
        if digest in self.images:
            yield "manufacturer firmware"
        if digest not in self.binaries:
            if PurePosixPath(path.lower()).suffix in BLOCKED_TYPES:
                yield "blocked file type"
            elif b"\0" in data:
                yield "binary file without a review"


def objects(history):
    """Yields the path, the id, and the content of each object to check."""
    if history:
        lines = git("rev-list", "--objects", "HEAD").decode().splitlines()
        entries = [(oid, path) for oid, _, path in (line.partition(" ") for line in lines)]
    else:
        lines = git("ls-files", "--stage", "-z").decode().split("\0")
        entries = [(line.split()[1], line.partition("\t")[2]) for line in lines if line]
    stream = git("cat-file", "--batch", data="".join(oid + "\n" for oid, _ in entries).encode())
    position = 0
    for oid, path in entries:
        end = stream.index(b"\n", position)
        _, kind, size = stream[position:end].split()
        position = end + 1 + int(size)
        if kind != b"tree":
            yield path, oid, stream[end + 1:position]
        position += 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--history", action="store_true", help="check all commits that HEAD reaches")
    parser.add_argument("--hash", action="store_true", help="print the hash of the words on standard input")
    args = parser.parse_args()
    if args.hash:
        print(term_hash(" ".join(WORD.findall(sys.stdin.read().lower()))))
        return 0
    check = Check(json.loads(Path(__file__).with_name("check-public.json").read_text()))
    count = failures = 0
    for path, oid, data in objects(args.history):
        count += 1
        for problem in check.problems(path, data):
            failures += 1
            # The path can hold the secret, so name the object. `git log --find-object` finds it.
            print(f"{oid[:12]}: {problem}", file=sys.stderr)
    print(f"public check: {count} objects, {failures} problems")
    return int(failures > 0)


if __name__ == "__main__":
    sys.exit(main())
