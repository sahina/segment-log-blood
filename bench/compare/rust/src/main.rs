//! The Rust side of the comparison, through the library's public API only. Each command does the
//! same work, with the same definitions, as the Blood benchmark named beside it.
//!
//!     probe append DIR CALLERS ROUNDS threads            (bench/append.blood --threads)
//!     probe append DIR CALLERS ROUNDS threads-lock       (the same with a mutex around append; compared with nothing)
//!     probe append DIR CALLERS ROUNDS pipelined THREADS  (bench/append.blood --pipelined)
//!     probe open-writer DIR RUNS                         (bench/open.blood)
//!     probe open-reader DIR RUNS                         (bench/open.blood, sealed log)
//!     probe read DIR scan|random SECONDS BATCH           (bench/read.blood --owned)
//!     probe build-small DIR RECORDS PER_GROUP            (a read fixture with small frames; sealed)

use segment_log_core::*;
use std::{
    path::Path,
    sync::{Barrier, Mutex},
    thread,
    time::Instant,
};

const PAYLOAD: usize = 256;
const STACK: usize = 2 << 20;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let number = |s: &str| s.parse::<u64>().expect("a number");
    match args[..] {
        ["append", dir, callers, rounds, "threads"] => {
            append(Path::new(dir), number(callers), number(rounds), None, false)
        }
        ["append", dir, callers, rounds, "threads-lock"] => {
            append(Path::new(dir), number(callers), number(rounds), None, true)
        }
        ["append", dir, callers, rounds, "pipelined", threads] => append(
            Path::new(dir),
            number(callers),
            number(rounds),
            Some(number(threads)),
            false,
        ),
        ["open-writer", dir, runs] => open_writer(Path::new(dir), number(runs) as usize),
        ["open-reader", dir, runs] => open_reader(Path::new(dir), number(runs) as usize),
        ["read", dir, pattern @ ("scan" | "random"), seconds, batch] => read(
            Path::new(dir),
            pattern == "random",
            number(seconds),
            number(batch),
        ),
        ["build-small", dir, records, per_group] => {
            build_small(Path::new(dir), number(records), number(per_group))
        }
        _ => {
            eprintln!("usage: see the top of src/main.rs");
            std::process::exit(2)
        }
    }
}

/// Nearest rank: the smallest value that at least `percent` of them do not pass.
fn at(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

// Appends

/// The bytes of bench/append.blood's `submit`.
fn submit(caller: u64, round: u64) -> Submit {
    let mut key = caller.to_le_bytes().to_vec();
    key.extend_from_slice(&round.to_le_bytes());
    let mut payload = vec![0x5a; PAYLOAD];
    payload[..16].copy_from_slice(&key);
    Submit {
        records: vec![NewRecord {
            stream: caller.to_le_bytes().to_vec(),
            expected: if round == 0 {
                ExpectedRevision::Empty
            } else {
                ExpectedRevision::At(round - 1)
            },
            key: Some(key),
            payload,
        }],
    }
}

#[derive(Default)]
struct Took {
    ack_ns: Vec<u64>,
    /// When it got its last answer.
    last: Option<Instant>,
    full: u64,
    wrong: u64,
}

impl Took {
    fn add(&mut self, one: Took) {
        self.ack_ns.extend(one.ack_ns);
        self.last = self.last.max(one.last);
        self.full += one.full;
        self.wrong += one.wrong;
    }

    /// With `lock`, `append` runs under it. The submit is built outside.
    fn send(&mut self, log: &SegmentLog, lock: Option<&Mutex<()>>, caller: u64, round: u64) -> (Instant, Pending) {
        let mut next = submit(caller, round);
        let began = Instant::now();
        loop {
            let answer = {
                let _held = lock.map(|l| l.lock().expect("lock"));
                log.append(next)
            };
            match answer {
                Ok(pending) => return (began, pending),
                Err(AppendError::Full) => {
                    self.full += 1;
                    thread::yield_now();
                    next = submit(caller, round);
                }
                Err(error) => panic!("append: {error:?}"),
            }
        }
    }

    fn receive(&mut self, began: Instant, pending: Pending, round: u64) {
        let done = pending.wait().expect("commit");
        let now = Instant::now();
        self.ack_ns.push((now - began).as_nanos() as u64);
        self.last = Some(now);
        let good = !done.deduplicated && done.records.len() == 1 && done.records[0].revision == round;
        self.wrong += u64::from(!good);
    }
}

/// `shared` is `None` for one thread per caller, else the number of threads that share the callers.
fn append(dir: &Path, callers: u64, rounds: u64, shared: Option<u64>, locked: bool) {
    assert!(callers > 0 && rounds > 0);
    assert!(!dir.exists(), "append needs a new directory");
    let log = SegmentLog::open(dir, Options::default()).expect("open");
    let threads = shared.unwrap_or(callers);
    let mutex = Mutex::new(());
    let lock = locked.then_some(&mutex);
    let ready = Barrier::new(threads as usize + 1);
    let go = Barrier::new(threads as usize + 1);
    let (began, took) = thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (log, ready, go) = (&log, &ready, &go);
                thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(scope, move || {
                        let first = callers * t / threads;
                        let count = callers * (t + 1) / threads - first;
                        let mut took = Took::default();
                        took.ack_ns.reserve((count * rounds) as usize);
                        let mut sent = Vec::with_capacity(count as usize);
                        ready.wait();
                        go.wait();
                        for round in 0..rounds {
                            if shared.is_none() {
                                let (began, pending) = took.send(log, lock, first, round);
                                took.receive(began, pending, round);
                                continue;
                            }
                            for caller in first..first + count {
                                sent.push(took.send(log, lock, caller, round));
                            }
                            for (began, pending) in sent.drain(..) {
                                took.receive(began, pending, round);
                            }
                        }
                        took
                    })
                    .expect("spawn a caller thread")
            })
            .collect();
        ready.wait();
        let began = Instant::now();
        go.wait();
        let mut all = Took::default();
        for handle in handles {
            all.add(handle.join().expect("a caller failed"));
        }
        (began, all)
    });
    let records = log.watermark();
    let elapsed = took.last.expect("an answer") - began;
    let mut ack_ns = took.ack_ns;
    ack_ns.sort_unstable();
    println!(
        "callers={callers} mode={} caller_threads={threads} locked={locked} rounds={rounds} records={records} seconds={:.3} records_per_s={:.0} ack_p50_ms={:.3} ack_p99_ms={:.3} full_retries={} correctness_errors={}",
        if shared.is_none() { "threads" } else { "pipelined" },
        elapsed.as_secs_f64(),
        records as f64 / elapsed.as_secs_f64(),
        at(&ack_ns, 50) as f64 / 1e6,
        at(&ack_ns, 99) as f64 / 1e6,
        took.full,
        took.wrong,
    );
    assert!(records == callers * rounds && took.wrong == 0);
}

