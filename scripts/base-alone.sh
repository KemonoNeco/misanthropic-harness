#!/usr/bin/env bash
# Shows that the base needs none of the features built on it: builds and tests a copy of the last commit without the crates for
# learning. Give a folder for the build output to use it again next time.
set -euo pipefail
# With -m, the files are as new as the copy. Else Cargo takes an old commit for what it built last.
root=$(git rev-parse --show-toplevel)
copy=$(mktemp -d)
trap 'rm -rf "$copy"' EXIT
git -C "$root" archive HEAD | tar -x -m -C "$copy"
rm -rf "$copy"/plugins/{growth,upkeep,outcomes,training} "$copy"/programs "$copy"/eval/growth
cd "$copy"
sed -i 's/, "programs\/\*"//' Cargo.toml
CARGO_TARGET_DIR=${1:-$root/target/base-alone} cargo test --workspace --features claude
