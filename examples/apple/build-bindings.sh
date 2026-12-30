#!/usr/bin/env bash
# Builds the Rust library for iOS, the iOS simulator and macOS, and generates its
# Swift bindings. Run it before you open the project, and after each change in Rust.
#
#   ./build-bindings.sh [--simulated]
#
# --simulated adds the recorder that exists only in memory.
set -euo pipefail
cd "$(dirname "$0")"

features=()
case "${1:-}" in
  "") ;;
  --simulated) features=(--features simulated) ;;
  *) echo "usage: $0 [--simulated]" >&2; exit 2 ;;
esac

crate=../bindings
out=RecorderKit/Generated
sources=RecorderKit/Sources/RecorderKit/Generated
targets=(aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin)

rm -rf "${out:?}" "${sources:?}"
mkdir -p "$out/headers" "$sources"

# The same versions as in Package.swift. Set them only for cargo: they confuse xcodebuild.
for target in "${targets[@]}"; do
  IPHONEOS_DEPLOYMENT_TARGET=17.0 MACOSX_DEPLOYMENT_TARGET=14.0 \
    cargo rustc --release --locked --lib --crate-type staticlib --target "$target" \
    --manifest-path "$crate/Cargo.toml" ${features[@]+"${features[@]}"}
done

# Reads the interface from one library. It is the same in all of them.
# uniffi-bindgen calls `cargo metadata`, so it must run in the crate.
library=$PWD/$crate/target/aarch64-apple-darwin/release/libapp_bindings.a
absolute=$PWD/$sources
(cd "$crate" && cargo run --release --locked --features bindgen --bin uniffi-bindgen -- \
  generate "$library" --language swift --no-format --out-dir "$absolute")

# UniFFI writes one C module per crate. Xcode reads one file, with this name.
mv "$sources"/*.h "$out/headers"
for map in "$sources"/*.modulemap; do
  cat "$map"
  echo
done >"$out/headers/module.modulemap"
rm "${sources:?}"/*.modulemap

# Forwards the cancellation of a Swift task to Rust.
cp ../../crates/recorders-core/swift/RecordersCancellation.swift "$sources"

libraries=()
for target in "${targets[@]}"; do
  libraries+=(-library "$crate/target/$target/release/libapp_bindings.a" -headers "$out/headers")
done
xcodebuild -create-xcframework "${libraries[@]}" -output "$out/AppBindings.xcframework"
rm -r "${out:?}/headers"
