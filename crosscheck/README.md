# crosscheck: the referee for ports of segment-log

`rust/` is `segment-log-crosscheck`, a command-line tool on the **original** Rust library
[segment-log](https://github.com/ironflowx/segment-log), pinned to commit
`907d0ac84686ceabce20443b82030f94aa82cfa7` (on-disk format version 4). It reads and verifies the
logs a port writes, and writes logs with known content for a port to read.

## Build and test

Run cargo from inside `crosscheck/rust/`, so that rustup uses its `rust-toolchain.toml`. The first
build fetches the library from GitHub.

```sh
cd crosscheck/rust
cargo build --release      # target/release/segment-log-crosscheck
cargo test
```

## Kill check

```sh
crosscheck/kill.py               # 60 kills, well under 2 minutes with the referee built
crosscheck/kill.py 2000          # longer
crosscheck/kill.py 60 --seed 1 --referee PATH
```

It builds `blood/killed.blood` and `blood/dump.blood` with `blood` (from `PATH`, else
`~/.blood/bin`) and needs the referee, built as above. `killed` runs six callers, each with its own
stream, keys of its own and submits of 1 to 3 records, and prints each answer as it gets it. The
script kills it with SIGKILL at random moments, some during the open, with several roll sizes, on a
new log every 12 kills. After each kill:

- Blood opens the log, `verify` finds nothing, and the referee's dump of the recovered log and
  Blood's own dump equal the referee's recovery of the files as the kill left them.
- Every answered batch is in the log at its offsets and revisions, with its keys and payloads.
- A batch without an answer is absent, or there whole.
- The next writer sends it again: `deduplicated` at the same offsets if it was there, else appended.

Exit 1 with `FAILED: ...` otherwise, and the log is kept. The kills differ from run to run even with
the same `--seed`, which fixes the delays and roll sizes only. SIGKILL keeps the page cache, so this
check cannot find a missing flush. The power cuts of the simulated disk in the package's tests do.

## Subcommands

Numbers are unsigned decimals. An error prints `error: …` to stderr and exits 2.

### dump

```sh
segment-log-crosscheck dump DIR [--digest]
```

Prints the whole log in the [dump format](#dump-format). It never writes to DIR. A sealed log is
read in place with `LogReader`. For an unsealed log, the `*.seg` files are copied to a temporary
directory, and the copy is opened with `SegmentLog::open`. So the dump of an unsealed log shows it
**after recovery**: a torn tail is dropped, and a missing closing run is rebuilt, without a word. So
an unsealed log passes only if both `dump` and `verify` pass. Do not dump a log while something
writes it.

`--digest` prints each payload's CRC-32C in place of its hex, for large logs.

Exit 0, or 2 on any error (damage, a missing directory, a directory with no segment).

### verify

```sh
segment-log-crosscheck verify DIR
```

Runs the library's `repair::verify` and prints, in this order:

```text
segment <base> version <version|-> sealed <true|false|-> bytes <file length>   # each file, oldest first
finding <A|B|C|D|E|F|torn-tail> segment <base> position <byte> <message>       # each finding
frame segment <base> position <byte> kind <kind> epoch <n> base-offset <n> count <n> valid <bool>
findings <count> damaged <bool>
```

`frame` lines are the frames the library reports around damage. `damaged` is false when the only
findings are `torn-tail`, a state that open recovers on its own. `sealed` is true for a segment that
ends in a complete closing run, so the older segments of an unsealed log show true.

Exit 0 with no findings, 1 with any finding (`torn-tail` included), 2 if the check cannot run (locked,
missing, or no segment file).

`verify` changes no segment, but it takes the log's lock, and so **creates an empty `LOCK` file** in
DIR if there is none. It therefore needs a writable directory. `repair` is hidden from the library's
docs and is not part of its API promise; the pinned commit fixes its behavior.

### write

```sh
segment-log-crosscheck write /tmp/log --seed 7 --records 1000 --streams 5 --payload-len 100 \
  --keyed --per-submit 10 --roll-bytes 4096 --seal
```

Writes the [workload](#workload) to a new log. DIR must be empty or absent; its parent must exist.
`--roll-bytes` sets the segment roll size (default 64 MiB). `--seal` seals the log. Without it, the
log is closed cleanly and stays unsealed. All other options are the library's defaults, so one
submit must fit in a 1 MiB group. Each commit is checked against the offsets and revisions the
workload gives. It prints nothing.

#### Continuing a log: `--from-record N0`

```sh
segment-log-crosscheck write /tmp/half --seed 7 --records 1000 --streams 5 --payload-len 100 \
  --keyed --per-submit 10 --roll-bytes 4096
segment-log-crosscheck write /tmp/half --seed 7 --records 2000 --streams 5 --payload-len 100 \
  --keyed --per-submit 10 --roll-bytes 4096 --from-record 1000
```

The second command appends only records N0 to N-1 of the workload of N records
([rule](#starting-at-record-n0)), so `/tmp/half` then holds the whole workload of 2000. It also prints
nothing. DIR must be an existing **unsealed** log (so the first half is written without `--seal`)
that holds exactly records 0 to N0-1, written by either implementation. The library opens it as a
writer, which recovers it. `--roll-bytes` applies from this open on, and `--seal` seals at the end.

It exits 2 if DIR has no segment file or is sealed, if the watermark is not N0, if N0 is larger than
N, or if N0 is not a multiple of `--per-submit`. Only the watermark is checked, not the records
already there, so follow with `dump` and `expect`. A wrong watermark is found after the writer has
opened, so the refused log has been recovered. `--from-record 0` differs from no `--from-record`:
it needs an existing log with no records.

### expect

```sh
segment-log-crosscheck expect --seed 0 --records 4 --streams 2 --payload-len 10 --keyed
```

Prints, without touching a disk, the dump that the workload must produce. It takes the same
workload options as `write`, plus `--digest`. With `--from-record N0` (same bounds as for `write`)
it prints only the records from N0 on; the `watermark` and `head` lines stay those of all N records.
For example, adding `--from-record 3` to the command above leaves out the `record 0`, `record 1` and
`record 2` lines. The command above prints:

```text
watermark 4
record 0 0 73747265616d2d31 6b65792d30 10 f465b9a16a9e786e4f45
record 1 0 73747265616d2d30 6b65792d31 10 9b74a8516a89391beaa2
record 2 1 73747265616d2d31 6b65792d32 10 3cab16c93a1384c5c38a
record 3 1 73747265616d2d30 6b65792d33 10 093db13cddec7e65f6de
head 73747265616d2d30 1 3
head 73747265616d2d31 1 2
```

To check a log that a port wrote: `diff <(… dump DIR) <(… expect <the same parameters>)` and
`… verify DIR`.

### retry

```sh
cp -R /tmp/half /tmp/half-copy    # an unsealed log with 2000 records
segment-log-crosscheck retry /tmp/half-copy --seed 7 --records 2000 --streams 5 --payload-len 100 \
  --keyed --per-submit 10
```

Checks the idempotency keys of a log that holds a keyed workload. **It writes to DIR** (opening a
writer recovers the log), so **pass a copy**. DIR must be an existing unsealed log. `--keyed` is
required. Without `--records`, N is the log's watermark, so a log that lost its last records still passes; give
`--records` when N is known.

First it sends every submit of the workload again, unchanged. Each must come back `deduplicated`,
with the original offsets and revisions, and the watermark must not move. Then it sends two submits
that must be refused: record 0 with its key and another payload (`KeyConflict`), and record 0 together
with a new keyed record (`PartialRetry`). On success it prints:

```text
retried 200 deduplicated 200 watermark 2000
key-conflict KeyConflict { index: 0 }
partial-retry PartialRetry
```

It stops at the first answer that differs, prints a line that starts with `mismatch` with what was
expected (and, for the refusals, the answer on the line before), and exits 1. A watermark other than
N is such a mismatch, found before anything is sent. Exit 2 means the check could not run: no
segment file, a sealed or locked log, no record, or a writer failure. `--seal-after` seals the log,
only after every check passed. `--per-submit` need not match how the log was written, because the
library ignores the original grouping of a retry.

## Dump format

ASCII, one item per line, every line ended by `\n`, fields separated by one space.

1. `watermark <u64>`: the offset just past the last record.
2. For each record in offset order:
   `record <offset> <revision> <stream> <key> <payload length> <payload>`
3. For each stream that has a record, sorted by the stream's bytes (unsigned, a prefix first):
   `head <stream> <revision> <offset>`: the library's `stream_head`, its last revision and the offset
   of that record.

`<stream>`, `<key>` and `<payload>` are the bytes in lowercase hex, two digits each. `-` stands for
no key, or for an empty payload. With `--digest`, `<payload>` is instead the CRC-32C of the payload
as exactly 8 lowercase hex digits (an empty payload gives `00000000`).

CRC-32C is the Castagnoli CRC: reflected polynomial `0x82f63b78`, initial value and final XOR
`0xffffffff`. Check value: `123456789` gives `e3069283`.

## Workload

Parameters: `seed` S, `records` N, `streams` K (at least 1), `payload-len` L, `keyed`, and
`per-submit` M (at least 1, default 1).

**Generator**: splitmix64, one instance, its state starting at S. All arithmetic is modulo 2^64 and
`>>` is a logical shift.

```text
next():
    state = state + 0x9e3779b97f4a7c15
    z = state
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9
    z = (z ^ (z >> 27)) * 0x94d049bb133111eb
    return z ^ (z >> 31)
```

For S = 0 the first outputs are `e220a8397b1dcdaf`, `6e789e6aa1b965f4`, `06c45d188009454f`.

**Records**: for i = 0, 1, …, N-1, draw in exactly this order, and draw nothing else:

1. **Stream**: one `next()`. The stream index is that value modulo K (unsigned), and the stream id
   is the ASCII bytes `stream-<index in decimal>`.
2. **Payload**: `ceil(L / 8)` calls of `next()`. Append each value's 8 bytes, least significant
   first, and keep the first L bytes. The rest of the last value is discarded. L = 0 draws nothing.

The **key** is the ASCII bytes `key-<i in decimal>` when keyed, else none. It draws nothing.

**Expected revision**: `Empty` for the first record of a stream, else `At(r)`, where r is the
revision of the stream's previous record, including one earlier in the same submit. So record i has
offset i, and its revision is the number of earlier records in its stream.

**Submits**: consecutive runs of M records (the last one may be shorter). Append one submit and wait
for its commit before the next. M changes no draw and no dump line, only how the log groups records.

### Starting at record N0

`--from-record N0` starts the same workload at record N0, a multiple of M with 0 <= N0 <= N. S, K, L
and `keyed` must be those used for the records below N0. To rebuild the state, replay records
0, 1, …, N0-1 from a generator that starts at S, without appending them:

- Each replayed record draws exactly as above: one `next()` for its stream, then `ceil(L / 8)` calls
  for its payload. So before record N0 the generator's state is
  `S + N0 * (1 + ceil(L / 8)) * 0x9e3779b97f4a7c15` (mod 2^64).
- Each replayed record moves its stream's revision: the first record of a stream gets 0, each later
  one the previous revision plus 1. So the expected revision of the first record from N0 on for a
  stream is `At(c - 1)`, where c > 0 is the number of records below N0 in that stream, and `Empty`
  if c is 0.

Record i keeps its number: its offset is i and its key is `key-<i>`. The submits are those of the
whole run, so the first one from N0 holds records N0 to min(N0 + M, N) - 1.
