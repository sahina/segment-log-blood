# Rust against Blood speed comparison

Runs the same workloads on the Rust `segment-log` (commit 907d0ac) and on this Blood port, on one
machine, alternating Rust and Blood.

## Run

```
./setup.sh WORKDIR [BLOOD_SRC]     # clone and build Rust and the probe, build the Blood benchmarks
./run.sh WORKDIR quick             # check that the harness works; numbers are not usable
./run.sh WORKDIR full              # the comparison
python3 -I report.py WORKDIR       # writes WORKDIR/report.md
```

- WORKDIR must be outside the repository. Use one on the volume you want to measure.
- BLOOD_SRC defaults to this repository. It is copied to `WORKDIR/blood-src` before the build, so
  later edits do not change the binaries. Run `setup.sh` again to pick them up.
- `SEGMENT_LOG_RUST_SRC=/path/to/segment-log` clones from a local repository instead of GitHub.
- `ROUNDS=N` changes the rounds of `full` (default 3). `ONLY="append read open"` picks measurements;
  the report then has only those.
- The Rust probe (`rust/`) fetches the pinned commit from GitHub, or takes it from cargo's cache.
- Needs macOS, `cargo` with the pinned toolchain available, `blood` in `~/.blood/bin`, `python3`,
  `rsync`, and an APFS volume (the sealed-reader open clones the fixture with `cp -c`).

## Time and disk

| | time | free disk |
|---|---|---|
| `quick` | 3 to 7 minutes after setup, more on a loaded machine | under 1 GiB used; `run.sh` asks for 4 GiB |
| `full` | about 30 minutes after setup (one run on a loaded Apple M1 Max) | about 8 GiB at peak; `run.sh` asks for 10 GiB |

`setup.sh` leaves about 100 MiB. The read fixture (about 3 GiB) is deleted before the open fixture
(about 7 GiB) is built. All data under `WORKDIR/data` is deleted when `run.sh` ends.

Run `full` on a quiet machine: no builds, tests or indexing.

## What is measured

The same definitions on both sides:

- **Ack time:** from just before the first `append` (`append_to`) of a built submit to the moment the
  caller has its answer. A retry after a full queue (`sched_yield`, then build the submit again) is
  inside.
- **Percentiles:** nearest rank, the value at index ceil(n·p/100) − 1 of all samples of a run.
- **Rate:** records divided by the time from the start to the last answer (appends), or from the first
  call to the end of the last (reads). The appends' start is taken when every caller thread or task is
  ready, just before they are released.
- **Reads:** one reader, batch 64. Each record's offset and payload length are checked, outside the
  call time.
- **Group size:** records in each group frame on disk, counted after the run by `frames.py` (one record
  per submit). **Flush time:** only from separate instrumented runs.

| row | Rust | Blood |
|---|---|---|
| threads | `rust/` probe `threads`, one OS thread per caller | `append.blood --threads`, the same; each thread has its own handle (`SegmentLog.share`) |
| pipelined | probe, 4 threads in lockstep rounds | `append.blood --pipelined`, 4 tasks in lockstep rounds |
| tasks (extra) | probe `threads` | `append.blood`, one pool task per caller |
| instrumented | the repo's evidence test | `--threads --traced` |
| cost of tracing | none | 200 callers, alternated pairs: `--traced` off and on |
| reads | probe `read` | `read.blood --owned`, and without it (no Rust counterpart) |
| open | probe `open-writer`, `open-reader` | `open.blood`, and `open.blood DIR RUNS reader` |

## Read the report

- `report.md` starts with the conditions, then the tables: Rust median (range), Blood median (range),
  and B/R, which is Blood divided by Rust. Above 1 is better for records/s and worse for times.
- `load` is the range of the 1-minute load average before the runs of that row. ⚠ marks a load above 4.
  It includes the harness's own previous run.
- "How the two sides still differ" lists every known difference. Read it before quoting any ratio.
- A failed run is listed under "Failures" and its cell shows "no result".

The probe can also put a mutex around `append` (`rust-probe append DIR CALLERS ROUNDS threads-lock`).
`run.sh` does not use it, and no row compares it.

## Raw files

`WORKDIR/raw/run/` has `<tag>.cmd`, `.log`, `.load` and `.rc` for every command, warm-ups and fixture
builds included, and `.frames` for the group sizes. A new run renames the old directory to `run.<date>`. `WORKDIR/raw/setup/` has the
build logs and binary hashes.
