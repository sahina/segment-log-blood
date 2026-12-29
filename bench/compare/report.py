#!/usr/bin/env python3
"""Usage: report.py WORKDIR. Writes WORKDIR/report.md from WORKDIR/raw/run."""
import os
import re
import statistics
import sys

LOAD_LIMIT = 4.0


def text(path):
    with open(path, errors="replace") as f:
        return f.read()


def fields(line):
    return dict(re.findall(r"(\w+)=(\S+)", line))


def line_starting(log, start):
    for line in log.splitlines():
        if line.startswith(start):
            return fields(line)
    raise ValueError(f"no '{start}' line")


def probe_append(log, expected):
    """One line of either side's untraced run."""
    a = line_starting(log, "callers=")
    if int(a["records"]) != expected or a["correctness_errors"] != "0":
        raise ValueError("wrong record count or errors")
    return {
        "rate": float(a["records_per_s"]),
        "p50": float(a["ack_p50_ms"]),
        "p99": float(a["ack_p99_ms"]),
        "full": int(a["full_retries"]),
    }


def rust_traced(log, expected):
    if "1 passed" not in log:
        raise ValueError("test did not pass")
    a = line_starting(log, "APPEND ")
    if int(a["records"]) != expected or a["commit_errors"] != "0" or a["correctness_errors"] != "0":
        raise ValueError("wrong record count or errors")
    group = line_starting(log, "METRIC group_submits ")
    flush = line_starting(log, "METRIC group_fdatasync_ns ")
    return {"group": int(group["p50"]), "group_max": int(group["max"]), "flush": int(flush["p50"]) / 1e6}


def blood_traced(log, expected):
    values = probe_append(log, expected)
    a = line_starting(log, "callers=")
    values.update(group=int(a["group_p50"]), group_max=int(a["group_max"]), flush=float(a["flush_p50_ms"]))
    return values


def read_line(log):
    a = line_starting(log, "READ ")
    return {"rate": float(a["records_per_s"]), "p50": float(a["p50_us"]), "p99": float(a["p99_us"])}


def blood_open(log, who):
    a = line_starting(log, who + " ")
    if a["correctness_errors"] != "0":
        raise ValueError("correctness errors")
    return {"p50": float(a["p50_ms"]), "min": float(a["min_ms"]), "max": float(a["max_ms"])}


class Report:
    def __init__(self, workdir):
        self.raw = os.path.join(workdir, "raw", "run")
        self.order = text(os.path.join(self.raw, "order")).split()
        self.params = dict(l.split("=", 1) for l in text(os.path.join(self.raw, "params")).splitlines())
        self.rounds = int(self.params["rounds"])
        self.failures = []
        for tag in self.order:
            rc = self.rc(tag)
            if rc != "0":
                self.failures.append(f"`{tag}` exited {rc} (see raw/run/{tag}.log)")

    def rc(self, tag):
        path = os.path.join(self.raw, tag + ".rc")
        return text(path).strip() if os.path.exists(path) else "(did not finish)"

    def load(self, tag):
        return float(text(os.path.join(self.raw, tag + ".load")).split()[1])

    def arm(self, stem, parse, frames=False):
        """The parsed rounds of one arm, and the loads before them."""
        values, loads = [], []
        for r in range(1, self.rounds + 1):
            tag = f"{stem}-r{r}"
            if tag not in self.order:
                continue
            loads.append(self.load(tag))
            if self.rc(tag) != "0":
                continue
            try:
                value = parse(text(os.path.join(self.raw, tag + ".log")))
                if frames:
                    f = line_starting(text(os.path.join(self.raw, tag + ".frames")), "FRAMES ")
                    value.update(group=int(f["per_group_p50"]), group_max=int(f["per_group_max"]),
                                 group_mean=int(f["records"]) / int(f["groups"]))
                values.append(value)
            except (ValueError, KeyError, OSError) as e:
                self.failures.append(f"`{tag}`: {e}")
        return values, loads


def number(x):
    if x >= 10000:
        return f"{x:,.0f}"
    if x >= 100:
        return f"{x:.0f}"
    return f"{x:.2f}" if x < 10 else f"{x:.1f}"


