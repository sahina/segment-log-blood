#!/bin/bash
# Usage: run.sh WORKDIR [quick|full]
# Runs the comparison. Needs setup.sh first. Raw outputs go to WORKDIR/raw/run.
set -euo pipefail

[ $# -ge 1 ] || { echo "usage: run.sh WORKDIR [quick|full]" >&2; exit 2; }
W=$(cd "$1" && pwd)
MODE=${2:-quick}
[ -f "$W/setup.ok" ] || { echo "run setup.sh $W first" >&2; exit 2; }

ROLL=67108864      # the default roll size; the Blood open benchmark always opens with it
ACTIVE=4194304
case $MODE in
  quick)
    ROUNDS=2; APPENDS="1:200 4:150 16:100 200:50 1000:50"; PIPELINED="1000:50 10000:10"
    READ_RECORDS=500000; SMALL_RECORDS=4000; READ_SECONDS=3; OPEN_SEGMENTS=4; NEED_GB=4 ;;
  full)
    ROUNDS=${ROUNDS:-3}; APPENDS="1:2500 4:1500 16:1000 200:1000 1000:1000"; PIPELINED="1000:1000 10000:200"
    READ_RECORDS=10000000; SMALL_RECORDS=200000; READ_SECONDS=10; OPEN_SEGMENTS=100; NEED_GB=10 ;;
  *) echo "mode is quick or full" >&2; exit 2 ;;
esac
OPENS=10
TASKS=4            # threads (Rust) or tasks (Blood) that share the pipelined callers
SMALL_PER=4        # records in each frame of the small-frame read fixture
COST_PAIRS=10      # alternated pairs for the cost of Blood's `open_traced`
COST_PER=200       # records per caller in them, with 200 callers
ONLY=${ONLY:-"append read open"}
HERE=$(cd "$(dirname "$0")" && pwd)

FREE_GB=$(($(df -Pk "$W" | awk 'NR==2 {print $4}') / 1048576))
[ "$FREE_GB" -ge "$NEED_GB" ] || { echo "need $NEED_GB GiB free in $W, have $FREE_GB" >&2; exit 1; }

unset SEGMENT_LOG_BENCH_INTERVAL_US SEGMENT_LOG_BENCH_STORAGE SEGMENT_LOG_TEST_ROLL_BYTES \
  SEGMENT_LOG_BENCH_CPU SEGMENT_LOG_PIPELINE_OUT SEGMENT_LOG_GROUPS_OUT SEGMENT_LOG_TEST_READ_WINDOW

RAW=$W/raw/run
[ ! -d "$RAW" ] || mv "$RAW" "$RAW.$(date +%Y%m%d-%H%M%S)"
DATA=$W/data
mkdir -p "$RAW" "$DATA"
BIN=$W/bin
printf 'cost_pairs=%s\nmode=%s\nrounds=%s\nappends=%s\npipelined=%s\nread_records=%s\nsmall_records=%s\nsmall_per=%s\nread_seconds=%s\nopen_segments=%s\nopens=%s\ntasks=%s\nonly=%s\n' \
  "$COST_PAIRS" "$MODE" "$ROUNDS" "$APPENDS" "$PIPELINED" "$READ_RECORDS" "$SMALL_RECORDS" "$SMALL_PER" "$READ_SECONDS" "$OPEN_SEGMENTS" \
  "$OPENS" "$TASKS" "$ONLY" >"$RAW/params"
trap 'rm -rf "$DATA"' EXIT
STARTED=$(date +%s)

# step TAG CMD...: one recorded command. A failure is recorded and the run goes on.
step() {
  local tag=$1 rc=0
  shift
  {
    echo "load $(sysctl -n vm.loadavg | awk '{print $2}')"
    uptime
    ps -Ao pcpu,comm -r | head -6 || true
  } >"$RAW/$tag.load"
  { printf '%q ' "$@"; echo; } >"$RAW/$tag.cmd"
  echo "$tag" >>"$RAW/order"
  local began=$(date +%s)
  "$@" >"$RAW/$tag.log" 2>&1 || rc=$?
  echo "$rc" >"$RAW/$tag.rc"
  echo "$tag rc=$rc $(($(date +%s) - began))s $(head -1 "$RAW/$tag.load")"
}

