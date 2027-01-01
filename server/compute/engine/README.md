# Code Mode standard profile trial

The Linux trial starts a new process for each case. The child starts with empty
environment and pipes for input and output. It checks the artifact and program
SHA-256 digests, validates the header order and counts the records with the
[strict paging reader](../../src/munarium-core/src/evidence_csv.rs). A mismatch
stops the run. The host indexes the records, copies the original CSV bytes once
into WebAssembly and releases its input buffer. The guest decodes a cell when
the program reads it. Each row is a frozen object with no prototype. All rows
share one layout of names. A row keeps the values that the program read from it
and no others, so work and memory follow the cells in use and not the width.

## Versions and limits

The [guest image build](../guest/Dockerfile) pins QuickJS-ng 0.19.0 (MIT),
WASI SDK 35 and the source helper image. The import-free guest occupies
1,025,089 bytes, SHA-256
`ab87982066d5f6a9120c04ec04d62bf06df5fffefeabb08252b40c76bab5450a`.
An independent build without the cache reproduced those bytes.
See the [third-party notices](../guest/THIRD-PARTY-NOTICES.txt).
Wasmtime 52.0.1 precompiles that module for the target at build time.
Each process loads a fresh instance with fixed NaN handling, SIMD disabled,
a fixed seed and 128 MiB of linear memory allocated and touched before input.

| Resource | Limit |
| --- | ---: |
| CSV bytes | 33,554,432 |
| Data records | 100,000 |
| Columns | 65,536 within a 1 MiB Open message |
| Program | 8,192 UTF-8 bytes |
| Canonical result | 32,768 UTF-8 bytes |
| Error text | 1,024 UTF-8 bytes |
| Nested JSON containers | 64 |
| Interpreter stack | 512 KiB |
| Wasm stack | 8 MiB on a 12 MiB thread stack |
| Child memory | 256 MiB |
| Child address space | 1 GiB |
| Deadline including preparation | 10 seconds |
| Base fuel | 1,000,000,000 |
| Fuel per received CSV byte | 256 |
| Fuel at maximum size | 9,589,934,592 |

The engine enables no new privileges, disables dumps, closes descriptors above
1 and sets hard limits on core size, file size, CPU time, data memory and
address space.
The container enforces resident memory. The engine waits for both internal
threads to finish starting before installing a syscall allowlist across all
three threads. The trial checks the additional seccomp filter on each thread
before handing over input. The child cannot open a file, create a socket or
process, or make an executable mapping after preparation. The kernel's limit on
data memory does not count shared mappings and mappings that grow like a stack,
so the allowlist refuses both. It does not count page tables either, and a page
that is only read can cost one of 4 KiB. The limit on address space keeps them
small for one large mapping, but not for single pages that lie far apart. The
supervisor must therefore count them as well. The handlers for a fault in native
code restore
the default action with `rt_sigaction`. That call ends the process, so a fault
ends the run at once as `compute-unavailable` and not at the deadline. Native
code gains no call from this. A per-run epoch
interrupt backs up the deterministic fuel budget. The supervisor must enforce
the whole process deadline, discard late output and reject a signalled child
even if it already wrote a response.

With the same worker version, input and limits, compare the SHA-256 of the
canonical result or the name of the program limit. A wall timeout or a lost
worker remains an infrastructure failure. Repeatable JavaScript arithmetic
still has ordinary binary floating-point rounding and the safe-integer range
of Number. Keep identifiers as text and use scaled integers where exact
decimal arithmetic is required.

## Reproduce the checks

From `server/compute` on Linux AMD64, build the release trial. Its parent
process forks a fresh executable per check and inspects the child's
`VmHWM` while the child is still alive. Both `getrusage` and `wait4` may
include the pre-exec peak. In a control, a child with only about 10 MiB of
resident memory reported more than 400 MiB after starting from a large parent.

```sh
cargo test --locked --release -p engine --lib
cargo test --locked --release -p engine --test trial --no-run
```

Copy the executable Cargo prints to a private directory as `trial`, beside
[repeat.sh](tests/repeat.sh). The trial uses Linux with `close_range` and
`Seccomp_filters` in procfs. Run in an ordinary container from that directory.

```sh
image=rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d
run_trial() {
    mem=$1 pids=$2 cpus=$3
    shift 3
    docker run --rm --user 65532:65532 --network none --read-only \
        --cap-drop ALL --security-opt no-new-privileges \
        --memory "$mem" --memory-swap "$mem" --pids-limit "$pids" --cpus "$cpus" \
        -v "$PWD:/trial:ro" "$image" "$@"
}
run_trial 256m 16 0.5 /trial/trial
run_trial 256m 16 0.5 sh /trial/repeat.sh repeat /trial/trial
run_trial 1200m 64 2 sh /trial/repeat.sh stress /trial/trial
```

