# TexMod2

A fast, modern, open-source recreation of [TexMod](https://code.google.com/archive/p/texmod/) —
the Direct3D 9 texture finder/replacer — with a cross-platform Rust core and pluggable graphics
backends.

**v1 goal: strict parity.** TexMod2 reads and writes the original `.tpf` package format and
produces texture hashes identical to TexMod, so every existing `.tpf` mod keeps working. The only
intended v1 improvement is speed/efficiency; new matching heuristics are deferred to v2.

**Primary use case:** loading existing `.tpf` mods into a running game faster and more efficiently
than original TexMod (the DX9 replacement path). Creating packages (Logging/Build modes) is kept
for compatibility but is secondary.

## Status

Strict-parity hashing is **verified**. TexMod's texture checksum is a reflected CRC-32
(poly `0xEDB88320`, init `0xFFFFFFFF`, **no final XOR**) over
`bits_per_pixel * width * height / 8` bytes of the locked level-0 surface — see
`docs/re/hash.md`. TexMod2 reproduces it exactly.

The DX9 proxy, the host named-pipe server, the launcher, the CLI, and the egui GUI all build.

- `crates/texmod-core` — cross-platform, no OS/graphics deps: TPF container
  (read+write), `.def`/`.log`, texture hashing, DDS decode/write, package model,
  IPC protocol + framed transport.
- `crates/texmod-cli` — headless CLI: `tpf`, `hash`, `def`, `dds`.
- `crates/texmod-host` — connection handshake, Windows named-pipe server,
  multi-game tracking and broadcast, and the drop-in proxy launcher.
- `crates/texmod-gui` — egui desktop app (Package / Logging / Build modes);
  build with `--features gui`.
- `backends/dx9` — Windows `d3d9.dll` proxy (vtable hooks, texture hashing,
  D3DX-based replacement, IPC client). Build with `cargo build -p texmod-dx9`.
- Replacement hot path is lock-free: `SetTexture` reads its original and flags from atomics and
  passes straight through when no package is loaded; the state mutex is only touched when a modded
  texture actually needs resolving. Diagnostics are opt-in (`TEXMOD2_DEBUG`).

Install & usage — see [`docs/INSTALL.md`](docs/INSTALL.md).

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
