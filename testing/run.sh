#!/usr/bin/env bash
# Checks the Rust code and drives it from Swift and Kotlin. Needs macOS, Xcode, a
# JDK, and KOTLINC or kotlinc on the PATH. Everything it creates is in `target`.
# Usage: run.sh [bindings], where `bindings` leaves out the checks of the Rust code.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
export CARGO_TARGET_DIR=$root/target
out=$CARGO_TARGET_DIR/proof
kotlinc=${KOTLINC:-kotlinc}
jna=5.19.1
coroutines=1.11.0

step() { printf '\n== %s\n' "$*"; }

if [[ ${1:-all} != bindings ]]; then
  step "Rust"
  cargo fmt --all --check
  cargo fmt --all --check --manifest-path testing/app/Cargo.toml
  for features in "" "--features uniffi"; do
    # shellcheck disable=SC2086
    cargo clippy --quiet --workspace --all-targets $features -- -D warnings
    # shellcheck disable=SC2086
    cargo test --workspace $features 2>&1 | grep -E '^(test result: .* [1-9][0-9]* passed|error|.*FAILED)'
  done
  if cargo tree --workspace --edges normal --target all | grep uniffi; then
    echo "uniffi leaked into the default build" >&2
    exit 1
  fi
  echo "cargo tree: no uniffi without the feature"
fi

step "Bindings, generated once from the consumer's library"
rm -rf "$out"
mkdir -p "$out/tmp"
export TMPDIR=$out/tmp
(cd testing/app && cargo build --quiet -p consumer --features bindgen)
for language in swift kotlin; do
  (cd testing/app && "$CARGO_TARGET_DIR/debug/uniffi-bindgen" generate \
    "$CARGO_TARGET_DIR/debug/libconsumer.dylib" --language $language --no-format --out-dir "$out/$language")
done
testing/check-swift-names.sh "$out/swift"

step "Swift"
# A static library does not name the frameworks of recorders-desktop.
frameworks=(-framework CoreBluetooth -framework CoreLocation -framework CoreWLAN -framework SecurityFoundation)
modules=()
for map in "$out"/swift/*.modulemap; do modules+=(-Xcc "-fmodule-map-file=$map"); done
swift_flags=(-swift-version 6 -warnings-as-errors "${modules[@]}" -I "$out/swift")
xcrun swiftc "${swift_flags[@]}" "$out"/swift/*.swift crates/recorders-core/swift/*.swift testing/swift/*.swift \
  "$CARGO_TARGET_DIR/debug/libconsumer.a" "${frameworks[@]}" -o "$out/swift-demo"
"$out/swift-demo"

step "Swift without the prefix (must not compile)"
cp -R "$out/swift" "$out/unprefixed"
sed -i '' 's/RecordersStatus/Status/g' "$out"/unprefixed/recorders_core.swift
if xcrun swiftc -typecheck "${swift_flags[@]}" "$out"/unprefixed/*.swift 2>"$out/unprefixed.log"; then
  echo "the unprefixed names did not collide" >&2
  exit 1
fi
grep -m1 -o "error: invalid redeclaration of 'Status'" "$out/unprefixed.log"

step "Kotlin"
maven=https://repo1.maven.org/maven2
curl -fsSL -o "$out/jna.jar" "$maven/net/java/dev/jna/jna/$jna/jna-$jna.jar"
curl -fsSL -o "$out/coroutines.jar" \
  "$maven/org/jetbrains/kotlinx/kotlinx-coroutines-core-jvm/$coroutines/kotlinx-coroutines-core-jvm-$coroutines.jar"
find "$out/kotlin" -name '*.kt' >"$out/sources"
"$kotlinc" -nowarn -cp "$out/jna.jar:$out/coroutines.jar" "@$out/sources" testing/kotlin/Main.kt \
  -include-runtime -d "$out/demo.jar"
java -Djava.io.tmpdir="$TMPDIR" -Djna.library.path="$CARGO_TARGET_DIR/debug" \
  -cp "$out/demo.jar:$out/jna.jar:$out/coroutines.jar" MainKt
