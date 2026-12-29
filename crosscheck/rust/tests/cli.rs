use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_segment-log-crosscheck"))
        .args(args)
        .output()
        .expect("run the tool")
}

fn ok(args: &[&str]) -> String {
    let out = tool(args);
    assert!(
        out.status.success(),
        "{args:?}: {:?}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn code(args: &[&str]) -> i32 {
    tool(args).status.code().expect("an exit code")
}

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let path =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn log(&self) -> String {
        self.0.join("log").to_str().unwrap().into()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn files(dir: &str) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            (name, fs::read(e.path()).unwrap())
        })
        .collect()
}

fn segments(dir: &str) -> Vec<String> {
    files(dir)
        .into_keys()
        .filter(|name| name.ends_with(".seg"))
        .collect()
}

fn round_trip(name: &str, keyed: bool, seal: bool, per_submit: &str) {
    let temp = Temp::new(name);
    let dir = temp.log();
    let mut params = vec![
        "--seed",
        "7",
        "--records",
        "200",
        "--streams",
        "5",
        "--payload-len",
        "37",
        "--per-submit",
        per_submit,
    ];
    if keyed {
        params.push("--keyed");
    }
    let mut write = vec!["write", &dir, "--roll-bytes", "1024"];
    write.extend(&params);
    if seal {
        write.push("--seal");
    }
    ok(&write);
    assert!(segments(&dir).len() > 2, "one segment only");

    let before = files(&dir);
    for digest in [&[][..], &["--digest"]] {
        let mut dump = vec!["dump", &dir];
        dump.extend(digest);
        let mut expect = vec!["expect"];
        expect.extend(&params);
        expect.extend(digest);
        assert_eq!(ok(&dump), ok(&expect));
    }
    assert_eq!(files(&dir), before, "dump changed the log");

    let report = ok(&["verify", &dir]);
    assert!(report.ends_with("findings 0 damaged false\n"), "{report}");
}

#[test]
fn sealed_keyed() {
    round_trip("sealed-keyed", true, true, "1");
}

#[test]
fn sealed_unkeyed() {
    round_trip("sealed-unkeyed", false, true, "7");
}

#[test]
fn unsealed_keyed() {
    round_trip("unsealed-keyed", true, false, "7");
}

#[test]
fn unsealed_unkeyed() {
    round_trip("unsealed-unkeyed", false, false, "1");
}

/// Pins the workload and the format; the README shows the same lines.
#[test]
fn expect_prints_the_readme_example() {
    let out = ok(&[
        "expect",
        "--seed",
        "0",
        "--records",
        "4",
        "--streams",
        "2",
        "--payload-len",
        "10",
        "--keyed",
    ]);
    assert_eq!(
        out,
        "watermark 4
record 0 0 73747265616d2d31 6b65792d30 10 f465b9a16a9e786e4f45
record 1 0 73747265616d2d30 6b65792d31 10 9b74a8516a89391beaa2
record 2 1 73747265616d2d31 6b65792d32 10 3cab16c93a1384c5c38a
record 3 1 73747265616d2d30 6b65792d33 10 093db13cddec7e65f6de
head 73747265616d2d30 1 3
head 73747265616d2d31 1 2
"
    );
    assert!(include_str!("../../README.md").contains(&out));
}

#[test]
fn empty_payloads_and_an_empty_log() {
    for (name, records) in [("empty-payload", "3"), ("empty-log", "0")] {
        let temp = Temp::new(name);
        let dir = temp.log();
        let params = [
            "--seed",
            "1",
            "--records",
            records,
            "--streams",
            "2",
            "--payload-len",
            "0",
        ];
        let mut write = vec!["write", &dir];
        write.extend(params);
        ok(&write);
        let mut expect = vec!["expect"];
        expect.extend(params);
        assert_eq!(ok(&["dump", &dir]), ok(&expect));
        ok(&["verify", &dir]);
    }
}