// Open

struct Facts {
    watermark: u64,
    first: Record,
    last: Record,
}

fn same(read: Result<Vec<Record>, ReadError>, want: &Record) -> bool {
    read.is_ok_and(|r| {
        r.len() == 1
            && r[0].offset == want.offset
            && r[0].revision == want.revision
            && r[0].stream == want.stream
            && r[0].key == want.key
            && r[0].payload == want.payload
    })
}

fn one(records: Result<Vec<Record>, ReadError>) -> Record {
    records.expect("read").pop().expect("a record")
}

fn segments(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .expect("list")
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "seg"))
        })
        .count()
}

fn report_open(who: &str, mut times: Vec<u64>, watermark: u64, dir: &Path, errors: u64) {
    times.sort_unstable();
    println!(
        "{who} runs={} segments={} records={watermark} p50_ms={:.3} min_ms={:.3} max_ms={:.3} correctness_errors={errors}",
        times.len(),
        segments(dir),
        at(&times, 50) as f64 / 1e6,
        times[0] as f64 / 1e6,
        times[times.len() - 1] as f64 / 1e6,
    );
    assert_eq!(errors, 0);
}

fn open_writer(dir: &Path, runs: usize) {
    assert!(runs > 0 && segments(dir) > 0, "no log");
    let sealed = match LogReader::open(dir) {
        Ok(_) => true,
        Err(OpenError::NotSealed) => false,
        Err(e) => panic!("open: {e:?}"),
    };
    let facts = {
        let log = SegmentLog::open(dir, Options::default()).expect("open");
        let mark = log.watermark();
        Facts {
            watermark: mark,
            first: one(log.read(0, 1)),
            last: one(log.read(mark - 1, 1)),
        }
    };
    let mut times = Vec::with_capacity(runs);
    let mut errors = 0;
    for _ in 0..runs {
        let began = Instant::now();
        let log = SegmentLog::open(dir, Options::default()).expect("open");
        times.push(began.elapsed().as_nanos() as u64);
        let head = log.stream_head(&facts.last.stream);
        errors += u64::from(log.watermark() != facts.watermark)
            + u64::from(!same(log.read(0, 1), &facts.first))
            + u64::from(!same(log.read(facts.watermark - 1, 1), &facts.last))
            + u64::from(
                head.is_none_or(|h| (h.offset, h.revision) != (facts.last.offset, facts.last.revision)),
            );
        if !sealed && facts.first.key.is_some() {
            // Its key is in the oldest segment.
            let retry = NewRecord {
                stream: facts.first.stream.clone(),
                expected: ExpectedRevision::Empty,
                key: facts.first.key.clone(),
                payload: facts.first.payload.clone(),
            };
            let found = log
                .append(Submit {
                    records: vec![retry],
                })
                .ok()
                .and_then(|p| p.wait().ok());
            errors += u64::from(!found.is_some_and(|c| c.deduplicated && c.records[0].offset == 0));
        }
    }
    let who = if sealed { "writer_open_of_sealed" } else { "writer_open" };
    report_open(who, times, facts.watermark, dir, errors);
}

