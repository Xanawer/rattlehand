# Rattlehand: a plan to port Freehand to Rattle

Written 2026-12-28 from reading the sources listed at the end, before any Rattle code was compiled. Phase 0 has since
tested the assumptions that matter most: see [its results](PHASE0.md).

## Summary

Rattlehand is a port of Microsoft's Freehand, a Python agent harness with a single `bash` tool, to Rattle, Anthropic's
Rust-like language with machine-checked contracts.

- **It looks feasible on Linux x86-64 now,** with the community build of Rattle. macOS has to wait for that project.
- **The whole program can't be proved.** Rattle's proofs cover one process, and Freehand's job is to start others. The
  realistic goal is a proved core inside a tested shell.
- **Nobody seems to have done it.** I found no port of Freehand to Rattle, and no GitHub project named Rattlehand.
- **Start with Phase 0:** four small experiments that decide whether the rest is worth doing.

## Pinned versions

| What | Version | Commit | Used for |
|---|---|---|---|
| Freehand (Python) | 0.2.1 | `455669e5` | Defines the behaviour |
| FreehandR (Rust) | 0.1.5-r2 | `a8e654c` | Code to adapt, and parity scripts |
| Rattle Foundation build | 0.1.0-preview.4 | `9e578227` | Toolchain |
| Anthropic's Rattle | 2026-12-17 release | `3237c149` | Language reference |

**Why the community build.** Anthropic's release has no binaries, is marked as not maintained, and takes four to six
hours and 32 GiB of memory to build. Its standard library can't start a process, though a program could do so by
calling C. The community build has downloads, a package tool and process support. In exchange, it is unaudited and
unsigned, and it had four previews between 22 and 27 December.

**Why pin Freehand.** It went from 0.1.0 to 0.2.1 in December alone. FreehandR follows 0.1.5, and since that commit
Freehand has had 165 commits, adding about 7,200 lines and removing 1,300 across 49 Python files.

## What Rattle lacks, and the way round it

| Freehand needs | Rattle today | Plan |
|---|---|---|
| `bash` in its own session, killed with everything it started | The community `Command` starts programs but has no session or process-group option, and I found no way to send output straight to a file. The raw calls are public. | Adapt its spawn routine to do both, and signal the whole group. Offer the change to the project. |
| HTTPS with streamed replies | Its TLS is mostly unproved and has had no outside review. Its client refuses chunked replies when streaming. `cargo-rattle` links only libc, which rules out libcurl and OpenSSL. | Run `curl` as a child process, behind an interface that can be replaced later. Start it with `-q`, so a user's `~/.curlrc` can't weaken it. Pass keys on its standard input and the request body in a private temporary file. Cancel by killing it. |
| JSON that matches Python's `json.dumps` byte for byte, because transcript and trace hashes depend on it | The community JSON crate reads every number as a float and refuses repeated keys. | Write `pyjson`, starting from FreehandR's 800-line version. |
| To survive an unexpected error | A panic ends the process at once and runs no cleanup. | Save state before each step. Let a parent process restore the terminal. Give each web or editor session its own process. |
| SHA-256, for call IDs, the trace and spotting transcript edits | The community build has a proved version, but the core can't use it yet (#790). | Compute hashes in the shell. |
| Regular expressions | None in the standard library or the community build's own libraries. Separate community crates exist, some with proofs. | Hand-written matchers for the 30 or so uses in the headless runtime. Try a crate if a later phase needs more. |
| SQLite, for search and interface state | `cargo-rattle` can't link the C library. Community versions written in Rattle exist. | Decide in Phase 4 between one of those, a Bazel build and a plain file. |
| Raw terminal mode and pseudo-terminals | The standard library can read terminal settings, but I found no call that changes them. | Call libc. `cargo-rattle` can link it if a C compiler is installed, and the community container has none, so add one. |
| macOS | The compiler runs on a development branch. Starting a process there is still an open task. | Phase 6. |

