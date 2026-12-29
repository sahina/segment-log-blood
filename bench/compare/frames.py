#!/usr/bin/env python3
"""Usage: frames.py LOGDIR. Prints one FRAMES line about the group frames on disk (docs format.md).

A group is one flush, so the records of a group frame are the submits of that group when each submit
holds one record. The file is read after the run, so nothing is added to the timed path, and both
sides are counted by the same code."""
import os
import struct
import sys

HEADER, ENVELOPE, BODY_HEADER, MAX_BODY, GROUP = 64, 8, 24, 16 * 1024 * 1024, 1


def groups(path):
    """(records, frame bytes) of each group frame."""
    size = os.path.getsize(path)
    with open(path, "rb") as f:
        if f.read(4) != b"SGLG":
            raise ValueError(f"{path}: not a segment")
        at = HEADER
        while at + ENVELOPE + BODY_HEADER <= size:
            f.seek(at)
            head = f.read(ENVELOPE + BODY_HEADER)
            body = struct.unpack_from("<I", head)[0]
            # A zero-filled tail ends the scan.
            if not BODY_HEADER <= body <= MAX_BODY or at + ENVELOPE + body > size:
                return
            if head[ENVELOPE] == GROUP:
                yield struct.unpack_from("<I", head, ENVELOPE + 20)[0], ENVELOPE + body
            at += ENVELOPE + body


def at(sorted_values, percent):
    return sorted_values[-(-len(sorted_values) * percent // 100) - 1]


def main():
    log = sys.argv[1]
    names = sorted(n for n in os.listdir(log) if n.endswith(".seg"))
    found = [g for n in names for g in groups(os.path.join(log, n))]
    if not found:
        sys.exit(f"{log}: no group frame")
    records = sorted(r for r, _ in found)
    total = sum(records)
    file_bytes = sum(os.path.getsize(os.path.join(log, n)) for n in names)
    print(f"FRAMES segments={len(names)} groups={len(found)} records={total} "
          f"per_group_min={records[0]} per_group_p50={at(records, 50)} per_group_max={records[-1]} "
          f"frame_bytes_per_record={sum(b for _, b in found) / total:.1f} "
          f"file_bytes_per_record={file_bytes / total:.1f}")


if __name__ == "__main__":
    main()
