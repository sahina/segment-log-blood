# Wrong frames with right CRCs

`log` is a small sealed log written by the Rust library: 5 opens, so 5 epochs and close frames, one roll and a seal.
The lock file is removed. `cases.txt` puts other frames in the place of some groups of segment 0. Their CRCs hold, and all
that comes after them stays where it was, so only the frames' own fields can tell.

Each case:

- `case NAME`.
- `put POSITION BYTES`: hex, where `.N.` stands for N zero bytes.
- `before`: reads of the log changed before it was opened. Every answer is Rust's.
- `after`: reads by a reader that was open, and had read offsets 1 and 75, when the file changed, with a window of 100 bytes.

A read is `FROM[..LAST][:MAX[:BYTES]]=ANSWER`: at most MAX records (1 if not given) from FROM, and then the same from each
offset up to LAST. A `~` before it means that offset 1 is read before each one, so that the reader does not go on from the
last one. The answer is `ok` for the records of the unchanged log, `@POSITION` for a refusal that names segment 0 and this
position, or else the CRC-32 of other records.

An answer with `!` differs from Rust's. Rust checks the headers up to the next frame of its table, or compares with its
own list of groups, before it returns a record; this reader checks what it goes through. So one can refuse healthy records
that the other returns, when a header is changed after open. Where a number has a `!`, the
records are of a put-in group that is whole and in its place, but whose epoch is wrong next to a frame that this read did not
go through: a reader that starts at a kept frame, or goes on from the last one, does not know the epochs before it.
