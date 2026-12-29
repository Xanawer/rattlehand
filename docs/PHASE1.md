# Phase 1: the headless agent

All five criteria in [PLAN.md](PLAN.md) are met. `scripts/phase1.sh` checks them again, in about five minutes. This
phase ran against stand-ins for the model services only. No real model has been asked yet: that is part of phase 2.

| Criterion | Result |
|---|---|
| Requests, transcript, journal and trace match Freehand's | `tests/oracle.py` runs both programs on 228 scripted cases with 634 requests and compares every request, file and trace. 226 are the same. In the other two, Freehand fails and Rattlehand goes on (see below). |
| Freehand's `trace --verify` accepts Rattlehand's sessions | It does, in the same run. |
| `provider_parity.py` passes | No difference in 17,488 cases for each of two seeds, against a stand-in for the transport |
| Timeouts, cancelling and crashes | Timeouts and interrupts are among the 228 cases. `tests/crash.py` kills the program at random moments and starts it again: in 60 sessions with 2,038 kills, each task got done, no command ran twice and no file was broken. |
| Five claims are proved | They are, from nothing and as one program. Of 20 versions broken on purpose, the prover refuses all (`tests/mutations.py`). |

Two more checks go beyond the plan:

- **Freehand's own tests** run with Rattlehand in place of the agent. Of the 85 that start the agent as a program, 79
  pass. The other six want Freehand's version number, its Python file or a sign-in.
- **JSON** gives the same as Python's `json` on 31,552 random texts, error messages included.

## What is proved

The core is in `core/` and in two files of `json/`. `core_check/` is a small program that calls each part of it and is
proved as a whole. The agent uses the same source files. What lies between them and the agent is only tested, and the
last column names it.

| Claim | What the contract says | What it leaves to tests |
|---|---|---|
| Event parsing | `read` gives the events of the joined bytes, so it doesn't matter how the network splits them. `feed` and `finish`, which it is made of, do what the spec says. | The agent calls `feed` for each line and `finish` at the end, not `read`. So splitting the stream into lines, keeping the parser from one to the next, and decoding the bytes as text are only tested. |
| Call repair | Each tool call has a result afterwards, results are added only for calls that had none, and all items stay in order. | Finding the IDs in an item, applying the resulting list of steps to the transcript, and the text of an added result |
| Truncation | A text within the limit is unchanged. A longer one becomes its exact first characters, the marker and its exact last ones, and together they are as many as the limit. | The marker's text, and what a negative limit means |
| Environment filter | A variable whose name matches an exclude pattern gets through only if `set` names it. The default patterns match just the names that hold KEY, SECRET or TOKEN. | Reading a pattern's text, changing names to capitals, the `inherit` setting, and building the variables from the places that the core chose. The agent adds `FREEHAND_SESSION` after the filter, as Freehand does. |
| JSON | What `write` makes of a value, `read` turns back into that value, in all three layouts. | The functions around these two that the agent calls (`json/src/python.rs`). They write numbers as Python does, which can change a number's text after it is read (`1E5` becomes `100000.0`), write `\uXXXX` for text that isn't ASCII, and word the errors. |

**The JSON claim has conditions**, which `json/specs/Values.antt` states as `Plain`: each number's text is a JSON number,
`NaN` or an infinity, texts are UTF-8, no name is twice in an object, and at most 1,000 lists and objects are inside of
each other. Without them it would be false. For each of the 9,657 values in the test above, writing,
reading and writing again gives the same text.

**The core doesn't panic, and it ends.** That holds for every function in `core/` and for the JSON reader, whatever the
input. For the JSON writer it holds if the depth plus the size of the value is below 2^64, which no memory can exceed.
Running out of memory or stack is never ruled out. Cloning a JSON value carries no such promise.

**What this doesn't say:** the agent around the core is only tested, and the program that you run isn't itself proved.
The proofs rest on the compiler's own checker and on the proofs of its standard library, which nobody here has audited.

## Reuse

FreehandR, the port to Rust, follows Freehand 0.1.5. Of the 8,525 lines in `runtime/src` that aren't blank, 4,640 (54 %)
come from it unchanged, except for renamed imports. The others are new or changed: `http.rs`, `session.rs`,
`imagefiles.rs`, a regular-expression engine, SHA-256 and Base64, which FreehandR takes from crates or doesn't have,
most of the agent's loop, and what Freehand 0.2.1 does differently.

## What differs from Freehand on purpose

- An empty item (`{}`) in a transcript for the Responses API is kept. Freehand drops it.
- A lone surrogate in a JSON text becomes U+FFFD. Python keeps it and then fails to write it as UTF-8.
- A JSON text may be 1,000 levels deep. Python's limit depends on its stack.
- Regular expressions run on a small engine in the shell, not on hand-written matchers as the plan had it. Its time is
  bounded by the pattern's length times the text's.
- Requests to Anthropic go to `/v1/messages`, without the `?beta=true` that Anthropic's SDK for Python adds.
- The program names itself `rattlehand/0.1.0` in requests, and keeps its data in `~/.rattlehand`.
- `harness.log` has its times in UTC.
- There are no sign-ins: `auth` is `auto`, `api_key` or `none`. The texts about a wrong key or model don't name options
  and commands that only Freehand has.
- What goes wrong on the network is told in the words of `curl`.
- The numbers in `config.json` are read before the first request, so a wrong one ends the run before it costs
  anything. Freehand fails where it first uses one.
- When Anthropic's service reports an overload in the middle of an answer, Rattlehand asks again, as both do when it
  comes as a status. Freehand ends the run.
- A transcript from Anthropic's API keeps the order in which the service sent the fields of a block. Freehand has the
  order of Anthropic's package.
- A tool call with half a surrogate pair in its command runs, with U+FFFD in its place. Freehand's program crashes.
- A program that finds its session locked waits half a second before it says so, since a command that was just being
  started can hold the lock of a killed program for a moment.
- After a crash, `last_error.txt` has the error without a stack trace.
