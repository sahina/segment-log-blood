//! The referee for ports of segment-log, built on the original library. See `../README.md`.
mod text;
mod workload;

use segment_log_core::{
    CommitError, Committed, ExpectedRevision, LogReader, NewRecord, OpenError, Options, Position,
    ReadError, Record, SegmentLog, StreamHead, Submit, repair,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use workload::{Generated, Params};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "usage:
  segment-log-crosscheck dump DIR [--digest]
  segment-log-crosscheck verify DIR
  segment-log-crosscheck write DIR --seed S --records N --streams K --payload-len L [--keyed] [--per-submit M] [--roll-bytes B] [--seal] [--from-record N0]
  segment-log-crosscheck expect --seed S --records N --streams K --payload-len L [--keyed] [--per-submit M] [--digest] [--from-record N0]
  segment-log-crosscheck retry DIR --seed S --streams K --payload-len L --keyed [--records N] [--per-submit M] [--seal-after]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(error) => {
            eprint!("error: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprint!(": {cause}");
                source = cause.source();
            }
            eprintln!();
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode> {
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match command.as_str() {
        "dump" => {
            let args = Args::parse(rest, &[], &["--digest"])?;
            dump(args.dir()?, args.flag("--digest"))?;
        }
        "verify" => return verify(Args::parse(rest, &[], &[])?.dir()?),
        "write" => {
            let args = Args::parse(
                rest,
                &[
                    "--seed",
                    "--records",
                    "--streams",
                    "--payload-len",
                    "--per-submit",
                    "--roll-bytes",
                    "--from-record",
                ],
                &["--keyed", "--seal"],
            )?;
            let mut options = Options::default();
            if let Some(roll_bytes) = args.number("--roll-bytes")? {
                options.roll_bytes = roll_bytes;
            }
            let params = args.params()?;
            let from = args.checked_start(&params)?;
            write(args.dir()?, &params, from, options, args.flag("--seal"))?;
        }
        "expect" => {
            let args = Args::parse(
                rest,
                &[
                    "--seed",
                    "--records",
                    "--streams",
                    "--payload-len",
                    "--per-submit",
                    "--from-record",
                ],
                &["--keyed", "--digest"],
            )?;
            if args.dir.is_some() {
                return Err("expect takes no DIR".into());
            }
            let params = args.params()?;
            let from = args.checked_start(&params)?.unwrap_or(0);
            expect(&params, from, args.flag("--digest"))?;
        }
        "retry" => {
            let args = Args::parse(
                rest,
                &[
                    "--seed",
                    "--records",
                    "--streams",
                    "--payload-len",
                    "--per-submit",
                ],
                &["--keyed", "--seal-after"],
            )?;
            let params = args.workload()?;
            if !params.keyed {
                return Err("retry needs a keyed workload: give --keyed".into());
            }
            return retry(
                args.dir()?,
                params,
                args.number("--records")?,
                args.flag("--seal-after"),
            );
        }
        _ => return Err(USAGE.into()),
    }
    Ok(ExitCode::SUCCESS)
}

struct Args {
    dir: Option<PathBuf>,
    values: BTreeMap<String, u64>,
    flags: BTreeSet<String>,
}

impl Args {
    fn parse(args: &[String], valued: &[&str], flags: &[&str]) -> Result<Self> {
        let mut parsed = Self {
            dir: None,
            values: BTreeMap::new(),
            flags: BTreeSet::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if valued.contains(&arg.as_str()) {
                let value = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| format!("{arg} needs an unsigned number"))?;
                if parsed.values.insert(arg.clone(), value).is_some() {
                    return Err(format!("{arg} is given twice").into());
                }
            } else if flags.contains(&arg.as_str()) {
                parsed.flags.insert(arg.clone());
            } else if arg.starts_with('-') || parsed.dir.is_some() {
                return Err(format!("unexpected argument {arg}\n{USAGE}").into());
            } else {
                parsed.dir = Some(arg.into());
            }
        }
        Ok(parsed)
    }

    fn dir(&self) -> Result<&Path> {
        self.dir.as_deref().ok_or_else(|| USAGE.into())
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    fn number(&self, name: &str) -> Result<Option<u64>> {
        Ok(self.values.get(name).copied())
    }

    fn required(&self, name: &str) -> Result<u64> {
        self.number(name)?
            .ok_or_else(|| format!("{name} is required").into())
    }

    /// `--from-record`, checked against the workload.
    fn checked_start(&self, params: &Params) -> Result<Option<u64>> {
        let from = self.number("--from-record")?;
        if let Some(from) = from {
            if from > params.records {
                return Err("--from-record is larger than --records".into());
            }
            if from % params.per_submit != 0 {
                return Err("--from-record must be a multiple of --per-submit".into());
            }
        }
        Ok(from)
    }

    fn params(&self) -> Result<Params> {
        let mut params = self.workload()?;
        params.records = self.required("--records")?;
        Ok(params)
    }

    /// The workload options other than `--records`, which is left at 0.
    fn workload(&self) -> Result<Params> {
        let params = Params {
            seed: self.required("--seed")?,
            records: 0,
            streams: self.required("--streams")?,
            payload_len: usize::try_from(self.required("--payload-len")?)?,
            keyed: self.flag("--keyed"),
            per_submit: self.number("--per-submit")?.unwrap_or(1),
        };
        if params.streams == 0 || params.per_submit == 0 {
            return Err("--streams and --per-submit must be at least 1".into());
        }
        // Larger than any group the library accepts, so refuse before allocating it.
        if params.payload_len > 1 << 30 {
            return Err("--payload-len is too large".into());
        }
        Ok(params)
    }
}

/// The part of the read API that `SegmentLog` and `LogReader` share.
trait View {
    fn watermark(&self) -> u64;
    fn read_batch(&self, from: u64) -> std::result::Result<Vec<Record>, ReadError>;
    fn head(&self, stream: &[u8]) -> Option<StreamHead>;
}

const BATCH_RECORDS: usize = 1024;
const BATCH_BYTES: usize = 4 * 1024 * 1024;

macro_rules! view {
    ($log:ty) => {
        impl View for $log {
            fn watermark(&self) -> u64 {
                <$log>::watermark(self)
            }
            fn read_batch(&self, from: u64) -> std::result::Result<Vec<Record>, ReadError> {
                self.read_within(from, BATCH_RECORDS, BATCH_BYTES)
            }
            fn head(&self, stream: &[u8]) -> Option<StreamHead> {
                self.stream_head(stream)
            }
        }
    };
}
view!(SegmentLog);
view!(LogReader);

fn print_log(log: &impl View, digest: bool) -> Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    let watermark = log.watermark();
    text::watermark(&mut out, watermark)?;
    let mut streams = BTreeSet::new();
    let mut next = 0;
    while next < watermark {
        let batch = log.read_batch(next)?;
        if batch.is_empty() {
            return Err(format!("read returned nothing at {next}, below {watermark}").into());
        }
        for r in batch {
            if r.offset != next {
                return Err(format!("read returned offset {}, not {next}", r.offset).into());
            }
            next += 1;
            text::record(
                &mut out,
                digest,
                r.offset,
                r.revision,
                &r.stream,
                r.key.as_deref(),
                &r.payload,
            )?;
            streams.insert(r.stream);
        }
    }
    // The heads come from the library's own tail map, not from the records above.
    for stream in &streams {
        let head = log
            .head(stream)
            .ok_or_else(|| format!("no head for stream {}", text::hex(stream)))?;
        text::head(&mut out, stream, head.revision, head.offset)?;
    }
    out.flush()?;
    Ok(())
}

/// The segment files directly in `dir`.
fn segment_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "seg") && path.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