#[test]
fn verify_reports_damage_and_errors() {
    let temp = Temp::new("damage");
    let dir = temp.log();
    ok(&[
        "write",
        &dir,
        "--seed",
        "3",
        "--records",
        "50",
        "--streams",
        "2",
        "--payload-len",
        "64",
        "--roll-bytes",
        "1024",
        "--seal",
    ]);
    // A byte inside the first segment's first group frame, past the segment header.
    let first = Path::new(&dir).join(&segments(&dir)[0]);
    let mut bytes = fs::read(&first).unwrap();
    bytes[100] ^= 1;
    fs::write(&first, bytes).unwrap();
    assert_eq!(code(&["verify", &dir]), 1);
    assert_eq!(code(&["dump", &dir]), 2);

    let missing = temp.0.join("missing");
    let missing = missing.to_str().unwrap();
    assert_eq!(code(&["verify", missing]), 2);
    assert_eq!(code(&["dump", missing]), 2);
    assert!(!Path::new(missing).exists());

    let empty = temp.0.to_str().unwrap();
    assert_eq!(code(&["dump", empty]), 2);
}

#[test]
fn write_refuses_a_used_directory() {
    let temp = Temp::new("used");
    let dir = temp.log();
    let write = [
        "write",
        &dir,
        "--seed",
        "1",
        "--records",
        "1",
        "--streams",
        "1",
        "--payload-len",
        "1",
    ];
    ok(&write);
    assert_eq!(code(&write), 2);
}

#[test]
fn verify_exits_2_on_a_locked_log() {
    let temp = Temp::new("locked");
    let dir = temp.log();
    ok(&[
        "write",
        &dir,
        "--seed",
        "1",
        "--records",
        "1",
        "--streams",
        "1",
        "--payload-len",
        "1",
    ]);
    let writer =
        segment_log_core::SegmentLog::open(&dir, segment_log_core::Options::default()).unwrap();
    assert_eq!(code(&["verify", &dir]), 2);
    drop(writer);
    ok(&["verify", &dir]);
}

/// The one case where there is a finding but no damage.
#[test]
fn verify_exits_1_on_a_torn_tail() {
    let temp = Temp::new("torn");
    let dir = temp.log();
    let params = [
        "--seed",
        "1",
        "--records",
        "5",
        "--streams",
        "1",
        "--payload-len",
        "16",
    ];
    let mut write = vec!["write", &dir];
    write.extend(params);
    ok(&write);
    // Cuts into the close frame that a clean drop writes, so no record is lost.
    let segment = Path::new(&dir).join(&segments(&dir)[0]);
    let bytes = fs::read(&segment).unwrap();
    fs::write(&segment, &bytes[..bytes.len() - 3]).unwrap();

    let out = tool(&["verify", &dir]);
    let report = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{report}");
    assert!(report.contains("finding torn-tail "), "{report}");
    assert!(report.ends_with("findings 1 damaged false\n"), "{report}");
    let mut expect = vec!["expect"];
    expect.extend(params);
    assert_eq!(ok(&["dump", &dir]), ok(&expect));
}

/// The workload options, with `records` as given.
fn workload<'a>(seed: &'a str, records: &'a str, keyed: bool, per_submit: &'a str) -> Vec<&'a str> {
    let mut params = vec![
        "--seed",
        seed,
        "--records",
        records,
        "--streams",
        "5",
        "--payload-len",
        "37",
        "--per-submit",
        per_submit,
    ];
    if keyed {
        params.push("--keyed");
    }
    params
}

fn args<'a>(head: &[&'a str], params: &[&'a str], tail: &[&'a str]) -> Vec<&'a str> {
    [head, params, tail].concat()
}

fn continuation(name: &str, keyed: bool, seal: bool) {
    let temp = Temp::new(name);
    let dir = temp.log();
    let roll = ["--roll-bytes", "1024"];
    let first = workload("7", "91", keyed, "7");
    let total = workload("7", "200", keyed, "7");
    ok(&args(&["write", &dir], &first, &roll));
    let segments_before = segments(&dir).len();
    let mut tail = vec!["--from-record", "91"];
    tail.extend(roll);
    if seal {
        tail.push("--seal");
    }
    ok(&args(&["write", &dir], &total, &tail));
    assert!(
        segments(&dir).len() > segments_before + 1,
        "the continuation did not cross segments"
    );
    for digest in [&[][..], &["--digest"]] {
        let mut dump = vec!["dump", &dir];
        dump.extend(digest);
        assert_eq!(ok(&dump), ok(&args(&["expect"], &total, digest)));
    }
    let report = ok(&["verify", &dir]);
    assert!(report.ends_with("findings 0 damaged false\n"), "{report}");
}

#[test]
fn continued_sealed_keyed() {
    continuation("continued-sealed-keyed", true, true);
}

#[test]
fn continued_sealed_unkeyed() {
    continuation("continued-sealed-unkeyed", false, true);
}

#[test]
fn continued_unsealed_keyed() {
    continuation("continued-unsealed-keyed", true, false);
}