# Appends with nothing but the library in the timed path. Group sizes are read from the segment files
# afterwards, by the same script for both sides.
append_step() { # tag cmd...
  rm -rf "$DATA/append"
  mkdir -p "$DATA/append"
  local tag=$1
  shift
  step "$tag" "$@"
  python3 -I "$HERE/frames.py" "$DATA/append/log" >"$RAW/$tag.frames" 2>&1 || true
  rm -rf "$DATA/append"
}
rust_append() { # tag callers rounds threads|"pipelined N"
  local tag=$1 callers=$2 rounds=$3
  shift 3
  append_step "$tag" "$BIN/rust-probe" append "$DATA/append/log" "$callers" "$rounds" "$@"
}
blood_append() { # tag callers rounds [arguments of bench/append.blood]
  local tag=$1
  shift
  append_step "$tag" "$BIN/blood-append" "$DATA/append/log" "$@"
}
# The instrumented runs, for flush times: the Rust repo's evidence test, which wraps the storage, and
# Blood's `open_traced`.
rust_traced() { # tag callers rounds
  rm -rf "$DATA/append"
  step "$1" env SEGMENT_LOG_EVIDENCE_DIR="$DATA/append" SEGMENT_LOG_BENCH_CALLERS="$2" SEGMENT_LOG_BENCH_ROUNDS="$3" \
    SEGMENT_LOG_DEVICE_ROUNDS=1 SEGMENT_LOG_BENCH_DEADLINE_S=3600 SEGMENT_LOG_BENCH_REOPENS=0 \
    "$BIN/rust-append" --exact acceptance::evidence::measured_appends_survive_reopen --nocapture
  rm -rf "$DATA/append"
}

# The segment files of a log: neither side may change a shared fixture.
segments() { (cd "$1" && for f in *.seg; do echo "$f $(stat -f %z "$f")"; done); }