def cell(values, key):
    if not values:
        return "**no result**", None
    xs = [v[key] for v in values]
    m = statistics.median(xs)
    return f"{number(m)} ({number(min(xs))}–{number(max(xs))})", m


def load_cell(*loadsets):
    loads = [x for s in loadsets for x in s]
    if not loads:
        return "-"
    out = f"{min(loads):.1f}–{max(loads):.1f}"
    return f"⚠ **{out}**" if max(loads) > LOAD_LIMIT else out


def ratio(b, r):
    return f"{b / r:.2f}" if b is not None and r else "-"


def table(out, head, rows):
    out.append("| " + " | ".join(head) + " |")
    out.append("|" + "---|" * len(head))
    out.extend("| " + " | ".join(str(c) for c in row) + " |" for row in rows)
    out.append("")


def specs(rep, name):
    return [tuple(int(x) for x in spec.split(":")) for spec in rep.params[name].split()]


def compare_rows(rows, lead, metrics, rust, blood, loads, mark=""):
    for key, name in metrics:
        r_text, r = cell(rust, key)
        b_text, b = cell(blood, key)
        rows.append(lead + [name, r_text, b_text, ratio(b, r) + mark, load_cell(*loads)])


def appends(rep, out):
    n_tasks = rep.params["tasks"]
    metrics = [("rate", "records/s"), ("p50", "ack p50 ms"), ("p99", "ack p99 ms"),
               ("group_mean", "submits per group mean"), ("group", "submits per group p50"),
               ("group_max", "submits per group max")]
    rows = []
    for callers, per in specs(rep, "appends"):
        parse = lambda s, n=callers * per: probe_append(s, n)
        rust, rl = rep.arm(f"append-c{callers}-rust", parse, frames=True)
        if not rl:
            continue
        blood, bl = rep.arm(f"append-c{callers}-blood", parse, frames=True)
        compare_rows(rows, [callers, per, "OS threads"], metrics, rust, blood, (rl, bl))
        tasks, tl = rep.arm(f"append-c{callers}-tasks", parse, frames=True)
        if tl:
            compare_rows(rows, [callers, per, "extra: Blood pool tasks vs Rust threads"], metrics,
                         rust, tasks, (rl, tl))
    for callers, per in specs(rep, "pipelined"):
        parse = lambda s, n=callers * per: probe_append(s, n)
        rust, rl = rep.arm(f"pipe-c{callers}-rust", parse, frames=True)
        if not rl:
            continue
        blood, bl = rep.arm(f"pipe-c{callers}-blood", parse, frames=True)
        compare_rows(rows, [callers, per, f"pipelined: {n_tasks} Rust threads, {n_tasks} Blood tasks"],
                     metrics + [("full", "full-queue retries")], rust, blood, (rl, bl))
    if not rows:
        return
    out.append("## Appends, closed loop\n")
    out.append("256-byte payloads, keyed, one record per submit, one stream per caller, the same bytes on both "
               "sides, 1 ms linger, default options. Nothing but the library is timed (no storage wrapper, no "
               "`open_traced`). Submits per group are counted afterwards from the group frames on disk, by one "
               "script for both. Median (range) of the rounds. Ratio is Blood/Rust: above 1 is better for "
               "records/s and worse for times.\n")
    table(out, ["callers", "records per caller", "how the callers run", "measure", "Rust", "Blood", "B/R", "load"],
          rows)
    out.append("In the OS-thread rows each caller is a thread that calls the library directly, with no lock of the "
               "benchmark's own on either side.\n")
    for n in (200, 1000):
        for side, name in (("rust", "Rust"), ("blood", "Blood")):
            path = os.path.join(rep.raw, f"threads-c{n}-{side}.log")
            found = re.search(r"max_threads=(\d+)", text(path)) if os.path.exists(path) else None
            if found:
                out.append(f"- {name}, {n} callers as threads: at most {found[1]} OS threads seen "
                           f"(a separate run sampled with `ps -M`, raw/run/threads-c{n}-{side}.log).")
    out.append("")
    traced(rep, out)