## Architecture

- **The core is proved.** It takes data and returns data, with no files, network, clock, hashing or randomness. Where it
  needs a hash, the shell computes it and passes it in.
- **The shell is tested.** It does all the input and output, and is written in Rattle's Rust dialect.

| Crate | Layer | Contents |
|---|---|---|
| `pyjson` | Core | JSON values, parser, Python-exact writer |
| `sse` | Core | Bytes to server-sent events |
| `transcript` | Core | Matching calls to results, truncation, model edits, conversion between the three API formats |
| `policy` | Core | Environment filter, name patterns, config checks, retry decisions |
| `ledger` | Core | Token totals, budget, trace compression |
| `core_check` | Core | A tiny proved program that calls every core crate |
| `sys` | Shell | Processes, files, locks, signals, terminal mode |
| `native` | Shell | The few libc calls, tested through a small program because `cargo rattle test` can't link them |
| `transport` | Shell | The `curl` child process |
| `agent` | Shell | The loop and the three providers |
| `cli`, `tui`, `web`, `acp`, `mcp` | Shell | Interfaces |

Rules that keep the proofs meaningful:

1. **Core functions that the shell calls have no `requires`.** They return an `Option` or a `Result` instead, because
   nothing checks a precondition when unproved code makes the call.
2. **The core uses only the standard library.** Proving programs that use the community `json`, `http` and `crypto`
   crates is still open work (#790).
3. **`core_check` is proved in every CI run,** because some checks only happen for a whole program.
4. **Never ship a build made with `--unchecked`.** Without that flag, `cargo-rattle` builds still check indexes and
   arithmetic as they run. If Phase 0 forces a move to Bazel, check that this still holds.
5. **Text the model sees stays exactly as in Freehand:** the prompt, the first message's context, tool descriptions,
   status line and notes. Tests compare it with Python's output. Only folder paths and the command named in the MCP
   instructions differ, since that command has to be Rattlehand's own.
6. **Keep embedded files out of the core.** `cargo rattle prove` rejects packages that include a text file (#701), and
   large embedded files take a lot of time and memory to compile (#451). Install the 1.4 MB model catalog and the web
   files beside the program.

I tested the `curl` approach from Python on macOS, against a local fake server
([script](checks/curl_stream_check.py)). Chunked events arrived as they were sent, the key didn't appear in the process
list, `-q` kept a `.curlrc` out, and killing `curl` from another thread ended the read at once. That test used plain
HTTP, so HTTPS is still untested. Doing the same from Rattle is part of Phase 0.

Each file moves in the same steps. Take it from FreehandR, or write it from the Python where FreehandR has nothing.
Compile it in the Rust dialect, replace its external crates and pass the parity tests. For core files, then rename it to
`.rt`, add contracts and prove them.

## What gets proved

Every core function is also proved never to panic. Reading Freehand's code showed that some obvious claims would be
false, so these are worded to match what it does.

| Area | Claim | Watch out for |
|---|---|---|
| Event parsing | The same events come out however the network splits the bytes. | |
| Call repair | Afterwards every tool call has a result, and existing items are kept in order. | Freehand accepts a result anywhere in the transcript, so this doesn't promise that it directly follows its call. |
| Truncation | For a positive limit, short text is unchanged, and long text becomes its exact start, a marker and its exact end. | The marker makes the result longer than the limit. Lengths count characters, not bytes. |
| Environment filter | A variable that matches an exclude pattern gets through only if `set` names it. | "Excluded names never get through" is false, since `set` runs last. |
| Format conversion | Each result still belongs to its own call. | Freehand shortens some IDs with 12 hex digits of a hash and doesn't check for a clash. Rattlehand should check, using hashes from the shell. |
| Trace | Rebuilding a request gives the items that were sent. | The claim has to allow for hash collisions. |
| JSON | Reading back what was written gives the same value, with numbers kept as text. | Number formatting and the match with Python can only be tested. A JSON type contains itself, and the compiler still needs help by hand to prove derived traits on such types (#452). |

**What to say publicly:** "the core is proved, the rest is tested". The executable itself carries no proof.

## Scope

| Phase | Freehand modules | Python lines |
|---|---|---|
| 1. Headless agent | Agent loop, providers, trace, environment filter, process handling, progress, compaction, images | 5,447 |
| 2. Command line | Sign-in, sessions, connections, model catalog, snapshots, hooks, export, stats, input handling | 7,347 |
| 3. Terminal | Full-screen interface, renderer, themes, meter, questions | 6,897 |
| 4. Web | Server, session control, workbench, search, terminals, Git, previews | 5,117 |
| 5. Integrations | ACP, MCP and its sign-in, Copilot, and WebSocket if a TLS library is ready | 2,331 |
| Stays Python | Copilot bridge, Harbor benchmark plugin | 653 |
| Replaced or later | Python package updates, Windows terminal | 734 |
| **Total** | | **28,526** |

- **Expect more Rattle than Python.** As a rough guide, FreehandR has about 56,400 lines without its native window.
- **Stays JavaScript:** the web page (about 15,100 lines) and the Electron desktop shell (about 1,500).
- **No Rust version to borrow:** structured questions, MCP sign-in, the image store and session search all arrived after
  the version FreehandR follows.
- **Left out of FreehandR's extras:** its native window (10,283 lines), RTK and PXPipe, Herdr reports, and its AWS and
  Microsoft Entra sign-in.
- **Own identity:** Rattlehand gets its own logo, colours and artwork. Freehand's MIT licence covers the code but not
  Microsoft's trademarks. Keep the MIT notices, and the Apache 2.0 notices on code adapted from Rattle.
- **Own data folder:** use `~/.rattlehand`. Honour `FREEHAND_HOME` only in tests until the session handoff tests pass,
  so Rattlehand can't touch real Freehand sessions by accident.

## Phases

There are no dates here, because the reuse rate and the proof effort are unknown until Phase 0 is done.

### Phase 0: four experiments

| Experiment | Passes when | If it fails |
|---|---|---|
| 1. Build host | A sample program builds, runs and is proved in the pinned container, on x86-64 with AVX2. With `gcc` and `curl` added to the container, a program that calls libc also links. | Try another host. |
| 2. Processes and streaming | One program starts `bash` in its own session, kills it along with a background child, streams chunked events through `curl`, and cancels from another thread. | Move to a Bazel build with C libraries. |
| 3. Reuse | FreehandR's `pyjson.rs`, `progress.rs` and `convert.rs` (1,336 lines) compile in the Rust dialect and pass their tests. Count the changed lines. | If most lines change, port from the Python and use FreehandR only as a reference. |
| 4. Proof | The event-parsing claim, a small JSON type that contains itself, and `core_check` pass `cargo rattle prove`. | Reconsider the project. FreehandR is already a native port without proofs. |

### Phase 1: headless agent

This is Freehand's container mode, run against its own fake model servers, so it needs no account and costs nothing.

- For scripted conversations, the requests, transcript, journal and trace match Python's once times and IDs are masked.
- Python's `freehand trace --verify` accepts a session that Rattlehand wrote.
- `provider_parity.py` passes. It runs a Cargo example today, so Rattlehand needs a small equivalent.
- Timeout, cancel and crash-recovery tests pass.
- The first four claims above and the JSON claim are proved.

### Phase 2: command line

- `service_parity.py`, `session_handoff.py` and `parity.sh` pass, once updated from 0.1.5 to 0.2.1. They already accept
  another program's path through `FREEHAND_RS_BIN`.
- The format conversion and trace claims are proved.
- The messages between an interface and a session process are defined: send, queue, cancel, answer a question and stream
  events. Phases 3 to 5 build on them.
- One real task completes with each provider, in a container. This costs money, so it needs your approval.

### Phase 3: terminal

Freehand builds this on prompt_toolkit and rich. Start from FreehandR's terminal code, which already replaces both.

- `tui_parity.py` passes.
- A forced panic in the middle of a turn leaves a usable terminal and a session that resumes.

### Phase 4: web

- Freehand's browser tests pass against Rattlehand's server.
- Killing one session's process leaves the others running.

### Phase 5: integrations

- Freehand's ACP, MCP and provider tests pass, adapted to the new program.
- OpenAI models stay on HTTP streaming, which Freehand itself falls back to when a WebSocket fails. The cost is live
  steering, where a message typed during a reply redirects it. By default, Freehand offers that only for GPT-6 models at
  OpenAI. Without it, the message waits for the model's next step. Adding it later means either a Bazel build with a C
  TLS library or the community `tls` and `ws` libraries, once someone has reviewed them.

### Phase 6: macOS and desktop

- Starts when the community build ships a Mac package that can start processes.
- All earlier tests pass on Apple silicon, and the desktop shell runs on Rattlehand.

After Phase 6 the port covers Freehand on Linux and macOS, apart from the parts listed as staying in Python and possibly
live steering. Native Windows would follow.

## Risks

| Risk | Response |
|---|---|
| A new Rattle preview breaks the code | Upgrade only between phases, and rerun Phase 0 first. |
| Freehand keeps moving | Port the pinned version, and take in upstream changes once per phase. |
| An unaudited compiler builds a program that holds API keys and runs commands | Use it only in a container, with test keys, until Phase 2 is finished. |
| Community crates are only days old | Pin and read each one before adding it, and keep them out of the core. |
| Small container images have no `curl` | Ship a static `curl` beside the program. |
| Proofs take far longer than the code | Each claim stands alone, so drop the lowest-value ones first: trace, then conversion. |

## Decisions

Made on 2026-12-29:

1. **What Rattlehand is for:** a proved core, with the same behaviour as Freehand elsewhere. FreehandR already is a fast
   native Freehand.
2. **The community toolchain:** accepted, though nobody has audited it, but only inside containers.
3. **Where it builds:** in the pinned container on a private x86-64 Linux server, over SSH
   ([scripts/box.sh](../scripts/box.sh)). There is no CI job yet.
4. **FreehandR's code:** it is public and MIT-licensed, so it can be used here.

## Sources

- [Freehand](https://github.com/microsoft/FreeHand) and its [paper](https://arxiv.org/abs/2612.02442)
- [Anthropic's Rattle](https://github.com/anthropics/rattle): README, guide, reference, Rust dialect and foreign-function docs
- [Rattle Foundation build](https://github.com/rattle-foundation/rattle/tree/v0.1.0-preview.4): `std::process`, `stack/`
  and `cargo-rattle` docs, and issues [#12](https://github.com/rattle-foundation/rattle/issues/12) (processes),
  [#451](https://github.com/rattle-foundation/rattle/issues/451) (large embedded files),
  [#452](https://github.com/rattle-foundation/rattle/issues/452) (types that contain themselves),
  [#701](https://github.com/rattle-foundation/rattle/issues/701) (included text files),
  [#783](https://github.com/rattle-foundation/rattle/issues/783) (what is left for 0.1.0),
  [#787](https://github.com/rattle-foundation/rattle/issues/787) (macOS) and
  [#790](https://github.com/rattle-foundation/rattle/issues/790) (proving programs that use the community libraries)
- Community crate lists: [rattle-index](https://github.com/safdafang/rattle-index) and
  [awesome-rattle](https://github.com/govard108/awesome-rattle)
- [Rattle container images](https://github.com/rattle-foundation/containers)
- [GitHub's runner sizes](https://github.com/github/docs/blob/main/data/reusables/actions/supported-github-runners.md)
- FreehandR's local checkout: `PORTING.md`, source and parity scripts