#[test]
fn continued_unsealed_unkeyed() {
    continuation("continued-unsealed-unkeyed", false, false);
}

#[test]
fn expect_from_record_is_the_tail() {
    let total = workload("7", "200", true, "7");
    let full = ok(&args(&["expect"], &total, &[]));
    let tail = ok(&args(&["expect"], &total, &["--from-record", "91"]));
    let want: String = full
        .lines()
        .enumerate()
        // The watermark, then the records from 91 on and the heads.
        .filter(|&(line, _)| line == 0 || line > 91)
        .map(|(_, text)| format!("{text}\n"))
        .collect();
    assert_eq!(tail, want);
}

#[test]
fn from_record_refusals() {
    let temp = Temp::new("refusals");
    let dir = temp.log();
    let total = workload("7", "200", true, "7");
    let from = |n| args(&["write", &dir], &total, &["--from-record", n]);

    // No log there, and none is created.
    assert_eq!(code(&from("91")), 2);
    assert!(!Path::new(&dir).exists());

    ok(&args(
        &["write", &dir],
        &workload("7", "91", true, "7"),
        &[],
    ));
    let before = files(&dir);
    assert_eq!(code(&from("90")), 2);
    assert_eq!(
        code(&args(&["expect"], &total, &["--from-record", "90"])),
        2
    );
    assert_eq!(code(&from("207")), 2);
    assert_eq!(files(&dir), before);
    // The wrong record count.
    let dump = ok(&["dump", &dir]);
    for wrong in ["84", "98"] {
        let out = tool(&from(wrong));
        assert_eq!(out.status.code(), Some(2));
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains("holds 91 records"), "{error}");
    }
    assert_eq!(ok(&["dump", &dir]), dump);

    ok(&args(
        &["write", &dir],
        &total,
        &["--from-record", "91", "--seal"],
    ));
    let out = tool(&from("196"));
    assert_eq!(out.status.code(), Some(2));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("is sealed"), "{error}");
}

#[test]
fn retry_passes_across_segments_and_keeps_the_dump() {
    let temp = Temp::new("retry");
    let dir = temp.log();
    let total = workload("7", "200", true, "7");
    ok(&args(&["write", &dir], &total, &["--roll-bytes", "1024"]));
    assert!(segments(&dir).len() > 3);
    let before = ok(&["dump", &dir]);

    let out = ok(&args(&["retry", &dir], &total, &[]));
    assert_eq!(
        out,
        "retried 29 deduplicated 29 watermark 200
key-conflict KeyConflict { index: 0 }
partial-retry PartialRetry
"
    );
    assert_eq!(ok(&["dump", &dir]), before);

    // Without --records the log's watermark counts; the grouping need not be the original one.
    let out = ok(&[
        "retry",
        &dir,
        "--seed",
        "7",
        "--streams",
        "5",
        "--payload-len",
        "37",
        "--keyed",
        "--seal-after",
    ]);
    assert!(
        out.starts_with("retried 200 deduplicated 200 watermark 200\n"),
        "{out}"
    );
    assert_eq!(ok(&["dump", &dir]), before);
    // Sealed now.
    assert_eq!(code(&args(&["retry", &dir], &total, &[])), 2);
}

#[test]
fn retry_fails_on_another_workload_and_reports_errors() {
    let temp = Temp::new("retry-fails");
    let dir = temp.log();
    let total = workload("7", "20", true, "4");
    ok(&args(&["write", &dir], &total, &[]));
    let before = ok(&["dump", &dir]);

    for other in [
        workload("8", "20", true, "4"),
        workload("7", "24", true, "4"),
    ] {
        let out = tool(&args(&["retry", &dir], &other, &[]));
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1), "{text}");
        assert!(text.starts_with("mismatch"), "{text}");
    }
    assert_eq!(ok(&["dump", &dir]), before);

    let unkeyed = workload("7", "20", false, "4");
    assert_eq!(code(&args(&["retry", &dir], &unkeyed, &[])), 2);
    let writer =
        segment_log_core::SegmentLog::open(&dir, segment_log_core::Options::default()).unwrap();
    assert_eq!(code(&args(&["retry", &dir], &total, &[])), 2);
    drop(writer);
    let missing = temp.0.join("missing");
    assert_eq!(
        code(&args(&["retry", missing.to_str().unwrap()], &total, &[])),
        2
    );
    assert!(!missing.exists());
}