Run the repeat command in two containers, retaining each with `--name` and
omitting `--rm`. After each exits, use `docker start -a` to run it again,
then remove the containers. To rebuild the guest separately, use
`docker build --no-cache --platform linux/amd64 -o /tmp/guest guest`
and compare the output with `guest/guest.wasm`.

## Results

On Linux AMD64 under Docker, the reference was half a logical processor of
an AMD Ryzen Threadripper PRO 5975WX per run. This is the slowest allocation
qualified here. It does not predict performance on an arbitrary CPU.
The half-CPU trial used 256 MiB, a read-only filesystem, no network or
capabilities, user 65532, no new privileges and the default Docker seccomp
profile in addition to the child filter.

All four sets of 100 worked examples and 100 endless loops on two containers
before and after restart agreed. The worked example used 4,694,705 fuel and
returned `{"east":1,"west":2}`. Its program SHA-256 was
`60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42`
and its RFC 8785 result SHA-256 was
`9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336`.
Every endless loop reached the work limit at 1,000,019,456 fuel.

In the startup control, glibc thread registration sometimes raced the syscall
filter. Five of 400 starts died by signal 11. In a diagnostic build all 12
signals in 500 runs coincided with a failed rseq registration. Waiting for
both threads before installing the unchanged filter gave 1,000 successful
starts with four children running concurrently. The unit test
`stalled_thread_is_a_worker_failure` checks that a missing startup message
fails preparation. The parent must still check the exit status even after
reading a complete reply.

The quarter-CPU test failed. A quarter processor was insufficient for reads spread over 64 MiB. An early
timer that excluded preparation let the case run for 10,200 ms. With the
corrected timer it returned compute-timeout without a result at 10,110 ms,
having used 7,992,425,341 fuel. The supervisor's wall deadline also covers
startup, scheduling delay and final output. The same case took 6,119 ms and
reached the work limit on half a processor in the original qualification.

## Work per table

The [fixture generator and programs](tests/trial/limits.rs) use the following data.
The full tables contain 100,000 data rows and exactly 32 MiB. The grouping
program sums one numeric field by region. The analysis filters active records,
groups by region, sorts numbers for the median and counts distinct values.
The last cell pads each record. Additional fields have two characters through
40 columns and one character at larger widths.

The ratio of budget to measured fuel for grouping was 9.1 at every width from
four to 160 columns. For the analysis it was 6.0. Sorting 100,000 strings and
converting both operands inside each comparison exhausted the budget.
Converting each cell once, before sorting, succeeded.

## Tables with many columns

The cases in [wide.rs](tests/trial/wide.rs) fill 32 MiB with up to 100,000 rows
of 10 to 65,536 columns. The columns in use are the first, the middle or the
last ones. The table gives the least reserve and the longest time at any of
these widths and places. The cases fail if less than a factor of 3 remains,
2.5 for `Object.keys` in each row and 1.5 for the set of names.

| Program | Budget to fuel | Time (ms) |
| --- | ---: | ---: |
| Group over two columns | 7.0 | 900 |
| Analysis over four columns | 5.0 | 1,074 |
| Keep 100,000 rows of 300 columns, then read three cells of each | 5.0 | 875 |
| The same after one row of which every cell was read | 5.5 | 817 |
| Sort 100,000 rows of 300 columns by one, converted once | 4.3 | 896 |
| `name in r` twice in each row, 10 columns in 12 MB | 6.2 | 486 |
| The same, 300 columns | 13.1 | 540 |
| `Object.keys(r)` in each row, 10 columns in 12 MB | 5.1 | 512 |
| The same, 300 columns | 2.7 | 1,786 |
| Add each name of `Object.keys(r)` to a set in each row, 10 columns in 12 MB | 1.8 | 1,002 |

The names are kept once for the table. `Object.keys(r)` still makes a new array
for each row, and a loop over it is work for each column of each row. At 300
columns and 100,000 rows such a loop exhausts the budget. Take the names once
from the first row instead.

The guest finds a cell from the nearest place it already knows in the record.
It counts separators eight bytes at a time and notes every 32nd cell, so a
later read scans at most 32 cells again. A read near the end of a long record
therefore costs more than one near its start.

### Reading every cell

