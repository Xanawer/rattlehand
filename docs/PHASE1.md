# Phase 1: the headless agent

Work in progress. [PLAN.md](PLAN.md) has the criteria.

## Where it stands

| Part | State |
|---|---|
| JSON (`json/`) | The writer is proved. The reader isn't yet. Both give the same as Python's `json` on 100,000 random texts. |
| Providers, images, prices, compaction, call trace (`runtime/`) | Give the same as Freehand 0.2.1 on 9,988 cases for each of two seeds, against a stand-in for the transport |
| The agent on OpenAI's Responses API | Does the same as Freehand 0.2.1 in 106 of 107 scripted cases with 273 requests; in the last one, Freehand crashes. `tests/oracle.py` runs both programs and compares every request, file and trace. |
| The agent on Anthropic's API and on Chat Completions | Written, not compared yet |
| The four proofs that are left | Not started |

`tests/oracle.py` masks times, IDs and the version, and has a list of the few texts that differ on purpose.

## Reuse

FreehandR, the port to Rust, follows Freehand 0.1.5. Of the 8,658 lines in `runtime/src` that aren't blank, 5,000 (58 %)
come from it unchanged, except for renamed imports. The others are new or changed: `http.rs`, `session.rs`,
`imagefiles.rs`, a regular-expression engine, SHA-256 and Base64, which FreehandR takes from crates or doesn't have,
most of the agent's loop, and what Freehand 0.2.1 does differently.

## What differs from Freehand on purpose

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
- A tool call with half a surrogate pair in its command runs, with U+FFFD in its place. Freehand's program crashes.
- After a crash, `last_error.txt` has the error without a stack trace.
