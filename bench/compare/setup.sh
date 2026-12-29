#!/bin/bash
# Usage: setup.sh WORKDIR [BLOOD_SRC]
# Clones and builds the Rust side, builds the Rust probe in rust/, and builds the Blood benchmarks
# from a copy of BLOOD_SRC.
set -euo pipefail

[ $# -ge 1 ] || { echo "usage: setup.sh WORKDIR [BLOOD_SRC]" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"
W=$(cd "$1" && pwd)
BLOOD_SRC=$(cd "${2:-$HERE/../..}" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
case "$W/" in "$REPO"/*) echo "WORKDIR must be outside the repository" >&2; exit 2;; esac
case "$W/" in "$BLOOD_SRC"/*) echo "WORKDIR must be outside BLOOD_SRC" >&2; exit 2;; esac

COMMIT=907d0ac84686ceabce20443b82030f94aa82cfa7
RUST_SRC=${SEGMENT_LOG_RUST_SRC:-https://github.com/ironflowx/segment-log}
export PATH="$HOME/.blood/bin:$PATH"
mkdir -p "$W/bin" "$W/raw/setup"
rm -f "$W/setup.ok"

echo "== Rust: clone and build"
[ -d "$W/rust/.git" ] || git clone --quiet "$RUST_SRC" "$W/rust"
git -C "$W/rust" checkout --quiet --detach "$COMMIT"
(
  cd "$W/rust"
  unset CARGO_TARGET_DIR RUSTFLAGS
  cargo build --release --locked >"$W/raw/setup/cargo-build.log" 2>&1
  cargo build --release --locked -p segment-log-core --examples --message-format=json \
    >"$W/raw/setup/cargo-examples.json" 2>"$W/raw/setup/cargo-examples.log"
  cargo test -p segment-log-core --lib --release --locked --no-run --message-format=json \
    >"$W/raw/setup/cargo-test.json" 2>"$W/raw/setup/cargo-test.log"
  { rustc --version; cargo --version; } >"$W/raw/setup/rust-versions.txt"
)
# The probe is built from a copy, so that nothing is written beside its sources. It takes the same
# commit from GitHub (or cargo's cache), pinned in its Cargo.toml.
rm -rf "$W/probe-src"
cp -R "$HERE/rust" "$W/probe-src"
(
  cd "$W/probe-src"
  unset RUSTFLAGS
  CARGO_TARGET_DIR="$W/probe-target" cargo build --release --locked >"$W/raw/setup/cargo-probe.log" 2>&1 ||
    { cat "$W/raw/setup/cargo-probe.log" >&2; exit 1; }
)
cp "$W/probe-target/release/segment-log-compare-probe" "$W/bin/rust-probe"
python3 -I - "$W" <<'PY'
import json, os, shutil, sys
w = sys.argv[1]
def artifacts(name):
    for line in open(os.path.join(w, "raw/setup", name)):
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m.get("executable"):
            yield m
for m in artifacts("cargo-examples.json"):
    if m["target"]["name"] in ("readers_probe", "sealed_probe"):
        shutil.copy2(m["executable"], os.path.join(w, "bin", "rust-" + m["target"]["name"]))
tests = [m["executable"] for m in artifacts("cargo-test.json")
         if m["profile"]["test"] and m["target"]["name"] == "segment_log_core"]
assert len(tests) == 1, tests
shutil.copy2(tests[0], os.path.join(w, "bin", "rust-append"))
PY

echo "== Blood: copy $BLOOD_SRC and build"
rm -rf "$W/blood-src"
mkdir -p "$W/blood-src"
rsync -a --exclude .git --exclude /bench/compare --exclude target "$BLOOD_SRC/" "$W/blood-src/"
TREE=$(cd "$W/blood-src" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
(
  cd "$W/blood-src"
  for b in append read open; do
    blood build --release "segment_log_bench.$b.main" -o "$W/bin/blood-$b" >"$W/raw/setup/blood-build-$b.log" 2>&1 ||
      { cat "$W/raw/setup/blood-build-$b.log" >&2; exit 1; }
  done
)

echo "== facts"
DEV=$(df -P "$W" | awk 'NR==2 {print $1}')
{
  echo "chip: $(sysctl -n machdep.cpu.brand_string)"
  echo "cores: $(sysctl -n hw.physicalcpu) ($(sysctl -n hw.perflevel0.physicalcpu 2>/dev/null || echo '?') performance, $(sysctl -n hw.perflevel1.physicalcpu 2>/dev/null || echo '?') efficiency)"
  echo "RAM: $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "OS: $(sw_vers -productName) $(sw_vers -productVersion) ($(sw_vers -buildVersion)), $(uname -sr)"
  echo "work directory volume: $DEV, $(diskutil info "$DEV" | awk -F': *' '/Type \(Bundle\)|Protocol|Solid State|FileVault/ {gsub(/^ +/,""); printf "%s %s; ", $1, $2}')"
  echo "rust: $(head -1 "$W/raw/setup/rust-versions.txt"); $(tail -1 "$W/raw/setup/rust-versions.txt")"
  echo "rust source: commit $(git -C "$W/rust" rev-parse HEAD) from $RUST_SRC"
  echo "blood: $(blood --version)"
  echo "blood source: $BLOOD_SRC, sha256 of the copied tree $TREE"
} >"$W/facts.txt"
(cd "$W/bin" && shasum -a 256 *) >"$W/raw/setup/binaries.sha256"
date -u +%FT%TZ >"$W/setup.ok"
cat "$W/facts.txt"
echo "setup done"
