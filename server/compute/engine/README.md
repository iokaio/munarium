# Code Mode standard profile trial

The Linux trial starts a new process for each case. The child starts with empty
environment and pipes for input and output. It checks the artifact and program
SHA-256 digests, validates the header order and counts the records with the
[strict paging reader](../../src/munarium-core/src/evidence_csv.rs). A mismatch
stops the run. The host indexes the records, copies the original CSV bytes once
into WebAssembly and releases its input buffer. The guest decodes cells as the
program reads a row. Each row is a frozen object with no prototype. Rows share
their property layout but have independent values.

## Versions and limits

The [guest image build](../guest/Dockerfile) pins QuickJS-ng 0.19.0 (MIT),
WASI SDK 35 and the source helper image. The import-free guest occupies
1,006,329 bytes, SHA-256
`3b11889c9547d265a8c717dc5a53e9d08e9601279ce9a29af2713b194f637287`.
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
| Deadline including preparation | 10 seconds |
| Base fuel | 1,000,000,000 |
| Fuel per received CSV byte | 256 |
| Fuel at maximum size | 9,589,934,592 |

The engine enables no new privileges, disables dumps, closes descriptors above
1 and sets hard limits on core size, file size, CPU time and data memory.
The container enforces resident memory. The engine waits for both internal
threads to finish starting before installing a syscall allowlist across all
three threads. The trial checks the additional seccomp filter on each thread
before handing over input. The child cannot open a file, create a socket or
process, or make an executable mapping after preparation. A per-run epoch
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
before and after restart agreed. The worked example used 4,169,409 fuel and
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

The ratio of budget to measured fuel for grouping was 4.68 at four columns,
3.99 at ten, 2.29 at forty and 1.24 at 100 columns. At 131 columns the
ratio was 1.006. The program completed one pass over 13.1 million cells
using 9,532,721,469 fuel. At 132 and 160 columns it exhausted all
9,589,934,592 fuel. This boundary varies with the data and the program.
The 65,536-column admission limit does not guarantee enough work for
a full scan.
Every visited row decodes all columns even if the function uses only two.
Sorting 100,000 strings and converting both operands inside each comparison
exhausted the budget. Converting each cell once, before sorting, succeeded.

The release build also cross-compiled to an ELF64 AArch64 executable using
the Rust target `aarch64-unknown-linux-gnu`, the GNU cross compiler and
`--features wasmtime/all-arch` for ahead-of-time compilation. ARM64 was
built only. No timing or runtime qualification is claimed for it. Kubernetes
qualification under the Restricted policy remains outstanding and must
pass before enabling the tool.

## Measurements

