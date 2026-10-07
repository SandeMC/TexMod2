# TexMod2

A fast, modern, open-source recreation of [TexMod](https://code.google.com/archive/p/texmod/) —
the Direct3D 9 texture finder/replacer — with a cross-platform Rust core and pluggable graphics
backends.

**v1 goal: strict parity.** TexMod2 reads and writes the original `.tpf` package format and
produces texture hashes identical to TexMod, so every existing `.tpf` mod keeps working. The only
intended v1 improvement is speed/efficiency; new matching heuristics are deferred to v2.

## Status

Early implementation. See the plan and reverse-engineering notes in `docs/re/`.

- `crates/texmod-core` — cross-platform, no OS/graphics deps: TPF container
  (read+write), `.def`/`.log`, texture hashing, DDS decode, package model, IPC
  protocol + framed transport.
- `crates/texmod-cli` — headless CLI: `tpf`, `hash`, `def`, `dds`.
- `crates/texmod-host` — connection handshake, Windows named-pipe server,
  multi-game tracking and broadcast.
- `crates/texmod-gui` — egui desktop app (Package / Logging / Build modes);
  build with `--features gui`.
- `backends/dx9` — Windows `d3d9.dll` proxy (vtable hooks, texture hashing,
  D3DX-based replacement, IPC client). Build with `cargo build -p texmod-dx9`.

Validated: reads real `.tpf` fixtures and round-trips packages; decodes real
DDS textures; the Windows named-pipe transport is exercised by tests. The exact
TexMod texture-hash parameters are still being confirmed (see `docs/re/hash.md`).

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
