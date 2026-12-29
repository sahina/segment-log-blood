<p align="center">
  <img src="assets/logo.svg" alt="segment-log in Blood" width="560">
</p>

# segment-log in Blood

This is a port of the core library of [segment-log](https://github.com/ironflowx/segment-log), an embedded append-only event log with group commit, from Rust to [Blood](https://github.com/anomalyco/blood) 0.0.25. It appends, reads, seals and recovers a log, and keeps per-stream revisions and idempotency keys. It writes the same on-disk format as the Rust library (version 4, and it reads version 3) and aims at the same durability guarantee. The server, the repair tool, `verify`, the stepping API, the storage simulator and Rust's fuzz targets are not ported.

## Context

The original [segment-log](https://github.com/ironflowx/segment-log) is an embedded, append-only event log in Rust. Many callers append records to many streams in one directory. One writer thread packs their submits into groups, and one flush makes a whole group durable before any caller gets an answer. Each stream keeps revisions, an idempotency key makes a retry safe after a crash, and a finished log can be sealed and read in place.

This repository began with one request: rewrite that library in Blood and make it 100 times faster. Three decisions followed.

- **The guarantee stays.** No answer goes out before its group's flush. On the Mac used here that flush takes about 5 ms, and it bounds every append. Appends cannot be 100 times faster without weakening the guarantee, and the port does not weaken it. [Performance](#performance-against-the-rust-library) gives the measured ratio for each workload: 1.05 to 1.43 on appends, 1.2 to 1.8 on reads, 1.2 to 6.2 on open and recovery.
- **The files stay.** The port writes format version 4 and reads version 3, so either library can open, extend and read a log that the other wrote.
- **The scope is the core library.** The parts named above are not ported.

The Rust repository's tests served as the specification. They pin down 322 behaviours. 306 have a Blood test here, and 12 concern Rust internals and do not apply. Four are not covered by the test suite: two need a child process that gets killed, which `crosscheck/kill.py` checks from outside the suite, one is the read window listed under [differences](#differences-from-the-rust-library), and one is Rust's memory accounting.

A referee program built on the original Rust library checks the port from outside. During the reviews of this port both libraries opened and read tens of thousands of damaged, killed and hand-built logs. They gave the same verdict, the same records and the same file bytes, apart from the differences listed below. Crash safety is tested on Blood's simulated disk, which can cut power between any two writes or flushes.

Blood is pre-alpha. Two of its features matter here. Its types track ownership, so the compiler refuses a program that forgets to close a log or drops a pending answer. Its standard library has the simulated disk and a deterministic scheduler, so a test can replay one exact interleaving of callers, writer and power cut.

## The guarantee

A successful answer to a submit means its records are durable. One writer thread per log packs waiting submits into a group, writes the group, flushes it once, and only then answers anyone in it. A `LOCK` file keeps a second writer out. On macOS the flush is `F_FULLFSYNC`.

The guarantee holds only if the storage does what the flush asks. One case differs from Rust: a volume that refuses `F_FULLFSYNC` gets a plain `fsync` from Blood's standard library, and the log still answers. See [Limits](#limits).

A submit whose answer is `Indeterminate`, or never arrived, may or may not be in the log. Give every record a key and you can send it again safely.

## Using it

A program is a package that depends on this one. In a Blood workspace, its `package.blood` has `deps: [Dep { name: "segment_log" }]`.

The examples compile together as one package. Words used below: a *stream* is a named sequence of records inside the log. A record's *offset* is its position in the whole log, and its *revision* is its position in its stream, both from 0. A *submit* is a batch of records that commits all or none.

### Open, append, close

```blood
namespace example

fn order_created() -> segment_log.Submit {
    segment_log.Submit {
        records: [segment_log.NewRecord {
            stream: std.bytes.of_str("order-42"),
            expected: .Empty,
            key: .Some(std.bytes.of_str("order-42/created")),
            payload: std.bytes.of_str("total=10"),
        }]
    }
}

pub fn main() needs { std.sys.Fs, std.sys.Clock, std.sys.Random, std.sys.Threads, std.sys.Stdio } fails { segment_log.OpenError, segment_log.AppendError, segment_log.CommitError, segment_log.ReadError } {
    let owner = segment_log.SegmentLog.open("order-log", segment_log.Options {})?
    defer owner.close()

    let done = owner.log.append(order_created())?.wait()?
    std.sys.Stdio.eprintln("offset ${done.records[0].offset}, deduplicated ${done.deduplicated}")

    for record in owner.log.read(0, 100)? {
        std.sys.Stdio.eprintln("${record.offset} at revision ${record.revision}")
    }
}
```

Run it twice: the second run sends the same key, appends nothing, and gets the first offset back.

`open` returns an owner. You must consume it with `close`, which answers everything queued and releases the lock. `open` creates the last component of the directory path, not its parents.

`append` returns at once with a `Pending`, which you must consume with `wait`, `try_wait` or `release` (`try_wait` hands it back if there is no answer yet). It never waits for room: a full queue or byte budget fails `Full`, and a later try can succeed.

### Expected revisions, keys and retries

`expected` is `.Empty` (the stream has no records) or `.At(r)` (its last revision is `r`). A mismatch fails `WrongRevision` and appends nothing.

```blood
namespace example

fn pay(log: segment_log.SegmentLog) needs { std.sys.Clock, std.sys.Stdio } fails { segment_log.AppendError } {
    let pending = log.append(segment_log.Submit {
        records: [segment_log.NewRecord {
            stream: std.bytes.of_str("order-42"),
            expected: .At(0),
            key: .Some(std.bytes.of_str("order-42/paid")),
            payload: std.bytes.of_str("paid=10"),
        }]
    })?
    match try pending.wait() {
        .Ok(done) => std.sys.Stdio.eprintln("revision ${done.records[0].revision}"),
        .Err(e) => std.sys.Stdio.eprintln("$e"),
    }
}
```

A key is unique across the whole log. A submit whose keys, streams and payloads all match earlier records appends nothing and returns their positions with `deduplicated: true`, whatever its expected revisions say. A key reused for other bytes fails `KeyConflict`. A submit that mixes matched records with new or unkeyed ones fails `PartialRetry`.

`Indeterminate` means the writer failed while the submit was in flight. Close the log, open it again, and send the same submit, with a key on every record.

### Many callers

Any number of tasks can borrow one handle. `wait` holds its task's thread until the answer comes. Forking needs a task pool: `provide { std.tasks.PoolTasks } { .. }`, with `let log: view segment_log.SegmentLog = owner.log` to borrow.

```blood
namespace example

fn pay_twice_at_once(log: view segment_log.SegmentLog) needs { std.sys.Clock, std.sys.Stdio, std.tasks.Tasks } {
    scope {
        let a = fork { try { pay(log)? } catch { e => std.sys.Stdio.eprintln("$e") } }
        let b = fork { try { pay(log)? } catch { e => std.sys.Stdio.eprintln("$e") } }
        std.tasks.Task.join_ok(move a)
        std.tasks.Task.join_ok(move b)
    }
}
```

A thread cannot borrow the handle, so it gets its own with `share`, which it must give back with `release`.

```blood
namespace example

fn append_on_a_thread(log: segment_log.SegmentLog) needs { std.sys.Fs, std.sys.Clock, std.sys.Threads } {
    let spawned = std.sys.Thread.spawn(log.share()) { move mine =>
        let kept = try { let _ = mine.append(order_created())?.wait()?; true } catch { _ => false }
        mine.release()
        kept
    }
    match move spawned {
        .Ok(thread) => { let _ = std.sys.Thread.join(move thread) },
        .Err(e) => {
            let std.sys.Thread.SpawnError { arg, error: _ } = move e
            arg.release()
        },
    }
}
```

To keep thousands of submits in flight without a waiting thread for each, send the answers to one inbox. `token` is yours and comes back with the answer. Check each `Completion.result`. Close the inbox when done.

```blood
namespace example

fn append_many(log: segment_log.SegmentLog) needs { std.sys.Clock } fails { segment_log.AppendError, std.tasks.Cancelled } {
    let inbox = segment_log.Completions.new()
    defer inbox.close()
    for token in 0..1000u64 {
        log.append_to(segment_log.Submit {
            records: [segment_log.NewRecord { stream: std.bytes.of_str("ticks"), expected: if token == 0 { .Empty } else { .At(token - 1) }, payload: std.bytes.of_str("tick") }]
        }, inbox, token)?
    }
    let done: Vec<segment_log.Completion> = []
    while inbox.in_flight() > 0 { let _ = inbox.wait(mut done)? }
}
```

### Reading

`read(from, max)` returns records that own their bytes, and `read_within` also takes a byte limit. `read_into` fills a `ReadBatch` that you reuse, and a record from it borrows the batch. A read returns only durable records. It is empty at and past `watermark()`, the offset just past the last durable record. `stream_head(stream)` gives a stream's last durable revision and offset.

```blood
namespace example

fn scan(log: segment_log.SegmentLog) -> u64 needs { std.sys.Fs } fails { segment_log.ReadError } {
    let batch = segment_log.ReadBatch.new()
    let from: u64 = 0
    let bytes: u64 = 0
    loop {
        log.read_into(from, 64, std.u64.MAX, mut batch)?
        if batch.is_empty() { break }
        for i in 0..batch.len() { bytes += batch.get(i).payload.len() }
        from += batch.len()
    }
    bytes
}
```

### Sealing

`seal` commits what is queued and ends appends for good. You still close the owner. A `LogReader` reads a sealed log in place: it takes no lock, changes no file, is used by one task at a time, and must be closed.

```blood
namespace example

fn seal_and_read(log: segment_log.SegmentLog, dir: str) -> u64 needs { std.sys.Fs, std.sys.Random } fails { segment_log.SealError, segment_log.OpenError, segment_log.ReadError } {
    log.seal()?
    let reader = segment_log.LogReader.open(dir)?
    defer reader.close()
    reader.read(0, 100)?.len()
}
```

### Poison

The first failed write or flush stops the writer, and nothing is retried. A submit answered `Poisoned` wrote nothing, and one answered `Indeterminate` may or may not be durable. A damaged key index found during a lookup stops the writer too. Reads keep working and `poison_cause()` says what happened. After a failed write or flush, close the owner and open the log again. Reopening does not repair a damaged key index.

## Differences from the Rust library

API:

- `close` is explicit, and the compiler refuses a program that drops the owner without it. Rust closes on `Drop`.
- `close` ends the log for every remaining handle. Rust's log ends with its last handle.
- A `Pending`, a shared handle, a `Completions` inbox and a `LogReader` must each be consumed. The compiler enforces this too.
- After `close`, a remaining handle's `append` fails `Sealed`, and `seal` and reads fail `Closed`. On a poisoned log `append` and `seal` fail `Poisoned`.
- `SealError.Closed` and `ReadError.Closed` are new cases. A `LogReader` is used by one task at a time.
- `PoisonCause` has no `Panicked`: a trap in the writer ends the process. An unnamed OS error code is inside `IoKind.Other`.
- Offsets and revisions are plain `u64`, and errors are Blood `fails` rows rather than `Result` returns.
- A negative `linger` is `InvalidOptions`. Blood's `Duration` is signed.
- The inbox (`Completions`, `append_to`), the reused `ReadBatch` and `SegmentLog.scoped` (the writer runs as tasks, for tests) are additions. `Completions.wait` fails `Cancelled` when its task is cancelled.

Behaviour:

- Admission charges each submit 512 bytes, plus 160 per record, plus its stream, key and payload bytes. Rust charges its struct sizes and vector capacities, so `Full` and `TooLarge` start at different points.
- The writer wakes every blocked caller itself. Rust has woken callers wake others, so timing under many callers differs.
- On a volume that refuses `F_FULLFSYNC`, this port acknowledges after a plain `fsync`. Rust reports an error.
- A version 3 segment that holds a close frame (a mark that a clean close leaves) is refused by reads. Rust reads it. No writer produces such a segment.

Files changed under an open log, which no correct writer does:

- Reads keep a window of loaded, checked file bytes between calls, so damage that appears under loaded bytes is noticed later than in Rust. A refusal is always checked once more against the file before it is reported.
- Near the place where a file was cut short under an open log, the two can answer differently: each returns some healthy records that the other refuses.
- Damaged headers or close frames can make the two refuse different healthy records. In the last segment of a sealed log, reads stop at a damaged close frame where Rust reads on.
- A group overwritten with a valid checksum and a larger record count is refused when it runs past its segment or into the next group's offsets. If the frame after it is damaged or missing too, its extra records can still be returned. Rust refuses it in every case.

## Limits

- Only macOS on Apple silicon, on APFS, was run. No Linux build was tested.
- On a volume that refuses the full flush, Blood's stable flush falls back to plain `fsync` without saying so. On Linux it is plain `fsync`, according to the standard library's source.
- No real power cut was tested. Power loss is tested on Blood's simulated disk, so those results rest on that model.
- Blood is pre-alpha, and it makes no backward-compatibility promise before 1.0.

## Checking it

With `blood` on your `PATH` (the installer puts it in `~/.blood/bin`):

```sh
blood check && blood test
```

The full test run is slow. One run on a busy Apple M1 Max took about 12 minutes.

[crosscheck/README.md](crosscheck/README.md) describes a referee built on the original Rust library (`cargo build --release` in `crosscheck/rust`). It dumps and verifies logs this port writes, and writes logs for the port to read. `crosscheck/kill.py` kills a writer at random moments, reopens the log, and checks every answer it had given. It needs the referee. Killing a process keeps the page cache, so it cannot find a missing flush.

## Performance against the Rust library

The comparison is with segment-log 0.4.0 at commit 907d0ac, built in release mode. `bench/compare` runs the same workloads on both libraries, on one machine and one volume. Both sides write the same record bytes and flush with `F_FULLFSYNC`. Rust builds the read and open fixtures once, and both libraries then measure on the same files.

The figures come from one `full` run on 2026-12-29: Apple M1 Max with 8 performance and 2 efficiency cores, 64 GiB, macOS 27.2, APFS on the internal SSD, Rust 1.100.1, Blood 0.0.25. Each figure is the median of three rounds that alternate Rust and Blood. The machine was not quiet. The 1-minute load was between 3 and 57, and above 4 before 125 of the 143 runs, so read the ratios as approximate.

### Appends

256-byte payloads with keys, one record per submit, one stream per caller, 1 ms linger, default options. Each caller waits for its answer before it sends the next submit. Threads are OS threads that each block on their answer. Pipelined callers share 4 threads in Rust and 4 tasks in Blood, which submit for all their callers and then collect the answers.

| Callers | Rust records/s | Blood records/s | Blood / Rust | Rust ack p50, p99 ms | Blood ack p50, p99 ms | Rust submits per flush | Blood submits per flush |
|---|---|---|---|---|---|---|---|
| 1 thread | 144 | 152 | 1.06 | 7.01, 12.3 | 6.20, 11.8 | 1.0 | 1.0 |
| 4 threads | 570 | 599 | 1.05 | 6.99, 12.9 | 6.33, 12.1 | 4.0 | 4.0 |
| 16 threads | 1,998 | 2,348 | 1.18 | 7.17, 15.4 | 6.35, 12.5 | 12.4 | 15.9 |
| 200 threads | 17,517 | 20,261 | 1.16 | 11.3, 18.4 | 9.92, 18.3 | 104 | 130 |
| 1,000 threads | 79,124 | 113,097 | 1.43 | 12.5, 19.6 | 8.79, 15.5 | 501 | 998 |
| 1,000 pipelined | 87,852 | 96,504 | 1.10 | 11.0, 21.3 | 9.21, 20.7 | 670 | 693 |
| 10,000 pipelined | 263,180 | 314,198 | 1.19 | 22.4, 37.1 | 19.8, 32.8 | 3,306 | 3,300 |

Submits per flush is the mean, counted from the frames on disk.

Both sides flush in about 5 ms. Separate instrumented runs gave a p50 of 4.9 to 5.3 ms in Rust and 4.8 to 5.0 ms in Blood. With the 1 ms linger, that caps one caller at about 150 records/s in either library, which is why the first rows are close to 1.

The rest of the difference is how many submits share a flush. Rust's writer wakes four callers and lets them wake the others. With 1,000 threads its callers settle into two cohorts, and each round costs two flushes. This port's writer wakes every caller itself. Nearly all of them have sent their next submit before the writer cuts the next group, so each round costs one flush. A copy of the Rust library changed to wake all callers itself matched this port, with a ratio of 1.01 and a range of 0.84 to 1.03. This holds for callers that wait for their answers. Arrivals that do not wait were not measured, and Rust's relay may do better there.

The 1,000-caller pipelined row is a tie. Its ranges overlap: 77,280 to 88,484 for Rust and 72,160 to 102,635 for Blood. At 10,000 callers both sides retry millions of times on a full queue, which holds 4,096 submits by default.

### Reads

One reader on a sealed log, 64 records per call, 10 s per run, warm page cache. The large fixture has 10,000,000 records in frames of 512 to 3,584 records. The small one has 200,000 records in frames of 4. Rust returns records that own their bytes, so the ratio uses this port's owned reads. The reused `ReadBatch` has no Rust counterpart and stands beside them.

| Fixture and pattern | Rust owned, records/s | Blood owned, records/s | Blood / Rust | Blood reused batch, records/s |
|---|---|---|---|---|
| Large frames, scan | 6.94 million | 10.72 million | 1.54 | 19.71 million |
| Large frames, random | 413,000 | 504,000 | 1.22 | 494,000 |
| Small frames, scan | 5.35 million | 9.43 million | 1.76 | 16.56 million |
| Small frames, random | 5.41 million | 6.83 million | 1.26 | 10.18 million |

The port checks each frame with a CRC-32C built on carry-less multiplication. On this Mac it runs at about 20 GB/s, against 5 GB/s for the table version in Blood's standard library. It also walks each frame once and copies each record once. Before those changes its random reads on large frames ran at half of Rust's rate. A random read of a large frame is mostly one file read and one checksum of about 600 KB, so that row gains least. Writes still use the standard library's CRC, so the two implementations check each other.

### Open and recovery

The harness opens one Rust-built log of 100 sealed keyed segments of 64 MiB and a 4 MiB active one, 10 opens per run, warm cache. Only `open` is timed.

| Open | Rust p50 ms | Blood p50 ms | Rust / Blood |
|---|---|---|---|
| Writer open, 100 segments | 30.8 | 17.4 | 1.8 |
| Sealed-reader open, 100 segments | 17.2 | 6.50 | 2.6 |

The cases below come from the script that drove the optimization work, not from `bench/compare`. They are the p50 of opens that alternate Rust and Blood on Rust-built fixtures, at a load of 11 to 15.

| Fixture | Rust p50 ms | Blood p50 ms | Rust / Blood |
|---|---|---|---|
| Writer open, 4 sealed segments | 15.2 | 12.5 | 1.2 |
| Large unsealed newest segment, scanned on open | 65.5 | 30.5 | 2.1 |
| Sealed-reader open, 4 segments | 4.7 | 1.8 | 2.6 |
| 64 MiB torn tail of random bytes | 153 | 39 | 3.9 |
| 64 MiB torn tail of zeros | 150 | 40 | 3.8 |
| 64 MiB torn tail of old records | 246 | 40 | 6.2 |
| Format 3 log | 103 | 73 | 1.4 |

During an open the port reads segments on up to eight threads, and it searches a torn tail with SIMD. Every verdict, every written byte and the order of writes and flushes are the same as before those changes.

### What these figures do not show

- A quiet machine. A rerun on an idle machine may move any ratio.
- Another machine, Linux, or a disk with a different flush cost. A cheaper flush raises every append row on both sides and gives the CPU work per record more weight.
- Callers that do not wait for their answers, more than one reader, or a cold page cache.

### Run it yourself

[bench/compare/README.md](bench/compare/README.md) has the definitions of every measure and the remaining differences between the two sides.

```sh
bench/compare/setup.sh WORKDIR
bench/compare/run.sh WORKDIR full
python3 -I bench/compare/report.py WORKDIR
```

`WORKDIR` must be outside the repository. `setup.sh` clones the Rust library at the pinned commit and builds both sides. The run takes about 30 minutes and 10 GiB, and `WORKDIR/report.md` then holds the tables, the load before each run and the exact commands.

## Layout

| Path | Holds |
|---|---|
| `api.blood` | public API: types, errors, options |
| `log.blood`, `reader.blood` | public API: the handle, `Pending`, `Completions`, `LogReader` |
| `engine/` | internals: writer, sealer, recovery, reads, keys, with the tests of single files beside them |
| `codec/` | internals: the on-disk format, with the tests of single files beside them |
| `tests/` | scenario tests |
| `testdata/` | fixture logs |
| `bench/` | benchmarks and the Rust comparison |
| `crosscheck/` | the Rust referee, Blood tools for it, the kill check |
| `assets/` | the logo |