def cost(rep, out, stem, title, explain, names):
    """Paired ratios of the alternated arms `stem-a` and `stem-b`."""
    pairs = []
    for i in range(1, int(rep.params["cost_pairs"]) + 1):
        tags = [f"{stem}-{arm}-r{i}" for arm in "ab"]
        if not all(t in rep.order and rep.rc(t) == "0" for t in tags):
            continue
        try:
            pair = []
            for t in tags:
                a = line_starting(text(os.path.join(rep.raw, t + ".log")), "callers=")
                pair.append({"rate": float(a["records_per_s"]), "p50": float(a["ack_p50_ms"]),
                             "p99": float(a["ack_p99_ms"])})
            pairs.append((pair, [rep.load(t) for t in tags]))
        except (ValueError, KeyError) as e:
            rep.failures.append(f"`{stem}` pair {i}: {e}")
    if not pairs:
        return
    rows = []
    for key, name in (("rate", "records/s"), ("p50", "ack p50 ms"), ("p99", "ack p99 ms")):
        a_text, _ = cell([p[0][0] for p in pairs], key)
        b_text, _ = cell([p[0][1] for p in pairs], key)
        ratios = [p[0][1][key] / p[0][0][key] for p in pairs]
        rows.append([name, a_text, b_text,
                     f"{statistics.median(ratios):.2f} ({min(ratios):.2f}–{max(ratios):.2f})",
                     load_cell(*[p[1] for p in pairs])])
    out.append(f"### {title}\n")
    out.append(f"{explain} {len(pairs)} pairs, run in turn and in alternating order. The ratio is the median "
               "(range) of the ratios within the pairs.\n")
    table(out, ["measure", names[0], names[1], f"{names[1]} / {names[0]}", "load"], rows)


def traced(rep, out):
    flush_rows = []
    for callers, per in specs(rep, "appends"):
        n = callers * per
        rust, rl = rep.arm(f"traced-c{callers}-rust", lambda s: rust_traced(s, n))
        if not rl:
            continue
        blood, bl = rep.arm(f"traced-c{callers}-blood", lambda s: blood_traced(s, n))
        compare_rows(flush_rows, [callers], [("flush", "flush p50 ms"), ("group", "submits per group p50")],
                     rust, blood, (rl, bl))
    if flush_rows:
        out.append("## Flush time, from separate instrumented runs\n")
        out.append("**Instrumented runs, not the runs above.** Rust: the repo's evidence test, whose storage wrapper "
                   "times each group's flush. Blood: `open_traced`, threads mode. The Rust public API has no way "
                   "to time a flush, so the pipelined rows have no flush figure.\n")
        table(out, ["callers", "measure", "Rust", "Blood", "B/R", "load"], flush_rows)
    cost(rep, out, "cost-traced", "Cost of Blood's `open_traced`",
         "200 callers as threads.", ("untraced", "traced"))


