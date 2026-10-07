# TexMod2

A fast, modern, open-source recreation of [TexMod](https://code.google.com/archive/p/texmod/) —
the Direct3D 9 texture finder/replacer — with a cross-platform Rust core and pluggable graphics
backends.

**v1 goal: strict parity.** TexMod2 reads and writes the original `.tpf` package format and
produces texture hashes identical to TexMod, so every existing `.tpf` mod keeps working. The only
intended v1 improvement is speed/efficiency; new matching heuristics are deferred to v2.

## Status

Early implementation. See the plan and reverse-engineering notes in `docs/re/`.

- `crates/texmod-core` — cross-platform, no OS/graphics deps: TPF container, `.def`/`.log`,
  texture hashing, DDS/texture IO, package model, IPC protocol types.
- `crates/texmod-cli` — headless CLI: `tpf`, `hash`, `def`, `dds`.
- `crates/texmod-host` — launcher/injection orchestration + IPC server (backend-agnostic).
- `crates/texmod-gui` — egui desktop app (Package / Logging / Build modes).
- `backends/dx9` — Windows `d3d9.dll` proxy backend.

## Build & test

```sh
cargo build
cargo test -p texmod-core
```

## License

MIT. See `LICENSE`.

`reference/` (study-only reverse-engineering material) and `fixtures/` (test assets) are
**not** part of the source and are **not** covered by this license. Nothing from either is copied
into `src/`; only interoperability facts (container layout, hash algorithm, crypto constants) were
recovered. See `docs/re/`.
