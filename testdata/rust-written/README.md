# Sealed logs written by the Rust library

Made by the referee (`crosscheck/rust`): `write DIR <params> --seal`; `NAME.dump` is `expect <params>`.
The lock file is removed. `golden-v*.dump` is `dump` of `testdata/format-v*/sealed`.

| Log | Parameters | Write only |
|---|---|---|
| keyed | `--seed 11 --records 60 --streams 3 --payload-len 20 --keyed --per-submit 4` | `--roll-bytes 1024` |
| unkeyed | `--seed 12 --records 80 --streams 2 --payload-len 30` | `--roll-bytes 2048` |
| many-segments | `--seed 13 --records 120 --streams 40 --payload-len 8 --per-submit 3` | `--roll-bytes 512` |
| empty | `--seed 14 --records 0 --streams 1 --payload-len 1` | |