All 154 checks passed. The slowest mix was the same spread read, at 6,495 ms
in this extended run.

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
| worked example | success | 4169409 | 129 | 142764 |
| form / comma | ProgramInvalid | 3974664 | 197 | 142676 |
| form / joined | ProgramInvalid | 3982812 | 180 | 142704 |
| form / call | ProgramInvalid | 3976479 | 134 | 142636 |
| form / function | ProgramInvalid | 3973379 | 191 | 142772 |
| form / class | ProgramInvalid | 3974308 | 188 | 142656 |
| form / zero parameters | ProgramInvalid | 3978462 | 176 | 142772 |
| form / two parameters | ProgramInvalid | 3987643 | 133 | 142644 |
| form / rest | ProgramInvalid | 3984783 | 184 | 142796 |
| form / async | ProgramInvalid | 3973315 | 198 | 142696 |
| form / nested async | ProgramInvalid | 3986188 | 174 | 142696 |
| form / nested generator | ProgramInvalid | 3984018 | 128 | 142668 |
| form / generator method | ProgramInvalid | 3991182 | 186 | 142668 |
| form / await | ProgramInvalid | 3978994 | 193 | 142732 |
| form / import call | ProgramInvalid | 3977747 | 123 | 142660 |
| form / import meta | ProgramInvalid | 3977747 | 178 | 142656 |
| form / import | ProgramInvalid | 3973339 | 173 | 142776 |
| form / export | ProgramInvalid | 3973339 | 128 | 142632 |
| form / empty | ProgramInvalid | 3973612 | 168 | 142780 |
| form / two statements | ProgramInvalid | 3983593 | 198 | 142784 |
| form / not run before the check | ProgramInvalid | 3975238 | 139 | 142712 |
| parameter named async | success | 3998096 | 186 | 144692 |
| comments around | success | 3997689 | 181 | 142648 |
| write to a row | ProgramFailed | 4034778 | 121 | 142632 |
| new property on a row | ProgramFailed | 4022646 | 119 | 142712 |
| write to rows | ProgramFailed | 4009588 | 207 | 142684 |
| undeclared name | ProgramFailed | 4011369 | 199 | 142692 |
| this is undefined | success | 4029992 | 198 | 144660 |
| absent / eval | success | 3999342 | 184 | 142772 |
| absent / Function | success | 3999468 | 186 | 142688 |
| absent / Date | success | 3999321 | 197 | 142632 |
| absent / WeakRef | success | 3999602 | 186 | 142692 |
| absent / FinalizationRegistry | success | 4000026 | 134 | 142732 |
| absent / Promise | success | 3999601 | 186 | 142696 |
| absent / Atomics | success | 3999625 | 178 | 142764 |
| absent / SharedArrayBuffer | success | 4000010 | 188 | 142712 |
| absent / performance | success | 3999778 | 144 | 142772 |
| absent / setTimeout | success | 4000494 | 148 | 142720 |
| absent / queueMicrotask | success | 4000008 | 138 | 142640 |
| absent / Intl | success | 3999970 | 193 | 142796 |
| absent / WebAssembly | success | 4000543 | 183 | 142760 |
| absent / require | success | 4000254 | 185 | 142692 |
| absent / process | success | 4000210 | 136 | 142816 |
| absent / std | success | 4000007 | 135 | 142636 |
| absent / os | success | 3999887 | 206 | 144772 |
| absent / print | success | 4000094 | 185 | 142660 |
| absent / console | success | 4000210 | 184 | 142704 |
| absent / globalThis.gc | success | 4002554 | 182 | 142696 |
| absent / Math.random | success | 4001907 | 193 | 142732 |
| code from text through arrow | ProgramFailed | 4024457 | 131 | 142764 |
| code from text through prototype of arrow | ProgramFailed | 4034071 | 182 | 144872 |
| code from text through method | ProgramFailed | 4014051 | 195 | 142792 |
| code from text through prototype of method | ProgramFailed | 4023558 | 181 | 142676 |
| code from text through class | ProgramFailed | 4045537 | 135 | 142688 |
| code from text through prototype of class | ProgramFailed | 4053492 | 201 | 142636 |
| code from text through rows method | ProgramFailed | 4011880 | 185 | 142740 |
| code from text through prototype of rows method | ProgramFailed | 4021627 | 189 | 142700 |
| locale methods | success | 4115952 | 183 | 142708 |
| rows members | success | 4089717 | 198 | 142680 |
| at edges | success | 4072666 | 142 | 142640 |
| iterate twice | success | 4123988 | 132 | 142652 |
| methods | success | 4372195 | 185 | 142692 |
| column names are data | success | 4112253 | 192 | 142648 |
| cells | success | 4074668 | 128 | 142640 |
| result / undefined | ProgramFailed | 3992018 | 191 | 142728 |
| result / no return | ProgramFailed | 3986963 | 184 | 142724 |
| result / Map | ProgramFailed | 4021659 | 189 | 144720 |
| result / Set | ProgramFailed | 4010428 | 187 | 142740 |
| result / NaN | ProgramFailed | 3995479 | 136 | 142640 |
| result / nested infinity | ProgramFailed | 4023808 | 205 | 142640 |
| result / nested undefined | ProgramFailed | 4010722 | 133 | 142732 |
| result / function | ProgramFailed | 4004150 | 137 | 142620 |
| result / symbol | ProgramFailed | 3998167 | 179 | 144884 |
| result / bigint | ProgramFailed | 3989876 | 195 | 142872 |
| result / hole | ProgramFailed | 4004614 | 194 | 142684 |
| result / rows itself | ProgramFailed | 4010552 | 141 | 142800 |
| result / regexp | ProgramFailed | 3997111 | 148 | 142688 |
| result / half a character | ProgramFailed | 4001454 | 175 | 142660 |
| result / half a character in a key | ProgramFailed | 4026247 | 188 | 142720 |
| result / cycle | ProgramFailed | 4016121 | 189 | 142656 |
| depth 64 | success | 4252379 | 192 | 142636 |
| depth 65 | ProgramFailed | 4234978 | 134 | 142684 |
| same object twice is no cycle | success | 4027426 | 189 | 142740 |
| numbers | success | 5223024 | 204 | 142732 |
| key order by UTF-16 | success | 4128540 | 191 | 142660 |
| output 32768 | success | 9823373 | 192 | 142728 |
| output 32769 | ProgramLimit output | 9790444 | 187 | 144796 |
| syntax position | ProgramInvalid | 3983194 | 121 | 142800 |
| throw on line 1 | ProgramFailed | 4004837 | 128 | 142824 |
| throw after non-ASCII | ProgramFailed | 4011809 | 184 | 144680 |
| message of one million | ProgramFailed | 98197066 | 191 | 142684 |
| thrown value with a loop in message | ProgramFailed | 4022999 | 131 | 142736 |
| thrown value with a loop in toString | ProgramFailed | 4019904 | 125 | 142784 |
| thrown proxy | ProgramFailed | 4054093 | 176 | 142668 |
| thrown text | ProgramFailed | 3994274 | 139 | 142644 |
| thrown plain object | ProgramFailed | 4003608 | 179 | 142692 |
| thrown subclass | ProgramFailed | 4053924 | 184 | 142732 |
| error name kept | ProgramFailed | 4002221 | 129 | 142668 |
| result / accessor | ProgramFailed | 4025478 | 131 | 142660 |
| result / proxy | ProgramFailed | 4029826 | 180 | 142644 |
| thrown null | ProgramFailed | 3992325 | 130 | 142764 |
| work / endless | ProgramLimit work | 1000019456 | 407 | 142788 |
| work / regular expression | ProgramLimit work | 1000019456 | 414 | 142672 |
| work / copy | ProgramLimit work | 1000019456 | 482 | 142824 |
| work / fill | ProgramLimit work | 1000019456 | 399 | 142632 |
| work / copyWithin | ProgramLimit work | 1000019456 | 387 | 142736 |
| work / catch in a loop | ProgramLimit work | 1000019456 | 414 | 142660 |
| work / sort comparison | ProgramLimit work | 1000019456 | 502 | 142700 |
| memory / array | ProgramLimit work | 1000019456 | 588 | 144724 |
| memory / caught | ProgramLimit work | 1000019456 | 523 | 142660 |
| memory / buffer | ProgramLimit memory | 134855564 | 210 | 142664 |
| text that triples | ProgramFailed | 4099612 | 138 | 142688 |
| memory / recursion | ProgramLimit memory | 4773549 | 186 | 143776 |
| memory / deep JSON.parse | ProgramLimit memory | 90327947 | 206 | 150540 |
| header order | EvidenceIncomplete | 0 | 191 | 142648 |
| row count | EvidenceIncomplete | 0 | 183 | 142708 |
| malformed | EvidenceNotComputable | 0 | 181 | 142620 |
| duplicate names | EvidenceNotComputable | 0 | 132 | 142816 |
| prototype graph | success | 44850418 | 199 | 142628 |
| allowed globals | success | 4472479 | 184 | 142728 |
| full group | success | 2049750768 | 877 | 176232 |
| full analysis | success | 2614039527 | 1029 | 176368 |
| full group 10 | success | 2404644566 | 985 | 176024 |
| full group 40 | success | 4187022378 | 1586 | 176144 |
| full group 100 | success | 7758797777 | 2912 | 176076 |
| full group 131 | success | 9532721469 | 3504 | 176136 |
| full group 132 | ProgramLimit work | 9589934592 | 3502 | 176016 |
| full group 160 | ProgramLimit work | 9589934592 | 3577 | 176036 |
| full analysis 10 | success | 2968134590 | 1191 | 176228 |
| full analysis 40 | success | 4748428475 | 1721 | 176192 |
| recursion 1000 | success | 4831700 | 188 | 143204 |
| full epoch | ComputeTimeout | 2793811275 | 1016 | 176244 |
| full sort | ProgramLimit work | 9589934592 | 2809 | 176192 |
| full convert once | success | 3014662341 | 1107 | 176096 |
| full keep once | success | 1842051984 | 880 | 176168 |
| full division | ProgramLimit work | 9589934592 | 3407 | 176124 |
| full reads | ProgramLimit work | 9589934592 | 6495 | 176132 |
| full bulk | ProgramLimit work | 9589934592 | 1831 | 176148 |
| full strings | ProgramLimit work | 9589934592 | 3253 | 176220 |
| full loop | ProgramLimit work | 9589934592 | 2715 | 176212 |
| full copy | ProgramLimit work | 9589934592 | 3218 | 176092 |
| full retain | ProgramLimit memory | 3138546981 | 1204 | 176112 |
| full grow | ProgramLimit memory | 94680750 | 357 | 176096 |
| full extra byte | EvidenceNotComputable table_bytes | 0 | 217 | 175404 |
| extra row | EvidenceNotComputable rows | 0 | 177 | 143320 |
| wide table | success | 77983173 | 219 | 153976 |
| extra column | EvidenceNotComputable | 0 | 192 | 148164 |
| wrong table hash | EvidenceHashMismatch | 0 | 179 | 142696 |
| wrong program hash | ComputeUnavailable | 0 | 127 | 142676 |
| program at limit | success | 4278101 | 185 | 142668 |
| program above limit | ProgramLimit program_bytes | 0 | 180 | 142664 |
| deadline | ComputeTimeout | 0 | 126 | 142688 |
| bulk copy | success | 64192774 | 189 | 142744 |
| bulk fill | success | 64189459 | 192 | 142688 |

</details>
