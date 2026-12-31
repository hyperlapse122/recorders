#!/usr/bin/env bash
# Fails when a generated Swift name of the recorders crates has no prefix.
# Usage: check-swift-names.sh <folder with the generated Swift>
set -euo pipefail
generated=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."

table() { sed -n '/^\[bindings.swift.rename\]/,$p' "$1" | grep ' = ' | sort; }
core=crates/recorders-core/uniffi.toml
files=("$generated/recorders_core.swift")

# Each driver exports types of the core, and UniFFI needs their names there again.
while read -r config; do
  crate=$(basename "$(dirname "$config")")
  if [[ $config == "$core" ]] || ! grep -q '^recorders-core' "$(dirname "$config")/Cargo.toml"; then continue; fi
  files+=("$generated/${crate//-/_}.swift")
  if missing=$(comm -23 <(table "$core") <(table "$config")) && [[ -n $missing ]]; then
    printf '%s lacks these names of the core:\n%s\n' "$config" "$missing" >&2
    exit 1
  fi
done < <(git ls-files --cached --others --exclude-standard '*uniffi.toml')

# UniFFI writes methods, which are `open func`, at the top level's indentation,
# and `public` and `enum` of an error on two lines.
names=$(perl -0ne 'print "$1\n" while /^(?:public\s+(?:struct|enum|protocol|func|typealias)|open\s+class)\s+(\w+)/mg' "${files[@]}")
if grep -vE '^(Recorders|recorders|FfiConverterTypeRecorders|uniffi)' <<<"$names"; then
  echo "the Swift names above have no prefix" >&2
  exit 1
fi
echo "swift: all $(grep -ciE '^recorders' <<<"$names") public names have the prefix"