def reads(rep, out):
    rows, facts = [], []
    for fx in ("large", "small"):
        path = os.path.join(rep.raw, f"fixture-read-{fx}.frames")
        if not os.path.exists(path):
            continue
        try:
            f = line_starting(text(path), "FRAMES ")
            facts.append([fx, f"{int(f['records']):,}", f["segments"], f"{int(f['groups']):,}", f["per_group_min"],
                          f["per_group_p50"], f["per_group_max"], f["frame_bytes_per_record"],
                          f["file_bytes_per_record"]])
        except ValueError as e:
            rep.failures.append(f"fixture-read-{fx}.frames: {e}")
        for pattern in ("scan", "random"):
            rust, rl = rep.arm(f"read-{fx}-{pattern}-rust", read_line)
            owned, ol = rep.arm(f"read-{fx}-{pattern}-owned", read_line)
            batch, bl = rep.arm(f"read-{fx}-{pattern}-batch", read_line)
            if not rl:
                continue
            for key, name in (("rate", "records/s"), ("p50", "call p50 µs"), ("p99", "call p99 µs")):
                r_text, r = cell(rust, key)
                o_text, o = cell(owned, key)
                b_text, _ = cell(batch, key)
                rows.append([fx, pattern, name, r_text, o_text, ratio(o, r), b_text, load_cell(rl, ol, bl)])
    if not rows:
        return
    out.append("## Reads\n")
    out.append(f"Two sealed logs built by Rust, 1,000 streams, one reader, batch 64, {rep.params['read_seconds']} s "
               "per run. **B/R compares owned records on both sides.** Each record's offset and payload length are "
               "checked on every side, outside the call time. Read cost depends on the frame size:\n")
    table(out, ["fixture", "records", "segments", "frames", "records per frame min", "median", "max",
                "frame bytes per record", "file bytes per record"], facts)
    table(out, ["fixture", "pattern", "measure", "Rust owned", "Blood owned", "B/R", "Blood reused batch", "load"],
          rows)
    out.append("The reused-batch column has no Rust figure: the Rust API (`LogReader`, `SegmentLog`) has only `read` "
               "and `read_within`, which return owned records. It has no borrowing or reusing read.\n")
    out.append("In a scan, most calls take records from a frame that is already loaded, and a few load the next "
               "one, so compare records/s before call p50.\n")
    out.append("B/R within one fixture compares like with like. The two fixtures also differ in records and "
               "segments, so large against small is not the effect of frame size alone.\n")
    for fx in ("large", "small"):
        unchanged(rep, out, f"read-{fx}")


def opens(rep, out):
    arms = [("writer open", rep.arm("open-writer-rust", lambda s: blood_open(s, "writer_open")),
             rep.arm("open-writer-blood", lambda s: blood_open(s, "writer_open"))),
            ("sealed-reader open", rep.arm("open-reader-rust", lambda s: blood_open(s, "reader_open")),
             rep.arm("open-reader-blood", lambda s: blood_open(s, "reader_open")))]
    if not any(rl or bl for _, (_, rl), (_, bl) in arms):
        return
    out.append("## Open, warm cache\n")
    out.append(f"One Rust-built log of {rep.params['open_segments']} sealed keyed segments of 64 MiB and a "
               f"4 MiB active one; {rep.params['opens']} opens per run. Only `open` is timed, with the same checks "
               "after it on both sides. The sealed-reader open is on an APFS clone of that log, then sealed. The "
               "figure is the median of each run's p50, with the range of those p50s.\n")
    rows = []
    for name, (rust, rl), (blood, bl) in arms:
        compare_rows(rows, [name], [("p50", "p50 ms")], rust, blood, (rl, bl))
    table(out, ["open", "measure", "Rust", "Blood", "B/R", "load"], rows)
    for name, (rust, _), (blood, _) in arms:
        for side, values in (("Rust", rust), ("Blood", blood)):
            if values:
                out.append(f"- {side} {name}: all opens {number(min(v['min'] for v in values))}–"
                           f"{number(max(v['max'] for v in values))} ms")
    out.append("")
    unchanged(rep, out, "open")


def unchanged(rep, out, name):
    before = os.path.join(rep.raw, f"fixture-{name}.before")
    after = os.path.join(rep.raw, f"fixture-{name}.after")
    if os.path.exists(before) and os.path.exists(after):
        same = text(before) == text(after)
        n = len(text(before).splitlines())
        out.append(f"Fixture check: {n} segment files; names and sizes "
                   + ("unchanged by the runs.\n" if same else "**CHANGED during the runs** (raw/run/fixture-*).\n"))
        if not same:
            rep.failures.append(f"the {name} fixture changed during the runs")