if [[ " $ONLY " == *" append "* ]]; then
  echo "== appends"
  rust_append warmup-append-rust 16 50 threads
  blood_append warmup-append-blood 16 50 --threads
  for r in $(seq 1 "$ROUNDS"); do
    for spec in $APPENDS; do
      n=${spec%:*}; per=${spec#*:}
      rust_append "append-c$n-rust-r$r" "$n" "$per" threads
      blood_append "append-c$n-blood-r$r" "$n" "$per" --threads
      [ "$n" -ne 200 ] || blood_append "append-c$n-tasks-r$r" "$n" "$per"
      rust_traced "traced-c$n-rust-r$r" "$n" "$per"
      blood_append "traced-c$n-blood-r$r" "$n" "$per" --threads --traced
    done
    for spec in $PIPELINED; do
      n=${spec%:*}; per=${spec#*:}
      rust_append "pipe-c$n-rust-r$r" "$n" "$per" pipelined "$TASKS"
      blood_append "pipe-c$n-blood-r$r" "$n" "$per" "$TASKS" --pipelined
    done
  done
  # What `open_traced` costs, as pairs that change order every time, so that a drift in the machine's
  # load does not favour one arm.
  for i in $(seq 1 "$COST_PAIRS"); do
    if [ $((i % 2)) -eq 1 ]; then order="a b"; else order="b a"; fi
    for arm in $order; do
      if [ "$arm" = a ]; then extra=; else extra=--traced; fi
      blood_append "cost-traced-$arm-r$i" 200 "$COST_PER" --threads $extra
    done
  done
fi

# threads SIDE CALLERS: the most OS threads a run with a thread per caller had, sampled with ps.
threads() {
  local side=$1 callers=$2
  local out=$RAW/threads-c$callers-$side.log
  rm -rf "$DATA/append"
  mkdir -p "$DATA/append"
  if [ "$side" = rust ]; then
    "$BIN/rust-probe" append "$DATA/append/log" "$callers" 100 threads >"$out" 2>&1 &
  else
    "$BIN/blood-append" "$DATA/append/log" "$callers" 100 --threads >"$out" 2>&1 &
  fi
  local pid=$! most=0 now
  while kill -0 "$pid" 2>/dev/null; do
    # ps fails when the run ends between the check and here.
    now=$(($({ ps -M -p "$pid" 2>/dev/null || true; } | wc -l) - 1))
    [ "$now" -le "$most" ] || most=$now
    sleep 0.05
  done
  wait "$pid" || echo "failed" >>"$out"
  echo "max_threads=$most" >>"$out"
  echo "threads $side callers=$callers max_threads=$most"
  rm -rf "$DATA/append"
}
if [[ " $ONLY " == *" append "* ]]; then
  for n in 200 1000; do threads rust "$n"; threads blood "$n"; done
fi

if [[ " $ONLY " == *" read "* ]]; then
  echo "== reads"
  step fixture-read-large-build "$BIN/rust-readers_probe" build "$DATA/reads-large" "$READ_RECORDS" 1000
  step fixture-read-large-seal "$BIN/rust-readers_probe" seal "$DATA/reads-large"
  step fixture-read-small-build "$BIN/rust-probe" build-small "$DATA/reads-small" "$SMALL_RECORDS" "$SMALL_PER"
  for fx in large small; do
    F=$DATA/reads-$fx
    python3 -I "$HERE/frames.py" "$F" >"$RAW/fixture-read-$fx.frames" 2>&1 || true
    segments "$F" >"$RAW/fixture-read-$fx.before"
    step "warmup-read-$fx-rust" "$BIN/rust-probe" read "$F" scan 2 64
    step "warmup-read-$fx-blood" "$BIN/blood-read" "$F" scan 2 64 --owned
  done
  for r in $(seq 1 "$ROUNDS"); do
    for fx in large small; do
      F=$DATA/reads-$fx
      for p in scan random; do
        step "read-$fx-$p-rust-r$r" "$BIN/rust-probe" read "$F" "$p" "$READ_SECONDS" 64
        step "read-$fx-$p-owned-r$r" "$BIN/blood-read" "$F" "$p" "$READ_SECONDS" 64 --owned
        step "read-$fx-$p-batch-r$r" "$BIN/blood-read" "$F" "$p" "$READ_SECONDS" 64
      done
    done
  done
  for fx in large small; do
    segments "$DATA/reads-$fx" >"$RAW/fixture-read-$fx.after"
    du -sk "$DATA/reads-$fx" >"$RAW/fixture-read-$fx.du"
    rm -rf "$DATA/reads-$fx"
  done
fi

if [[ " $ONLY " == *" open "* ]]; then
  echo "== open"
  F=$DATA/open
  step fixture-open-build "$BIN/rust-sealed_probe" build "$F" keyed "$OPEN_SEGMENTS" "$ROLL" "$ACTIVE"
  segments "$F/log" >"$RAW/fixture-open.before"
  step warmup-open-rust "$BIN/rust-probe" open-writer "$F/log" 2
  step warmup-open-blood "$BIN/blood-open" "$F/log" 2
  for r in $(seq 1 "$ROUNDS"); do
    step "open-writer-rust-r$r" "$BIN/rust-probe" open-writer "$F/log" "$OPENS"
    step "open-writer-blood-r$r" "$BIN/blood-open" "$F/log" "$OPENS"
  done
  segments "$F/log" >"$RAW/fixture-open.after"
  du -sk "$F" >"$RAW/fixture-open.du"
  # A seal is permanent, so the sealed-reader open gets an APFS clone of the log.
  step fixture-open-clone cp -Rc "$F/log" "$DATA/open-sealed"
  step fixture-open-seal "$BIN/blood-open" "$DATA/open-sealed" 1 seal
  step warmup-reader-rust "$BIN/rust-probe" open-reader "$DATA/open-sealed" 2
  step warmup-reader-blood "$BIN/blood-open" "$DATA/open-sealed" 2 reader
  for r in $(seq 1 "$ROUNDS"); do
    step "open-reader-rust-r$r" "$BIN/rust-probe" open-reader "$DATA/open-sealed" "$OPENS"
    step "open-reader-blood-r$r" "$BIN/blood-open" "$DATA/open-sealed" "$OPENS" reader
  done
  rm -rf "$F" "$DATA/open-sealed"
fi

echo $(($(date +%s) - STARTED)) >"$RAW/seconds"
echo "run done in $(cat "$RAW/seconds") s; now: python3 -I $(dirname "$0")/report.py $W"
