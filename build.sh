#!/usr/bin/env bash
# Builds the program.
#
#   ./build.sh FILE   cargo's files go to CARGO_TARGET_DIR, or target/
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
[[ $# == 1 ]] || { echo "usage: build.sh FILE" >&2; exit 1; }
target=${CARGO_TARGET_DIR:-$here/target}

# The fixed address saves about 1.5 MB per run: a relocatable program rewrites its
# time zone tables at every start.
CARGO_TARGET_DIR=$target cargo rustc --release --locked --bin omeetingbar \
  --manifest-path "$here/Cargo.toml" -- -C relocation-model=static
install -Dm755 "$target/release/omeetingbar" "$1.new"
mv -- "$1.new" "$1"
