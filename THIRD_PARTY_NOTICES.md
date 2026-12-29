# Third-party notices

Rattlehand is an unofficial project. It isn't affiliated with or endorsed by Microsoft or Anthropic, and their licences
cover code, not trademarks.

| Work | Licence | Where it is used here |
|---|---|---|
| [Freehand](https://github.com/microsoft/FreeHand) 0.2.1, `455669e5`, Copyright (c) Microsoft Corporation | MIT ([LICENSE](LICENSE)) | `phase0/4-proof/oracle/iter_sse.py` is copied from it. `runtime/src/config.rs`, `runtime/src/errors.rs`, `runtime/src/imagefiles.rs` and `runtime/src/pricing.rs` are ported from it, `runtime/src/agent.rs` partly, `tests/oracle.py` follows its `tests/fakes.py` and `tests/test_runtime.py`, and the rest follows its behaviour and uses its texts. |
| [FreehandR](https://github.com/Xanawer/FreehandR) 0.1.5-r2, `a8e654c`, Copyright (c) Microsoft Corporation | MIT ([LICENSE](LICENSE)) | `phase0/3-reuse/src/`. In `runtime/src/`: `agent.rs`, `calltrace.rs`, `compaction.rs`, `images.rs`, `pricing.rs`, `progress.rs`, `shellenv.rs`, `util.rs`, `providers/`, and parts of `http.rs` and `pyjson.rs`, all changed. `tools/cases/` and `tests/provider_parity.py`, changed. |
| [Rattle](https://github.com/rattle-foundation/rattle) 0.1.0-preview.4, `9e578227`, Copyright 2026 Anthropic PBC and Copyright 2026 Open Rattle contributors | Apache 2.0 ([text](licenses/Apache-2.0.txt)) | `phase0/2-processes/src/session.rs` and `runtime/src/session.rs` are adapted from `rattle/library/std/src/process/spawn.rt`, and changed: they start a session, take the streams from the caller or join them, and signal the group. |
| [serde_json](https://github.com/serde-rs/json) 1.0.157 | MIT or Apache 2.0, used under Apache 2.0 ([text](licenses/Apache-2.0.txt)) | `json/src/macros.rs` and `phase0/3-reuse/stand-ins/serde_json/src/macros.rs` are copied from it. |

The Rattle repository's NOTICE says: "Rattle. Copyright 2026 Anthropic PBC. This product includes software developed at
Anthropic PBC." It also says that the Rattle Foundation's repository is a modified version of Anthropic's Rattle and of
Open Rattle, and is not affiliated with or endorsed by Anthropic PBC or by the Open Rattle contributors.
