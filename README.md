# segment-log in Blood

This is a port of the core library of [segment-log](https://github.com/ironflowx/segment-log), an embedded append-only event log with group commit, from Rust to [Blood](https://github.com/anomalyco/blood) 0.0.25. It appends, reads, seals and recovers a log, and keeps per-stream revisions and idempotency keys. It writes the same on-disk format as the Rust library (version 4, and it reads version 3) and aims at the same durability guarantee. The server, the repair tool, `verify`, the stepping API, the storage simulator and Rust's fuzz targets are not ported.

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

## Speed

[bench/compare/README.md](bench/compare/README.md) runs the same workloads on the Rust library and on this port, on one machine:

```sh
bench/compare/setup.sh WORKDIR
bench/compare/run.sh WORKDIR full
python3 -I bench/compare/report.py WORKDIR
```

`WORKDIR` must be outside the repository. Run it on a quiet machine.

One `full` run, 2026-12-29: Apple M1 Max, macOS 27.2, APFS, Rust 1.100.1 at commit 907d0ac, Blood 0.0.25. Each figure is the median of three rounds that alternate Rust and Blood. The machine was not quiet (1-minute load between 3 and 57, above 4 before most runs), so read the ratios as approximate.

| Measurement | Rust | Blood | Blood / Rust |
|---|---|---|---|
| Appends, 1 thread, records/s | 144 | 152 | 1.06 |
| Appends, 4 threads, records/s | 570 | 599 | 1.05 |
| Appends, 16 threads, records/s | 1,998 | 2,348 | 1.18 |
| Appends, 200 threads, records/s | 17,517 | 20,261 | 1.16 |
| Appends, 1,000 threads, records/s | 79,124 | 113,097 | 1.43 |
| Appends, 1,000 callers pipelined through 4 threads or tasks, records/s | 87,852 | 96,504 | 1.10 |
| Appends, 10,000 callers pipelined, records/s | 263,180 | 314,198 | 1.19 |
| Sealed scan, owned records, large frames, records/s | 6.94 million | 10.72 million | 1.54 |
| Sealed random reads, owned records, large frames, records/s | 413,000 | 504,000 | 1.22 |
| Sealed scan, owned records, small frames, records/s | 5.35 million | 9.43 million | 1.76 |
| Sealed random reads, owned records, small frames, records/s | 5.41 million | 6.83 million | 1.26 |
| Writer open, 100 sealed segments, p50 ms | 30.8 | 17.4 | 0.57 |
| Sealed-reader open, 100 segments, p50 ms | 17.2 | 6.50 | 0.38 |

Appends use 256-byte payloads with keys, one record per submit, and each caller waits for its answer before it sends the next. Both sides wait for the same flush (p50 about 5 ms), which bounds every append row. The lead at 1,000 threads comes from how callers are woken: Rust's two cohorts cost two flushes per round where this port needs one. Reads use one reader and 64 records per call; large frames hold about 2,300 records and small frames 4.

The reused `ReadBatch` has no Rust counterpart. It reads 19.7 million records/s (large scan), 494,000 (large random), 16.6 million (small scan) and 10.2 million (small random).

## Layout

| Path | Holds |
|---|---|
| `api.blood` | public types, errors, options |
| `log.blood`, `reader.blood` | the handle, `Pending`, `Completions`, `LogReader` |
| `engine/` | writer, sealer, recovery, reads, keys |
| `codec/` | the on-disk format |
| `*_tests.blood`, `testdata/` | tests and fixture logs |
| `bench/` | benchmarks and the Rust comparison |
| `crosscheck/` | the Rust referee, Blood tools for it, the kill check |
