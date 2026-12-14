#!/usr/bin/env bash
# Run each tree's own Criterion benches and copy the estimates to the results.
# Usage: micro.sh BUILD TOOLCHAIN TREE_DIR TARGET_DIR OUT_DIR
set -euo pipefail
build=$1 toolchain=$2 tree=$3 target=$4 out=$5
mkdir -p "$out"
: > "$out/micro-$build.log"
cd "$tree"

# bench targets present in every tree first, then the ones only newer trees have
benches=(
  "azalea physics"
  "azalea pathfinder"
  "azalea-world chunks"
  "azalea-crypto my_benchmark"
  "azalea-protocol read"
  "azalea-block block"
  "azalea checks"
)
rm -rf "$target/criterion"
for b in "${benches[@]}"; do
  set -- $b
  pkg=$1 bench=$2
  if [ ! -f "$pkg/benches/$bench.rs" ]; then
    echo "$build: $pkg/$bench not in this tree, skipped" | tee -a "$out/micro-$build.log"
    continue
  fi
  echo "$build: $pkg/$bench" | tee -a "$out/micro-$build.log"
  # Criterion puts its output under CARGO_TARGET_DIR (not --target-dir)
  CARGO_TARGET_DIR="$target" ${CARGO_LOCK:+flock "$CARGO_LOCK"} cargo "+$toolchain" bench -j "${JOBS:-12}" \
    -p "$pkg" --bench "$bench" -- --noplot \
    >> "$out/micro-$build.log" 2>&1 || echo "$build: $pkg/$bench FAILED" | tee -a "$out/micro-$build.log"
done

python3 -I "$(dirname "$0")/collect_micro.py" "$target/criterion" "$out/micro-$build.json" "$build" "$toolchain"