DIFFERENCES = """## What both sides do the same

- **Ack time:** from just before the first `append` (`append_to`) of a built submit to the moment the caller has its answer. A retry after a full queue, and building the submit again for it, are inside.
- **Full queue:** `sched_yield`, then retry.
- **Percentiles:** nearest rank, the value at index ceil(n·p/100) − 1 of all samples of a run.
- **Rate:** records divided by the time from the start to the last answer (appends), or from the first call to the end of the last (reads). The appends' start is taken when every caller thread or task is ready, just before they are released.
- **Threads:** 2 MiB stacks.
- **Record bytes, read positions, checks and open checks** are the same.

## How the two sides still differ

**Appends**

1. **Pipelined callers are tasks in Blood.** Rust uses OS threads, Blood the same number of pool tasks, fewer than the pool's width. Rust waits for each `Pending` in the order of its submits and reads the clock after each. Blood takes the answers from a `Completions` inbox in batches and reads the clock once per batch, so an ack time can differ by the time it takes to go through a batch: up to some hundreds of µs with 2,500 callers in a thread, against tens of ms (reasoned, not measured).
2. **Flush time comes from different instrumentation.** Rust's covers its storage wrapper's call into real storage, Blood's covers `Fs.sync` alone. The wrapper adds microseconds to a flush of milliseconds (reasoned, not measured). Flush figures are from instrumented runs only, and there are none for the pipelined rows.
3. **Blood's threads each own a handle (`SegmentLog.share`), Rust's borrow one.** No call counts a reference on either side, so this costs nothing in the timed part (reasoned, not measured).

**Reads**

4. Nothing in what is measured. Both copy each record once into records that own their bytes.

**Open**

5. Nothing in what is measured.

The rate of appends includes each side's own work of building submits and checking answers, in its own language.
"""


def main():
    workdir = os.path.abspath(sys.argv[1])
    rep = Report(workdir)
    mode = rep.params["mode"]
    out = ["# segment-log: Rust against Blood\n"]
    if mode == "quick":
        out.append("**PROVISIONAL. This is a `quick` run: small counts, only there to check that the harness "
                   "works. Do not use these numbers for a speed claim.**\n")
    loads = [rep.load(t) for t in rep.order if not t.startswith(("fixture-", "warmup-"))]
    if loads and max(loads) > LOAD_LIMIT:
        over = sum(x > LOAD_LIMIT for x in loads)
        out.append(f"⚠ **The machine was not quiet: the 1-minute load was above {LOAD_LIMIT:g} before {over} of "
                   f"{len(loads)} measured runs (highest {max(loads):.1f}).** Rows marked ⚠ are affected. The load "
                   "includes the harness's own previous run, above all after 1,000 callers.\n")
    seconds = os.path.join(rep.raw, "seconds")
    out.append("## Conditions\n")
    out.extend("- " + l for l in text(os.path.join(workdir, "facts.txt")).splitlines())
    out.append(f"- run: mode {mode}, {rep.rounds} rounds per arm, alternated Rust then Blood"
               + (f", {text(seconds).strip()} s in all" if os.path.exists(seconds) else ", **not finished**"))
    out.append("- flush call: **both use `fcntl(F_FULLFSYNC)`** on macOS. Rust: `File::sync_data`. Blood: "
               "`std.sys.Fs.sync(file, .Stable)`. Blood's std falls back to plain `fsync` if the volume refuses "
               "the full flush (EINVAL or ENOTSUP); APFS accepts it. This is from the source, not traced at run "
               "time; similar flush p50s below support it.\n")
    if not os.path.exists(seconds):
        rep.failures.append("the run did not finish (see the output of run.sh)")
    body = []
    appends(rep, body)
    reads(rep, body)
    opens(rep, body)
    if rep.failures:
        out.append("## ⚠ Failures\n")
        out.extend("- " + f for f in rep.failures)
        out.append("")
    out.extend(body)
    out.append(DIFFERENCES)
    out.append("## Exact commands, in run order\n")
    out.append(f"Binaries: see raw/setup/binaries.sha256. Raw output, load and exit code of each: raw/run/<tag>.*\n")
    out.append("```")
    for tag in rep.order:
        out.append(f"# {tag}  (load {rep.load(tag):.1f}, rc {rep.rc(tag)})")
        out.append(text(os.path.join(rep.raw, tag + ".cmd")).strip())
    out.append("```")
    path = os.path.join(workdir, "report.md")
    with open(path, "w") as f:
        f.write("\n".join(out) + "\n")
    print(path, f"({len(rep.failures)} failures)")


if __name__ == "__main__":
    main()
