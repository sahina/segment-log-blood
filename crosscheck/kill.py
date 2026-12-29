#!/usr/bin/env python3
"""Kills the Blood writer with SIGKILL at random moments and checks what it had answered.

    kill.py [KILLS] [--seed N] [--referee PATH]

See crosscheck/README.md, "Kill check".
"""
import argparse, os, random, shutil, subprocess, sys, tempfile, time

CALLERS = 6
# A fresh log after this many kills keeps the dumps small.
KILLS_PER_LOG = 12
CROSSCHECK = os.path.dirname(os.path.abspath(__file__))


class Failed(Exception):
    pass


def records_in(lane, batch):
    return 1 + (lane + batch) % 3


def record(lane, batch, i):
    """The stream, key and payload of record I of a batch, as `killed.blood` makes them."""
    unit = "%d-%d-%d|" % (lane, batch, i)
    size = 20 + (lane * 7 + batch * 13 + i) % 200
    payload = (unit * (size // len(unit) + 1))[:size]
    return "caller-%d" % lane, "%d-%d-%d" % (lane, batch, i), payload


def run(args, ok=(0,)):
    done = subprocess.run(args, capture_output=True, text=True, timeout=120)
    if done.returncode not in ok:
        raise Failed("%s: exit %d: %s%s" % (" ".join(args), done.returncode, done.stdout[-500:], done.stderr[-500:]))
    return done.stdout


def segments(log):
    return [n for n in os.listdir(log) if n.endswith(".seg")] if os.path.isdir(log) else []


def parse(dump):
    """The records of a dump by offset: (revision, stream, key, payload)."""
    lines = dump.splitlines()
    found = []
    for line in lines[1:]:
        word, *rest = line.split()
        if word != "record":
            continue
        offset, revision, stream, key, _, payload = rest
        if int(offset) != len(found):
            raise Failed("offset %s after %d records" % (offset, len(found)))
        found.append((int(revision), *(bytes.fromhex(x).decode() for x in (stream, key, payload))))
    if lines[0] != "watermark %d" % len(found):
        raise Failed("%s with %d records" % (lines[0], len(found)))
    return found


class Log:
    def __init__(self, tools, root):
        self.tools, self.log = tools, os.path.join(root, "log")
        self.out = os.path.join(root, "out")
        # For each caller, the positions of each answered batch.
        self.answered = [[] for _ in range(CALLERS)]
        # For each caller, the positions of the unanswered batch that recovery kept, or None.
        self.kept = [None] * CALLERS
        self.watermark = 0

    def writer(self, roll_bytes, batches):
        firsts = [str(len(a)) for a in self.answered]
        return [self.tools["killed"], self.log, str(roll_bytes), str(batches), *firsts]

    def take(self, text, stats):
        """Checks the answers that a writer printed. A torn last line is no answer."""
        lines = text.split("\n")[:-1]
        if not lines:
            return
        word, mark = lines[0].split()
        if word != "open" or int(mark) != self.watermark:
            raise Failed("%r, and recovery had left %d records" % (lines[0], self.watermark))
        retried = set()
        for line in lines[1:]:
            word, lane, batch, *rest = line.split()
            lane, batch = int(lane), int(batch)
            if word != "a":
                raise Failed("a submit failed: " + line)
            if batch != len(self.answered[lane]):
                raise Failed("out of turn: " + line)
            deduplicated = rest[0] == "true"
            positions = [tuple(map(int, p.split(":"))) for p in rest[1:]]
            if len(positions) != records_in(lane, batch):
                raise Failed("another number of records: " + line)
            # Only a caller's first batch here can be in the log: the one whose outcome was unknown.
            kept = None if lane in retried else self.kept[lane]
            retried.add(lane)
            if deduplicated != (kept is not None):
                raise Failed("recovery kept %s, and the retry answered: %s" % (kept, line))
            if kept is not None and positions != kept:
                raise Failed("the log has it at %s: %s" % (kept, line))
            if kept is None and positions[0][0] < self.watermark:
                raise Failed("an offset that was taken: " + line)
            stats["answers"] += 1
            stats["retries answered deduplicated" if deduplicated else "batches appended"] += 1
            self.answered[lane].append(positions)

    def check(self, stats):
        """Recovers the log with Blood, and compares it with the answers and with Rust's recovery."""
        if not segments(self.log):
            if any(self.answered):
                raise Failed("there were answers, and there is no segment")
            return
        referee = self.tools["referee"]
        # `dump` recovers a copy of an unsealed log, so this is what Rust makes of the killed files.
        by_rust = run([referee, "dump", self.log])
        run(self.writer(1 << 26, 0)[:4])
        verified = run([referee, "verify", self.log]).splitlines()[-1]
        if verified != "findings 0 damaged false":
            raise Failed("verify: " + verified)
        for name, dump in (("the referee, after Blood's recovery", run([referee, "dump", self.log])),
                           ("Blood's dump", run([self.tools["dump"], self.log]))):
            if dump != by_rust:
                raise Failed(name + " differs from the referee's recovery of the killed log")
        found = parse(by_rust)
        by_stream = [[] for _ in range(CALLERS)]
        for offset, (revision, stream, key, payload) in enumerate(found):
            by_stream[int(stream.split("-")[1])].append((offset, revision, stream, key, payload))
        for lane in range(CALLERS):
            rest = by_stream[lane]
            at = 0
            batch = 0
            self.kept[lane] = None
            while at < len(rest):
                n = records_in(lane, batch)
                part = rest[at:at + n]
                if len(part) != n:
                    raise Failed("caller %d: batch %d is not whole" % (lane, batch))
                for i, (offset, revision, *got) in enumerate(part):
                    if tuple(got) != record(lane, batch, i) or revision != at + i or offset != part[0][0] + i:
                        raise Failed("caller %d: record %d of batch %d is another: %s" % (lane, i, batch, part[i]))
                positions = [(p[0], p[1]) for p in part]
                if batch < len(self.answered[lane]):
                    if positions != self.answered[lane][batch]:
                        raise Failed("caller %d: batch %d moved from %s to %s" % (lane, batch, self.answered[lane][batch], positions))
                elif batch == len(self.answered[lane]):
                    self.kept[lane] = positions
                else:
                    raise Failed("caller %d: batch %d was never submitted" % (lane, batch))
                at += n
                batch += 1
            if batch < len(self.answered[lane]):
                raise Failed("caller %d: %d batches were answered, %d are in the log" % (lane, len(self.answered[lane]), batch))
        self.watermark = len(found)

    def segment_count(self):
        return len(segments(self.log))


def session(log, rnd, kills, stats):
    for _ in range(kills):
        # Small segments, so that kills meet rolls.
        roll_bytes = rnd.choice([400, 4000, 40000, 1 << 26])
        # Some kills meet the open.
        delay = rnd.uniform(0, 0.02) if rnd.random() < 0.2 else rnd.uniform(0.02, 0.3)
        with open(log.out, "wb") as out, open(log.out + ".err", "wb") as err:
            child = subprocess.Popen(log.writer(roll_bytes, 1_000_000), stdout=out, stderr=err)
            time.sleep(delay)
            ended = child.poll()
            child.kill()
            child.wait()
        with open(log.out) as out, open(log.out + ".err") as err:
            text, said = out.read(), err.read()
        if ended is not None or said:
            raise Failed("the writer ended by itself: %s %s %s" % (ended, said, text[-300:]))
        stats["kills"] += 1
        stats["kills before the open ended"] += not text.startswith("open ")
        log.take(text, stats)
        log.check(stats)
        stats["unanswered batches that recovery kept"] += sum(k is not None for k in log.kept)
    # Every caller retries what it has no answer to.
    log.take(run(log.writer(1 << 26, 1)), stats)
    log.check(stats)
    stats["segments"] += log.segment_count()


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("kills", nargs="?", type=int, default=60)
    p.add_argument("--seed", type=int, default=random.randrange(1 << 32))
    p.add_argument("--referee", default=os.path.join(CROSSCHECK, "rust/target/release/segment-log-crosscheck"))
    args = p.parse_args()
    if not os.path.isfile(args.referee):
        sys.exit("no referee at %s; build it (see crosscheck/README.md) or give --referee" % args.referee)
    blood = shutil.which("blood") or os.path.expanduser("~/.blood/bin/blood")
    started = time.time()
    work = tempfile.mkdtemp(prefix="segment-log-kill.")
    tools = {"referee": os.path.abspath(args.referee)}
    for name in ("killed", "dump"):
        tools[name] = os.path.join(work, name)
        subprocess.run([blood, "build", "--release", "segment_log_tools.%s.main" % name, "-o", tools[name]],
                       cwd=os.path.dirname(CROSSCHECK), check=True, stdout=subprocess.DEVNULL)
    print("seed %d, %d kills" % (args.seed, args.kills), flush=True)
    rnd = random.Random(args.seed)
    stats = dict.fromkeys(["kills", "kills before the open ended", "answers", "batches appended",
                           "retries answered deduplicated", "unanswered batches that recovery kept", "segments"], 0)
    try:
        for number, first in enumerate(range(0, args.kills, KILLS_PER_LOG)):
            root = os.path.join(work, "log%d" % number)
            os.mkdir(root)
            session(Log(tools, root), rnd, min(KILLS_PER_LOG, args.kills - first), stats)
            shutil.rmtree(root)
        if not stats["answers"]:
            raise Failed("no answer was seen, so nothing was checked")
    except Failed as failed:
        print("FAILED: %s\nThe log is kept under %s" % (failed, work))
        sys.exit(1)
    for name, n in stats.items():
        print("%7d %s" % (n, name))
    print("passed in %d s" % (time.time() - started))
    shutil.rmtree(work)


if __name__ == "__main__":
    main()
