# Rattlehand

An unofficial port of [Freehand](https://github.com/microsoft/FreeHand), Microsoft's agent harness with a single `bash`
tool, to [Rattle](https://github.com/anthropics/rattle), Anthropic's Rust-like language with machine-checked contracts.

**There is no agent here yet.** The repository holds the plan and its first phase: four experiments that decide whether
the port is worth doing. All four pass.

- [docs/PLAN.md](docs/PLAN.md): what gets ported, in which order, and what gets proved
- [docs/PHASE0.md](docs/PHASE0.md): what the four experiments showed

The aim is a proved core inside a tested shell. The core takes data and returns data, and its contracts are proved. The
shell does the input and output, and is only tested.

## Run the experiments

You need an x86-64 Linux host with AVX2, Podman and about 5 GB of free disk, reachable over SSH as root. The toolchain
is an unaudited preview, so it only runs in a container without a network.

```sh
export RATTLEHAND_HOST=root@build-host
scripts/box.sh setup      # once: builds the image
scripts/phase0.sh         # runs all four, in about three minutes
```

Set `FREEHAND_SRC` to the `src` folder of Freehand at `455669e5` to also compare the converted transcripts with
Freehand's own.

## Licence

MIT, like Freehand. Some files come from other projects: see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
