#!/usr/bin/env bash
# Builds the replacement ROM into the board, or compares the two with --check.
# The bytes depend on the compiler, which the rust-toolchain.toml of the repository fixes.
set -euo pipefail
cd "$(dirname "$0")"
stored=../src/note_pro/rom.thumb

# These would make the bytes depend on the caller.
unset RUSTUP_TOOLCHAIN RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_BUILD_RUSTFLAGS
rustup target add thumbv7em-none-eabi
cargo rustc --release --locked --target-dir target -- -Clink-arg=--oformat=binary
built=target/thumbv7em-none-eabi/release/plaud-note-pro-rom

case ${1-} in
--check)
  cmp "$built" "$stored" || {
    echo "The stored ROM differs from its source. Run testing/plaud-firmware/rom/build.sh." >&2
    exit 1
  }
  ;;
"") cp "$built" "$stored" ;;
*)
  echo "usage: build.sh [--check]" >&2
  exit 2
  ;;
esac