A full pass over a table with very many cells is the limit that remains. The
budget grows with the bytes of a table, so short cells are the hard case. A
table of 32 MiB holds at most 16.7 million cells of one character. The second
column shows how many of them one pass completed in 100,000 rows, unless it
names another number. "All" is 168 columns and 99,862 rows. With more cells the
run ends with `program-limit` and the limit `work`. The last column shows the
least number of characters in each cell with which 168 columns fit at 32 MiB.

| One pass over every cell | One-character cells | Cell length |
| --- | --- | ---: |
| The length of `Object.values(r)` | all, factor 3.74 | 1 |
| `Object.values(r).includes(text)` | all, factor 1.82 | 1 |
| `Object.values(r).join()` | all, factor 1.11 | 1 |
| `for (const v of Object.values(r))`, counting the nulls | all, factor 1.18 | 1 |
| The same, counting the cells that are not null | all, factor 1.03 | 1 |
| `r[name]` with the names taken once, counting the nulls | all, factor 1.01 | 1 |
| The same, counting the cells that are not null | 14.8 million | 2 |
| `for (const name in r)` and `r[name]` | 13.6 million | 2 |
| `r[names[i]]` with an index | 7.6 million | 5 |
| `{...r}` | 5.0 million | 7 |
| `Object.entries(r)` | 1.9 million | 17 |
| `JSON.stringify(r)` | 0.34 million in 1,000 rows | 24 |

An empty cell adds only its separator, one byte and 256 fuel. Object.values and
the length of its result took all 33.5 million cells of 335 empty columns with
a factor of 1.8. In 10,000 rows, a loop over the values completed 4.2 million
empty cells and `r[name]` completed 2.7 million. The cases `columns index v 168`
and `columns names empty 335` are beyond these limits and end with
`program-limit`. More work for each cell lowers them all.

A value that a row keeps takes eight bytes and its text. Keeping every cell of
100,000 rows of 300 columns exhausts the memory. Keep the values that are needed,
or keep the rows and read a few columns.

## Large tables

