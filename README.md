# Rattlehand

An unofficial port of [Freehand](https://github.com/microsoft/FreeHand), Microsoft's agent harness with a single `bash`
tool, to [Rattle](https://github.com/anthropics/rattle), Anthropic's Rust-like language with machine-checked contracts.

**The headless agent works, against stand-ins for the model services.** It does what Freehand's container mode does: it
takes a task from a folder, asks a model, runs the `bash` commands that the model wants and goes on after a crash. No
real model has been asked yet, and there are no sign-ins, no sessions and no interface: those are the next phases.

A small core is proved, and the rest is tested against Freehand itself. The proved part parses event streams, finds the
tool calls that lack a result, shortens output, chooses which environment variables a command gets, and reads and writes
JSON.

- [docs/PLAN.md](docs/PLAN.md): what gets ported, in which order, and what gets proved
- [docs/PHASE1.md](docs/PHASE1.md): how the agent compares with Freehand, what the proofs say and what they don't
- [docs/PHASE0.md](docs/PHASE0.md): the four experiments that came first

**Don't give it real keys yet.** The toolchain is an unaudited preview, so until phase 2 is finished, use the program
only in a container and with test keys. Like Freehand, it runs whatever commands the model asks for.

## Build it and run the checks

You need an x86-64 Linux host with AVX2, Podman and about 5 GB of free disk, reachable over SSH as root. The toolchain
only runs in a container without a network.

```sh
export RATTLEHAND_HOST=root@build-host
scripts/box.sh setup                                  # once: builds the images
scripts/box.sh sync
scripts/box.sh run . cargo-rattle build --release     # makes target/release/rattlehand in /var/lib/rattlehand/work

export FREEHAND=path/to/FreeHand                      # a checkout of microsoft/FreeHand at 455669e5
scripts/phase1.sh                                     # proves the core and runs every test, in about five minutes
scripts/phase1.sh proofs mutations                    # only the proofs, which don't need Freehand
```

`rattlehand FOLDER` works on the task in a folder that holds `task.md`, `prompt.md` and `config.json`, laid out as
Freehand's container mode does it.

## Licence

MIT, like Freehand. Some files come from other projects: see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
