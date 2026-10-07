# AGENTS.md

## Commands

- Build everything: `cargo build --workspace`
- Build fast (core + cli only): `cargo build`
- Test: `cargo test --workspace`
- Lint: `cargo clippy --workspace --all-targets`
- Format: `cargo fmt --all`
- Build the GUI: `cargo build -p texmod-gui --features gui`
- Build the DX9 proxy (Windows): `cargo build -p texmod-dx9` (output
  `target/debug/texmod_dx9.dll`; ship it as `d3d9.dll`). For a 32-bit game build
  for `i686-pc-windows-msvc` and export `Direct3DCreate9`/`Direct3DCreate9Ex`
  undecorated via a `.def`.

## Layout

- `crates/texmod-core` — cross-platform library. **Must not** depend on Windows/`windows`/D3D.
- `crates/texmod-cli` — headless CLI over the core (primary test surface).
- `crates/texmod-host` — process launch + injection + IPC server (backend-agnostic).
- `crates/texmod-gui` — egui app.
- `backends/dx9` — Windows-only `d3d9.dll` proxy (`cdylib`).
- `reference/` — study-only; gitignored; never copy into `src/`.
- `fixtures/` — test assets; gitignored; never ship.

## Conventions

- Rust edition 2021, `rustfmt`.
- Keep `texmod-core` free of `#[cfg(windows)]` code; put OS-specific code in the backend/host.
- All game-side hooks must fail open (a TexMod2 error must never crash the target game).
- Do not add comments unless they explain non-obvious interoperability constants.

## Interop constants (recovered, see docs/re/)

- TPF XOR key: `0x3FA43FA4`, applied as little-endian `u32` words; trailing 1-3 bytes XORed with
  `0xA4` each. Trailing zero bytes trimmed after de-XOR.
- TPF body is a ZIP archive whose entries are ZipCrypto-encrypted with a fixed 42-byte password.
- Definition format: `0xCHECKSUM|path/to/texture.ext`.
- Texture checksum: reflected CRC-32 (poly `0xEDB88320`, init `0xFFFFFFFF`, **no final XOR**;
  i.e. `!crc32fast::hash`) over `BitsPerPixel(format) * width * height / 8` bytes from the start
  of the locked level-0 surface, ignoring pitch (see `docs/re/hash.md`).