The large setting uses the same guest code, work formula and system calls with
other amounts. An operator has to turn it on. See the
[worker's guide](../worker/README.md#large-tables).

| Resource | Limit |
| --- | ---: |
| CSV bytes | 268,435,456 |
| Data records | 1,000,000 |
| Linear memory | 512 MiB |
| Child memory | 1 GiB |
| Child address space | 2 GiB |
| Deadline including preparation | 30 seconds |
| Fuel at maximum size | 69,719,476,736 |

WebAssembly fixes the size of its memory in the module, so the build makes a
second one, `guest-large.wasm`, from the same compiled guest. It also occupies
1,025,089 bytes, SHA-256
`33fce3315b2ed7538210f3ad3c4c672448166026005d615ede1ed137527cdd2f`.
The standard module keeps its bytes.

The [large cases](tests/trial/large.rs) run only if the filter begins with
`large`, because they need a container of 1 GiB:

```sh
run_trial 1g 16 1 /trial/trial large
```

All 31 cases passed with one logical processor of the same model as in the
results above, while another container compiled. A full table took 2.7 seconds
to group and 3.4 seconds to analyze, with 15 and 25 percent of the work limit.
Resident memory reached 792 MiB, because the table exists twice while it is
copied into the guest.

The slowest mix for its work needed 21.8 of the 30 seconds to reach the work
limit. On half a processor it ended after 30.1 seconds as compute-timeout.
One processor is therefore the least amount for this setting.

<details>
<summary>All large cases at one processor</summary>

| Case | Outcome | Fuel | Time (ms) | Peak RSS (KiB) |
| --- | --- | ---: | ---: | ---: |
| worked example | success  | 4694705 | 567 | 536496 |
| full group | success  | 10492874979 | 2742 | 806680 |
| full group 100 | success  | 10485075404 | 2808 | 806640 |
| full analysis | success  | 17091613334 | 3387 | 806756 |
| full analysis 100 | success  | 17061365504 | 3453 | 806644 |
| full keep once | success  | 6016794612 | 2003 | 806600 |
| full convert once | success  | 22004721874 | 3847 | 806680 |
| full loop | ProgramLimit work | 69719476736 | 9475 | 806968 |
| full sort | ProgramLimit work | 69719476736 | 10098 | 806576 |
| full strings | ProgramLimit work | 69719476736 | 11450 | 806624 |
| full reads | ProgramLimit work | 69719476736 | 21782 | 806728 |
| full epoch | ComputeTimeout | 16762350030 | 3064 | 806936 |
| full retain | ProgramLimit memory | 19668170148 | 4412 | 806756 |
| full grow | ProgramLimit memory | 265192556 | 950 | 806752 |
| full extra byte | EvidenceNotComputable table_bytes | 0 | 644 | 798784 |
| extra row | EvidenceNotComputable rows | 0 | 338 | 542016 |
| buffer | success  | 423575018 | 366 | 536456 |
| buffer above | ProgramLimit memory | 3956280 | 345 | 536532 |
| deadline | ComputeTimeout | 0 | 328 | 536428 |
| program at limit | success  | 4232201 | 337 | 536588 |
| program above limit | ProgramLimit program_bytes | 0 | 329 | 536644 |
| wrong table hash | EvidenceHashMismatch | 0 | 325 | 536472 |
| columns group last 300 | success  | 11808315456 | 2619 | 810908 |
| columns analysis last 300 | success  | 17784580144 | 3345 | 810680 |
| columns keep-after last 300 | success  | 15010691772 | 3131 | 810688 |
| columns sort last 300 | success  | 21174661020 | 3723 | 810636 |
| columns group last 65536 | success  | 3737858657 | 1329 | 807364 |
| columns count empty 335 | success  | 43458809111 | 8632 | 804908 |
| columns values vwx 84 | success  | 60722309990 | 10576 | 804960 |
| columns names vwx 84 | success  | 60881370445 | 10890 | 805904 |
| columns agree 9 300 | success  | 570238891 | 410 | 536516 |

</details>

## ARM64

The release build also cross-compiled to an ELF64 AArch64 executable using
the Rust target `aarch64-unknown-linux-gnu`, the GNU cross compiler and
`--features wasmtime/all-arch` for ahead-of-time compilation. ARM64 was
built only. No timing or runtime qualification is claimed for it. Kubernetes
qualification under the Restricted policy remains outstanding and must
pass before enabling the tool.

## Measurements

All 270 checks passed. The slowest mix was the same spread read, at 5,987 ms
in this run.

Each line is one fresh child on the reference CPU allocation. Time includes
preparation and construction of the synthetic input. Peak RSS comes from
Linux `VmHWM` in KiB. The separate linear allocation is fixed at 128 MiB.
The short deadline checks distinguish a refusal before execution from an
epoch interrupt after work began. The full set checks the kind and name of
each limit, the worked example digests and the exact work budget on exhaustion.

<details>
<summary>All cases at half a processor</summary>

| Case | Outcome | Fuel | Time (ms) | Peak RSS (KiB) |
| --- | --- | ---: | ---: | ---: |
| worked example | success | 4694705 | 399 | 143092 |
| form / comma | ProgramInvalid | 3927476 | 187 | 143092 |
| form / joined | ProgramInvalid | 3936091 | 191 | 143096 |
| form / call | ProgramInvalid | 3929759 | 188 | 143092 |
| form / function | ProgramInvalid | 3926659 | 188 | 143076 |
| form / class | ProgramInvalid | 3927120 | 140 | 143096 |
| form / zero parameters | ProgramInvalid | 3931273 | 126 | 143140 |
| form / two parameters | ProgramInvalid | 3940454 | 187 | 143008 |
| form / rest | ProgramInvalid | 3937594 | 189 | 143032 |
| form / async | ProgramInvalid | 3926595 | 187 | 143104 |
| form / nested async | ProgramInvalid | 3940794 | 136 | 143004 |
| form / nested generator | ProgramInvalid | 3938624 | 196 | 143104 |
| form / generator method | ProgramInvalid | 3944461 | 179 | 143108 |
| form / await | ProgramInvalid | 3932273 | 188 | 145144 |
| form / import call | ProgramInvalid | 3931027 | 190 | 142992 |
| form / import meta | ProgramInvalid | 3931027 | 188 | 143180 |
| form / import | ProgramInvalid | 3926619 | 192 | 143012 |
| form / export | ProgramInvalid | 3926619 | 138 | 143100 |
| form / empty | ProgramInvalid | 3926424 | 188 | 143008 |
| form / two statements | ProgramInvalid | 3936872 | 181 | 145224 |
| form / not run before the check | ProgramInvalid | 3929845 | 193 | 143112 |
| parameter named async | success | 3951312 | 178 | 143120 |
| comments around | success | 3952268 | 140 | 143084 |
| write to a row | ProgramFailed | 4557499 | 138 | 143084 |
| new property on a row | ProgramFailed | 4546540 | 189 | 143160 |
| write to rows | ProgramFailed | 3964186 | 263 | 143184 |
| undeclared name | ProgramFailed | 3965975 | 140 | 143020 |
| this is undefined | success | 3983551 | 141 | 143092 |
| absent / eval | success | 3952558 | 136 | 143092 |
| absent / Function | success | 3952684 | 130 | 143104 |
| absent / Date | success | 3952537 | 195 | 143024 |
| absent / WeakRef | success | 3952818 | 189 | 143144 |
| absent / FinalizationRegistry | success | 3954605 | 192 | 143100 |
| absent / Promise | success | 3952817 | 193 | 143104 |
| absent / Atomics | success | 3952841 | 179 | 143024 |
| absent / SharedArrayBuffer | success | 3954589 | 195 | 142996 |
| absent / performance | success | 3952994 | 141 | 143016 |
| absent / setTimeout | success | 3953710 | 128 | 143096 |
| absent / queueMicrotask | success | 3953224 | 191 | 142988 |
| absent / Intl | success | 3953186 | 188 | 143168 |
| absent / WebAssembly | success | 3953759 | 187 | 143080 |
| absent / require | success | 3953470 | 189 | 143092 |
| absent / process | success | 3953426 | 138 | 143020 |
| absent / std | success | 3953223 | 128 | 143020 |
| absent / os | success | 3953103 | 189 | 143072 |
| absent / print | success | 3953310 | 189 | 143068 |
| absent / console | success | 3953426 | 211 | 143364 |
| absent / globalThis.gc | success | 3955774 | 186 | 143100 |
| absent / Math.random | success | 3955127 | 195 | 143092 |
| code from text through arrow | ProgramFailed | 3979083 | 196 | 143056 |
| code from text through prototype of arrow | ProgramFailed | 3986744 | 198 | 143012 |
| code from text through method | ProgramFailed | 3968681 | 198 | 143100 |
| code from text through prototype of method | ProgramFailed | 3976235 | 191 | 143088 |
| code from text through class | ProgramFailed | 4000172 | 197 | 143172 |
| code from text through prototype of class | ProgramFailed | 4006174 | 199 | 145052 |
| code from text through rows method | ProgramFailed | 3966501 | 188 | 145244 |
| code from text through prototype of rows method | ProgramFailed | 3974322 | 186 | 143132 |
| locale methods | success | 4069461 | 192 | 143196 |
| rows members | success | 4043892 | 137 | 143076 |
| at edges | success | 4595043 | 187 | 143136 |
| iterate twice | success | 4639444 | 194 | 143096 |
| methods | success | 4883503 | 192 | 143096 |
| column names are data | success | 4633215 | 180 | 143092 |
| cells | success | 4603803 | 201 | 143120 |
| result / undefined | ProgramFailed | 3945243 | 182 | 143092 |
| result / no return | ProgramFailed | 3939702 | 191 | 143100 |
| result / Map | ProgramFailed | 3974849 | 190 | 143036 |
| result / Set | ProgramFailed | 3963636 | 142 | 143184 |
| result / NaN | ProgramFailed | 3948204 | 139 | 143016 |
| result / nested infinity | ProgramFailed | 3977082 | 178 | 143044 |
| result / nested undefined | ProgramFailed | 3963981 | 192 | 143040 |
| result / function | ProgramFailed | 3956863 | 193 | 145120 |
| result / symbol | ProgramFailed | 3951392 | 194 | 143024 |
| result / bigint | ProgramFailed | 3942615 | 188 | 143192 |
| result / hole | ProgramFailed | 3957853 | 194 | 143024 |
| result / rows itself | ProgramFailed | 3963329 | 188 | 143104 |
| result / regexp | ProgramFailed | 3949842 | 195 | 143048 |
| result / half a character | ProgramFailed | 3954670 | 139 | 143088 |
| result / half a character in a key | ProgramFailed | 3979503 | 195 | 143096 |
| result / cycle | ProgramFailed | 3970762 | 178 | 143076 |
| depth 64 | success | 4202934 | 189 | 143100 |
| depth 65 | ProgramFailed | 4185472 | 186 | 143168 |
| same object twice is no cycle | success | 3982137 | 186 | 143088 |
| numbers | success | 5176618 | 139 | 143028 |
| key order by UTF-16 | success | 4082445 | 190 | 143168 |
| output 32768 | success | 9776580 | 189 | 143092 |
| output 32769 | ProgramLimit output | 9743649 | 186 | 143016 |
| syntax position | ProgramInvalid | 3936474 | 196 | 143112 |
| throw on line 1 | ProgramFailed | 3959462 | 181 | 143092 |
| throw after non-ASCII | ProgramFailed | 3966406 | 190 | 143224 |
| message of one million | ProgramFailed | 98152918 | 201 | 143020 |
| thrown value with a loop in message | ProgramFailed | 3976602 | 138 | 142992 |
| thrown value with a loop in toString | ProgramFailed | 3974547 | 139 | 143032 |
| thrown proxy | ProgramFailed | 4008222 | 195 | 143092 |
| thrown text | ProgramFailed | 3947512 | 180 | 143172 |
| thrown plain object | ProgramFailed | 3958234 | 190 | 143092 |
| thrown subclass | ProgramFailed | 4006600 | 195 | 145152 |
| error name kept | ProgramFailed | 3955473 | 188 | 143012 |
| result / accessor | ProgramFailed | 3980098 | 203 | 143068 |
| result / proxy | ProgramFailed | 3983433 | 177 | 142988 |
| thrown null | ProgramFailed | 3945588 | 140 | 143112 |
| work / endless | ProgramLimit work | 1000019456 | 418 | 143044 |
| work / regular expression | ProgramLimit work | 1000019456 | 418 | 143112 |
| work / copy | ProgramLimit work | 1000019456 | 482 | 143216 |
| work / fill | ProgramLimit work | 1000019456 | 366 | 143032 |
| work / copyWithin | ProgramLimit work | 1000019456 | 303 | 142940 |
| work / catch in a loop | ProgramLimit work | 1000019456 | 421 | 143020 |
| work / sort comparison | ProgramLimit work | 1000019456 | 404 | 143004 |
| memory / array | ProgramLimit work | 1000019456 | 566 | 143000 |
| memory / caught | ProgramLimit work | 1000019456 | 587 | 145128 |
| memory / buffer | ProgramLimit memory | 134815417 | 214 | 143020 |
| text that triples | ProgramFailed | 4054635 | 177 | 143028 |
| memory / recursion | ProgramLimit memory | 4727101 | 200 | 144424 |
| memory / deep JSON.parse | ProgramLimit memory | 90293389 | 199 | 151328 |
| header order | EvidenceIncomplete | 0 | 188 | 143012 |
| row count | EvidenceIncomplete | 0 | 210 | 145108 |
| malformed | EvidenceNotComputable | 0 | 181 | 143260 |
| duplicate names | EvidenceNotComputable | 0 | 202 | 143124 |
| prototype graph | success | 45382674 | 187 | 142988 |
| allowed globals | success | 4429590 | 140 | 143176 |
| full group | success | 1053461181 | 645 | 176428 |
| full analysis | success | 1591599613 | 809 | 176452 |
| full group 10 | success | 1052374396 | 688 | 176600 |
| full group 40 | success | 1053935706 | 709 | 176424 |
| full group 100 | success | 1053761336 | 685 | 176472 |
| full group 131 | success | 1053308990 | 711 | 176452 |
| full group 132 | success | 1053310512 | 684 | 176556 |
| full group 160 | success | 1053761365 | 690 | 176516 |
| full analysis 10 | success | 1590614749 | 806 | 176396 |
| full analysis 40 | success | 1593529335 | 790 | 176376 |
| recursion 1000 | success | 4786354 | 190 | 145452 |
| full epoch | ComputeTimeout | 2879116364 | 1017 | 176572 |
| full sort | ProgramLimit work | 9589934592 | 2786 | 176628 |
| full convert once | success | 1991146065 | 823 | 176624 |
| full keep once | success | 579625853 | 516 | 176452 |
| full division | ProgramLimit work | 9589934592 | 2626 | 176656 |
| full reads | ProgramLimit work | 9589934592 | 5987 | 176500 |
| full bulk | ProgramLimit work | 9589934592 | 1574 | 176504 |
| full strings | ProgramLimit work | 9589934592 | 3199 | 176444 |
| full loop | ProgramLimit work | 9589934592 | 2696 | 176504 |
| full copy | ProgramLimit work | 9589934592 | 3199 | 176532 |
| full retain | ProgramLimit memory | 7263740266 | 2971 | 176580 |
| full grow | ProgramLimit memory | 94640936 | 325 | 176432 |
| full extra byte | EvidenceNotComputable table_bytes | 0 | 271 | 175852 |
| extra row | EvidenceNotComputable rows | 0 | 134 | 143816 |
| wide table | success | 77940588 | 208 | 152168 |
| extra column | EvidenceNotComputable | 0 | 189 | 148768 |
| wrong table hash | EvidenceHashMismatch | 0 | 132 | 143116 |
| wrong program hash | ComputeUnavailable | 0 | 186 | 143120 |
| program at limit | success | 4232201 | 184 | 142972 |
| program above limit | ProgramLimit program_bytes | 0 | 123 | 143108 |
| deadline | ComputeTimeout | 0 | 131 | 143036 |
| bulk copy | success | 64148684 | 188 | 143044 |
| bulk fill | success | 64145369 | 190 | 143156 |
| columns group first 4 | success | 914814061 | 708 | 177176 |
| columns group first 10 | success | 914827687 | 705 | 177116 |
| columns analysis first 10 | success | 1483417866 | 883 | 177096 |
| columns group middle 10 | success | 1288026072 | 879 | 177316 |
| columns analysis middle 10 | success | 1850016200 | 1010 | 177096 |
| columns group last 10 | success | 1300925848 | 900 | 177204 |
| columns analysis last 10 | success | 1861565976 | 1074 | 177072 |
| columns group first 40 | success | 916185022 | 715 | 177268 |
| columns analysis first 40 | success | 1482625021 | 887 | 177176 |
| columns group middle 40 | success | 1320881939 | 873 | 177092 |
| columns analysis middle 40 | success | 1882721887 | 1019 | 177124 |
| columns group last 40 | success | 1199297724 | 731 | 177192 |
| columns analysis last 40 | success | 1757787600 | 907 | 177224 |
| columns group first 100 | success | 917114457 | 708 | 177332 |
| columns analysis first 100 | success | 1483550635 | 883 | 177104 |
| columns group middle 100 | success | 1207575315 | 705 | 177236 |
| columns analysis middle 100 | success | 1767411442 | 909 | 177256 |
| columns group last 100 | success | 1222975397 | 780 | 177212 |
| columns analysis last 100 | success | 1781661524 | 892 | 177092 |
| columns group first 132 | success | 916665607 | 692 | 177112 |
| columns analysis first 132 | success | 1484900016 | 820 | 177204 |
| columns group middle 132 | success | 1156725403 | 768 | 177252 |
| columns analysis middle 132 | success | 1718559761 | 896 | 177100 |
| columns group last 132 | success | 1241125292 | 720 | 179276 |
| columns analysis last 132 | success | 1801609650 | 968 | 177152 |
| columns group first 200 | success | 919582494 | 640 | 177116 |
| columns analysis first 200 | success | 1486916141 | 822 | 177300 |
| columns group middle 200 | success | 1158485301 | 694 | 177084 |
| columns analysis middle 200 | success | 1719218863 | 810 | 177180 |
| columns group last 200 | success | 1293689739 | 761 | 177232 |
| columns analysis last 200 | success | 1853073335 | 822 | 177152 |
| columns group first 300 | success | 918966730 | 676 | 177228 |
| columns analysis first 300 | success | 1486297939 | 813 | 177248 |
| columns group middle 300 | success | 1205720598 | 704 | 177220 |
| columns analysis middle 300 | success | 1768451756 | 881 | 177264 |
| columns group last 300 | success | 1365120473 | 692 | 177172 |
| columns analysis last 300 | success | 1924501613 | 803 | 177228 |
| columns group first 500 | success | 615472075 | 507 | 176840 |
| columns analysis first 500 | success | 979984764 | 660 | 176624 |
| columns group middle 500 | success | 886617800 | 597 | 176652 |
| columns analysis middle 500 | success | 1245538638 | 695 | 176676 |
| columns group last 500 | success | 1088461072 | 613 | 176840 |
| columns analysis last 500 | success | 1446483215 | 693 | 176648 |
| columns group first 1000 | success | 315406755 | 475 | 176316 |
| columns analysis first 1000 | success | 478519449 | 439 | 176392 |
| columns group middle 1000 | success | 555032209 | 478 | 176540 |
| columns analysis middle 1000 | success | 715906218 | 517 | 176376 |
| columns group last 1000 | success | 760534534 | 501 | 176488 |
| columns analysis last 1000 | success | 920957454 | 514 | 176360 |
| columns group first 2000 | success | 164838568 | 379 | 176552 |
| columns analysis first 2000 | success | 242606540 | 391 | 176488 |
| columns group middle 2000 | success | 389918922 | 400 | 176404 |
| columns analysis middle 2000 | success | 466416035 | 417 | 176536 |
| columns group last 2000 | success | 612868866 | 419 | 176568 |
| columns analysis last 2000 | success | 689307376 | 439 | 176540 |
| columns group first 5000 | success | 79126409 | 330 | 176608 |
| columns analysis first 5000 | success | 106810531 | 479 | 176572 |
| columns group middle 5000 | success | 300817801 | 397 | 176724 |
| columns analysis middle 5000 | success | 327938677 | 414 | 176764 |
| columns group last 5000 | success | 521898170 | 405 | 176664 |
| columns analysis last 5000 | success | 548928569 | 411 | 176596 |
| columns group first 65536 | success | 138789685 | 412 | 184444 |
| columns analysis first 65536 | success | 140297396 | 405 | 184440 |
| columns group middle 65536 | success | 357613193 | 420 | 184640 |
| columns analysis middle 65536 | success | 359046153 | 409 | 184532 |
| columns group last 65536 | success | 575747303 | 487 | 184560 |
| columns analysis last 65536 | success | 577211821 | 498 | 184608 |
| columns keep first 300 | success | 1414221023 | 790 | 177108 |
| columns keep-after first 300 | success | 1262483584 | 774 | 177264 |
| columns sort first 300 | success | 1815634656 | 829 | 177228 |
| columns keep last 300 | success | 1928874285 | 875 | 177256 |
| columns keep-after last 300 | success | 1734933188 | 817 | 177240 |
| columns sort last 300 | success | 2255188348 | 896 | 177248 |
| columns names v 168 | success | 9483478739 | 3367 | 208580 |
| columns values v 168 | success | 9295406970 | 3401 | 208476 |
| columns names v 5000 | success | 8718866993 | 3227 | 209164 |
| columns values v 5000 | success | 8318936915 | 3029 | 209296 |
| columns names vw 84 | success | 5994304302 | 2313 | 194068 |
| columns values vw 84 | success | 6000429876 | 2320 | 194632 |
| columns names vwx 84 | success | 7614374976 | 2899 | 208492 |
| columns values vwx 84 | success | 7595324274 | 2790 | 208916 |
| columns names "v" 84 | success | 5978609245 | 2310 | 208848 |
| columns values "v" 84 | success | 5984725428 | 2392 | 208704 |
| columns names é 84 | success | 5994304413 | 2413 | 194244 |
| columns values é 84 | success | 6000429987 | 2343 | 193516 |
| columns names éa 84 | success | 8973310680 | 2943 | 208588 |
| columns values éa 84 | success | 8954259978 | 2845 | 208932 |
| columns names 日 84 | success | 8771986872 | 2922 | 208736 |
| columns values 日 84 | success | 8752936170 | 2896 | 208632 |
| columns names 😀 84 | success | 7508422603 | 2495 | 208588 |
| columns values 😀 84 | success | 7493167768 | 2394 | 208860 |
| columns names """" 84 | success | 5582424188 | 2179 | 208672 |
| columns values """" 84 | success | 5587303546 | 2139 | 208804 |
| columns count empty 335 | success | 5429175888 | 2239 | 208708 |
| columns each "abcdefghi" 10 | success | 2256979931 | 1002 | 167128 |
| columns keys "abcdefghi" 10 | success | 799524159 | 512 | 167296 |
| columns present "abcdefghi" 10 | success | 655423666 | 486 | 167996 |
| columns keys empty 300 | success | 3255101737 | 1786 | 203372 |
| columns present empty 300 | success | 663563433 | 540 | 202452 |
| columns index v 168 | ProgramLimit work | 9589916672 | 3028 | 208684 |
| columns names empty 335 | ProgramLimit work | 9576400640 | 3272 | 210720 |
| columns rules small 7 | success | 5494865 | 204 | 143132 |
| columns agree 0 1 | success | 38886202 | 212 | 143168 |
| columns agree 1 2 | success | 51558680 | 200 | 143148 |
| columns agree 2 5 | success | 79586493 | 267 | 142972 |
| columns agree 3 31 | success | 402179885 | 329 | 143168 |
| columns agree 4 32 | success | 434602002 | 379 | 143060 |
| columns agree 5 33 | success | 430529929 | 321 | 143088 |
| columns agree 6 64 | success | 583782421 | 405 | 143100 |
| columns agree 7 65 | success | 570527548 | 349 | 143176 |
| columns agree 8 100 | success | 592463985 | 342 | 143016 |
| columns agree 9 300 | success | 570238891 | 336 | 143236 |
| columns cells memory 300 | ProgramLimit memory | 7254893496 | 2900 | 177128 |
| columns texts memory 300 | ProgramLimit memory | 1380946639 | 785 | 208640 |
| columns names memory 300 | ProgramLimit memory | 1723855821 | 883 | 203340 |
| columns plain memory 300 | ProgramLimit memory | 3913987848 | 1382 | 177224 |

</details>