/// A new directory under the system's temporary directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let nanos = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
        let name = format!("segment-log-crosscheck-{}-{nanos}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn dump(dir: &Path, digest: bool) -> Result<()> {
    match LogReader::open(dir) {
        Ok(log) => return print_log(&log, digest),
        Err(OpenError::NotSealed) => (),
        Err(error) => return Err(error.into()),
    }
    // Opening a writer changes files, so open a copy. An empty directory is also `NotSealed`, and
    // a writer would create a log in its copy.
    let segments = segment_files(dir)?;
    if segments.is_empty() {
        return Err(format!("{}: no segment file, so not a log", dir.display()).into());
    }
    // Declared before the log, so that the log closes before its directory goes.
    let copy = TempDir::new()?;
    for segment in segments {
        let name = segment.file_name().ok_or("a segment without a name")?;
        fs::copy(&segment, copy.0.join(name))?;
    }
    let log = SegmentLog::open(&copy.0, Options::default())?;
    print_log(&log, digest)
}

fn verify(dir: &Path) -> Result<ExitCode> {
    let report = repair::verify(dir).map_err(|error| match error {
        repair::Error::Locked => "another process or handle holds the log's lock".to_string(),
        repair::Error::NoSegment => "no segment file, so not a log".to_string(),
        repair::Error::Io(e) => format!("I/O error: {e}"),
    })?;
    let mut out = BufWriter::new(io::stdout().lock());
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".into());
    for s in &report.segments {
        writeln!(
            out,
            "segment {} version {} sealed {} bytes {}",
            s.segment,
            or_dash(s.format_version.map(|v| v.to_string())),
            or_dash(s.sealed.map(|v| v.to_string())),
            s.bytes
        )?;
    }
    for f in &report.findings {
        writeln!(
            out,
            "finding {} segment {} position {} {}",
            f.class.label(),
            f.segment,
            f.position,
            f.message
        )?;
    }
    for f in &report.frames {
        writeln!(
            out,
            "frame segment {} position {} kind {} epoch {} base-offset {} count {} valid {}",
            f.segment, f.position, f.kind, f.epoch, f.base_offset, f.count, f.valid
        )?;
    }
    writeln!(
        out,
        "findings {} damaged {}",
        report.findings.len(),
        report.damaged()
    )?;
    out.flush()?;
    Ok(if report.findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// What the workload's records must get, tracked as they are appended or printed.
#[derive(Default)]
struct Model {
    /// The last revision and offset of each stream index.
    heads: BTreeMap<u64, (u64, u64)>,
    next_offset: u64,
}

impl Model {
    /// The expected revision of the record, and the offset and revision it must get.
    fn take(&mut self, record: &Generated) -> (ExpectedRevision, u64, u64) {
        let offset = self.next_offset;
        self.next_offset += 1;
        let (expected, revision) = match self.heads.get(&record.stream_index) {
            None => (ExpectedRevision::Empty, 0),
            Some(&(last, _)) => (ExpectedRevision::At(last), last + 1),
        };
        self.heads.insert(record.stream_index, (revision, offset));
        (expected, offset, revision)
    }
}

/// A submit's records, and the offset and revision that each must get.
type Planned = (Vec<NewRecord>, Vec<(u64, u64)>);

/// The next submit of the workload, at most `per_submit` records. `None` at the end of the workload.
fn next_submit(
    records: &mut impl Iterator<Item = Generated>,
    model: &mut Model,
    per_submit: u64,
) -> Option<Planned> {
    let mut submit = vec![];
    let mut positions = vec![];
    for record in records.take(usize::try_from(per_submit).unwrap_or(usize::MAX)) {
        let (expected, offset, revision) = model.take(&record);
        positions.push((offset, revision));
        submit.push(NewRecord {
            stream: record.stream(),
            expected,
            key: record.key,
            payload: record.payload,
        });
    }
    (!submit.is_empty()).then_some((submit, positions))
}

/// Opens the writer of a log that must already be there and unsealed. Opening recovers it.
fn open_existing(dir: &Path, options: Options) -> Result<SegmentLog> {
    // A writer would create a log in a missing or empty directory.
    if segment_files(dir)?.is_empty() {
        return Err(format!("{}: no segment file, so not a log", dir.display()).into());
    }
    match LogReader::open(dir) {
        Ok(_) => Err(format!("{} is sealed", dir.display()).into()),
        Err(OpenError::NotSealed) => Ok(SegmentLog::open(dir, options)?),
        Err(error) => Err(error.into()),
    }
}

/// Writes the workload to a new log, or with `from` continues the log that holds the records below
/// it.
fn write(
    dir: &Path,
    params: &Params,
    from: Option<u64>,
    options: Options,
    seal: bool,
) -> Result<()> {
    let log = if let Some(from) = from {
        let log = open_existing(dir, options)?;
        let watermark = log.watermark();
        if watermark != from {
            return Err(format!(
                "{} holds {watermark} records, but --from-record is {from}",
                dir.display()
            )
            .into());
        }
        log
    } else {
        match fs::read_dir(dir) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(format!("{} is not empty", dir.display()).into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        SegmentLog::open(dir, options)?
    };
    let mut model = Model::default();
    let mut records = workload::generate(params);
    // Replays the records below `from`, for the generator's state and the streams' revisions.
    for _ in 0..from.unwrap_or(0) {
        let record = records.next().ok_or("the workload ended early")?;
        model.take(&record);
    }
    while let Some((submit, positions)) = next_submit(&mut records, &mut model, params.per_submit) {
        let committed = log.append(Submit { records: submit })?.wait()?;
        let got = positions_of(&committed.records);
        if committed.deduplicated || got != positions {
            return Err(format!("committed {got:?}, but the workload gives {positions:?}").into());
        }
    }
    if seal {
        log.seal()?;
    }
    // A failure in the close frame that drop writes is not reported (api.md).
    drop(log);
    Ok(())
}

fn positions_of(positions: &[Position]) -> Vec<(u64, u64)> {
    positions.iter().map(|p| (p.offset, p.revision)).collect()
}

/// Appends one submit and returns the commit's answer. A writer failure is an error, not an answer.
fn answer(
    log: &SegmentLog,
    records: Vec<NewRecord>,
) -> Result<std::result::Result<Committed, CommitError>> {
    match log.append(Submit { records })?.wait() {
        Err(error @ (CommitError::Indeterminate | CommitError::Poisoned)) => Err(error.into()),
        answer => Ok(answer),
    }
}

fn describe(answer: &std::result::Result<Committed, CommitError>) -> String {
    match answer {
        Ok(c) => format!(
            "deduplicated {} positions {:?}",
            c.deduplicated,
            positions_of(&c.records)
        ),
        Err(error) => format!("{error:?}"),
    }
}

/// Sends the whole workload again to the log that holds it, then two submits that must be refused.
/// Exit code 1 is an answer that differs from the expected one.
fn retry(dir: &Path, mut params: Params, records: Option<u64>, seal: bool) -> Result<ExitCode> {
    let log = open_existing(dir, Options::default())?;
    let watermark = log.watermark();
    params.records = records.unwrap_or(watermark);
    let mismatch = ExitCode::from(1);
    if watermark != params.records {
        println!(
            "mismatch: expected watermark {}, got {watermark}",
            params.records
        );
        return Ok(mismatch);
    }
    if params.records == 0 {
        return Err("there is no record to retry".into());
    }

    let mut model = Model::default();
    let mut generated = workload::generate(&params);
    let (mut submits, mut deduplicated) = (0u64, 0u64);
    while let Some((submit, positions)) = next_submit(&mut generated, &mut model, params.per_submit)
    {
        let first = positions[0].0;
        let got = answer(&log, submit)?;
        let matches =
            matches!(&got, Ok(c) if c.deduplicated && positions_of(&c.records) == positions);
        if !matches || log.watermark() != watermark {
            println!(
                "mismatch in submit {submits} (first record {first}): expected deduplicated true \
                 positions {positions:?} watermark {watermark}, got {} watermark {}",
                describe(&got),
                log.watermark()
            );
            return Ok(mismatch);
        }
        submits += 1;
        deduplicated += 1;
    }
    println!("retried {submits} deduplicated {deduplicated} watermark {watermark}");

    // Record 0, as the workload first sent it.
    let stored = || -> Result<NewRecord> {
        let record = workload::generate(&params)
            .next()
            .ok_or("the workload has no record")?;
        Ok(NewRecord {
            stream: record.stream(),
            expected: ExpectedRevision::Empty,
            key: record.key,
            payload: record.payload,
        })
    };
    let mut changed = stored()?;
    match changed.payload.first_mut() {
        Some(byte) => *byte ^= 1,
        None => changed.payload.push(0),
    }
    let got = answer(&log, vec![changed])?;
    println!("key-conflict {}", describe(&got));
    if !matches!(got, Err(CommitError::KeyConflict { index: 0 })) || log.watermark() != watermark {
        println!("mismatch: expected KeyConflict {{ index: 0 }} and watermark {watermark}");
        return Ok(mismatch);
    }

    // The workload has no such stream or key, so this record alone would be appended.
    let new = NewRecord {
        stream: b"crosscheck-partial".to_vec(),
        expected: ExpectedRevision::Empty,
        key: Some(b"crosscheck-partial".to_vec()),
        payload: vec![],
    };
    let got = answer(&log, vec![stored()?, new])?;
    println!("partial-retry {}", describe(&got));
    if !matches!(got, Err(CommitError::PartialRetry)) || log.watermark() != watermark {
        println!("mismatch: expected PartialRetry and watermark {watermark}");
        return Ok(mismatch);
    }

    if seal {
        log.seal()?;
    }
    drop(log);
    Ok(ExitCode::SUCCESS)
}

fn expect(params: &Params, from: u64, digest: bool) -> Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    text::watermark(&mut out, params.records)?;
    let mut model = Model::default();
    for record in workload::generate(params) {
        let (_, offset, revision) = model.take(&record);
        if offset < from {
            continue;
        }
        text::record(
            &mut out,
            digest,
            offset,
            revision,
            &record.stream(),
            record.key.as_deref(),
            &record.payload,
        )?;
    }
    let heads: BTreeMap<Vec<u8>, (u64, u64)> = model
        .heads
        .iter()
        .map(|(index, &head)| (format!("stream-{index}").into_bytes(), head))
        .collect();
    for (stream, (revision, offset)) in heads {
        text::head(&mut out, &stream, revision, offset)?;
    }
    out.flush()?;
    Ok(())
}