fn open_reader(dir: &Path, runs: usize) {
    assert!(runs > 0 && segments(dir) > 0, "no log");
    let facts = {
        let log = LogReader::open(dir).expect("open");
        let mark = log.watermark();
        Facts {
            watermark: mark,
            first: one(log.read(0, 1)),
            last: one(log.read(mark - 1, 1)),
        }
    };
    let mut times = Vec::with_capacity(runs);
    let mut errors = 0;
    for _ in 0..runs {
        let began = Instant::now();
        let log = LogReader::open(dir).expect("open");
        times.push(began.elapsed().as_nanos() as u64);
        let head = log.stream_head(&facts.last.stream);
        errors += u64::from(log.watermark() != facts.watermark)
            + u64::from(!same(log.read(0, 1), &facts.first))
            + u64::from(!same(log.read(facts.watermark - 1, 1), &facts.last))
            + u64::from(
                head.is_none_or(|h| (h.offset, h.revision) != (facts.last.offset, facts.last.revision)),
            );
    }
    report_open("reader_open", times, facts.watermark, dir, errors);
}

// Reads

/// A small xorshift, the one of bench/read.blood.
fn below(state: &mut u64, n: u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state % n.max(1)
}

fn read(dir: &Path, random: bool, seconds: u64, size: u64) {
    let reader = LogReader::open(dir).expect("open");
    let history = reader.watermark();
    let mut bases: Vec<u64> = std::fs::read_dir(dir)
        .expect("list")
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".seg")?.parse().ok())
        .filter(|&base| base < history)
        .collect();
    bases.sort_unstable();
    let walked = Instant::now();
    for &base in &bases {
        reader.read(base, 1).expect("read");
    }
    println!(
        "WALK segments={} total_us={}",
        bases.len(),
        walked.elapsed().as_micros()
    );

    let mut took: Vec<u64> = Vec::with_capacity(1_000_000);
    let (mut records, mut cursor) = (0u64, 0u64);
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15 ^ 1;
    let started = Instant::now();
    let stop = started + std::time::Duration::from_secs(seconds);
    let mut now = started;
    while now < stop {
        let from = if random {
            below(&mut state, history.saturating_sub(size))
        } else {
            if cursor >= history {
                cursor = 0;
            }
            cursor
        };
        let began = Instant::now();
        let batch = reader.read(from, size as usize).expect("read");
        now = Instant::now();
        took.push((now - began).as_nanos() as u64);
        for (i, record) in batch.iter().enumerate() {
            assert_eq!(record.offset, from + i as u64);
            assert_eq!(record.payload.len(), PAYLOAD);
        }
        records += batch.len() as u64;
        cursor = from + batch.len() as u64;
    }
    let elapsed = (now - started).as_nanos() as u64;
    took.sort_unstable();
    let us = |ns: u64| format!("{}.{}", ns / 1000, ns % 1000 / 100);
    println!(
        "READ kind=sealed readers=1 records_as=owned pattern={} batch={size} calls={} records={records} records_per_s={} p50_us={} p99_us={}",
        if random { "random" } else { "scan" },
        took.len(),
        records * 1_000_000_000 / elapsed.max(1),
        us(at(&took, 50)),
        us(at(&took, 99)),
    );
}

/// The records of `readers_probe build`, with `per_group` of them in each group: one submit at a
/// time, each waited for.
fn build_small(dir: &Path, records: u64, per_group: u64) {
    const STREAMS: u64 = 1000;
    assert!(!dir.exists(), "build needs a new directory");
    assert!(per_group > 0 && per_group <= STREAMS);
    let options = Options {
        linger: std::time::Duration::ZERO,
        ..Options::default()
    };
    let log = SegmentLog::open(dir, options).expect("open");
    let record = |i: u64| NewRecord {
        stream: (i % STREAMS).to_le_bytes().to_vec(),
        expected: if i < STREAMS {
            ExpectedRevision::Empty
        } else {
            ExpectedRevision::At(i / STREAMS - 1)
        },
        key: Some(format!("h{i}").into_bytes()),
        payload: vec![(i % 251) as u8; PAYLOAD],
    };
    let mut next = 0;
    while next < records {
        let end = records.min(next + per_group);
        let submit = Submit {
            records: (next..end).map(record).collect(),
        };
        let done = log.append(submit).expect("append").wait().expect("commit");
        assert_eq!(done.records[0].offset, next);
        next = end;
    }
    log.seal().expect("seal");
    println!("BUILD records={records} per_group={per_group}");
}
