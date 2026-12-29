# Phase 0: what the four experiments showed

Run on 2026-12-30 with Rattle Foundation 0.1.0-preview.4 (`9e578227`), in the container of
[container/Containerfile](../container/Containerfile), on an x86-64 Linux server. `scripts/phase0.sh` repeats it. Two
comparisons need more: the one with Freehand's `convert` needs its source (`FREEHAND_SRC`), and the one with `rustc` runs
by hand, as [shown below](#3-reuse).

| Experiment | Had to show | Result |
|---|---|---|
| 1. Build host | A sample program builds, runs and is proved, on x86-64 with AVX2. With `gcc` and `curl` added, a program that calls libc links. | **Pass** |
| 2. Processes and streaming | One program starts `bash` in its own session, kills it with a background child, streams chunked events through `curl`, and cancels from another thread. | **Pass**, with HTTPS too |
| 3. Reuse | FreehandR's `pyjson.rs`, `progress.rs` and `convert.rs` build in the Rust dialect and pass their tests. | **Pass**: 6 of 1,336 lines changed |
| 4. Proof | The event-parsing claim, a small JSON type that contains itself, and `core_check` are proved. | **Pass** |

By the plan's own criteria, the port can go on to phase 1. Three findings change what phase 1 costs; they come last.

## 1. Build host

[phase0/1-build-host](../phase0/1-build-host). `cargo-rattle new`, `run` and `prove` work in the container, and the
sample is proved in 18 seconds. A program that calls libc's `getpid` and `isatty` links and runs.

## 2. Processes and streaming

[phase0/2-processes](../phase0/2-processes). The program is written in Rattle. `tests/run.py` checks it from outside, in
`/proc` and on the server's side.

- `bash` leads a session of its own. One signal to the group ends it and its background child, though both ignore
  SIGTERM.
- A started program gets only its three streams, with no blocked or ignored signal. 320 starts from 8 threads all work.
- Over HTTP and over HTTPS with a private certificate, events arrive when the server sends them (at most 40 ms apart),
  also when a chunk ends in the middle of a character. They go through the parser of experiment 4.
- Another thread kills `curl` after two events, and the reading ends 1 to 2 ms later.
- The key is in no process's arguments, `-q` keeps a `.curlrc` out, and an unknown certificate is refused before
  anything is sent.

`std::process` can't start a session, so `session.rs` makes the system calls itself, as `std` does. No Bazel build with C
libraries is needed.

## 3. Reuse

[phase0/3-reuse](../phase0/3-reuse).

| File | Lines | Changed |
|---|---|---|
| `pyjson.rs` | 800 | 0 |
| `progress.rs` | 106 | 0 |
| `convert.rs` | 430 | 6, all to replace one regular expression |

All 12 of their tests pass, and no expected value was changed. (One of the 6 lines is in a test, which used the same
regular expression.) On 20,000 random cases, half of them JSON values and half transcripts to convert, the Rattle build
gives the same bytes as Freehand's own Python, and the same as these files built by `rustc` with the real crates.

The files use two crates, `serde_json` and `sha2`. Small stand-ins for them took 781 new lines, plus 303 lines of
`serde_json`'s macros, unchanged. They have only the names that these files use. Nobody has tried to build the real
crates in Rattle here.

To repeat the comparison with `rustc`:

```sh
cd phase0/3-reuse
python3 tests/parity.py cases 1 20000 > /tmp/cases.txt
cargo run --release --manifest-path tests/rust/Cargo.toml < /tmp/cases.txt > /tmp/rustc.txt
# and the same cases through target/debug/rattlehand_reuse_lines in the container
```

## 4. Proof

[phase0/4-proof](../phase0/4-proof). `cargo-rattle prove --no-cache` proves everything in 54 seconds.

- **Event parsing:** `read(chunks)` gives `specs.events (specs.joined chunks)`. The right side only sees the joined
  bytes, so the events can't depend on how the network split them. The parser is also proved to end and never to panic.
- **JSON:** `Json` contains itself, through lists and through fields. `write` is proved to add exactly the text that
  [the spec](../phase0/4-proof/json/specs/Lib.antt) gives, and never to panic.
- **`core_check`:** a whole program that calls both crates is proved.

A proof is only as good as its contract, so two more checks:

- **The contracts match Freehand.** The parser gives what Freehand's `iter_sse` gives on 60,014 streams, and the writer
  what Python's `json.dumps(ensure_ascii=False)` gives on 30,165 values.
- **The contracts notice mistakes.** 18 versions with one mistake each, at least one for each of the 15 functions with a
  contract, are all refused.

What is *not* proved:

- That `write` ends. Its contract leaves that open.
- That dropping a `Json` ends and doesn't panic. The contract of the derived `drop` allows both.
- That the stack is large enough. Rattle's proofs never cover the stack, and `write` calls itself, so a value nested
  deeply enough still stops the program.
- That numbers are written as Python writes them. They are kept as text.
- That reading JSON back gives the same value. There is no proved reader yet, and this is a claim of phase 1.

## What this changes for phase 1

1. **Missing crates are the first obstacle.** These three files hardly changed, but they are fairly self-contained, so
   they say little about the rest of FreehandR. A survey of all of it with `cargo-rattle try` ended before it was done:
   of 2,239 functions, none was built in that copy and 811 were left undecided. `serde_json` alone blocked 1,065, then
   `tokio` 82, `regex` 35, `tokio_tungstenite` 31 and `clap` 21. So a full `serde_json` stand-in comes first, and only
   then can the share of code that carries over be measured.
2. **Floats need care.** When two shortest forms of a float are equally near, Rattle's printer can take the odd last digit,
   where Python takes the even one. The stand-in corrects it. Without that, transcript hashes would differ from Python's.
3. **Containers can block `kill`.** With Podman's `no-new-privileges`, Ubuntu's AppArmor profile refuses signals between
   a container's own processes, whatever the language. Freehand's container mode needs `kill`, so its documentation
   should say so. The build container leaves the option out and has no setuid file instead.
