# TexMod2 implementation status

_Last updated: 2026-10-07_

## Done and verified

| Area | Where | Evidence |
|---|---|---|
| TPF read/write (XOR `0x3FA43FA4`, ZIP, ZipCrypto 42-byte pw) | `texmod-core::tpf`, `zip`, `zipcrypto` | reads `fixtures/tpf/NFSU2.tpf` (111 entries/110 defs) and `NfsMwWorldTexMod.tpf` (112); sampled rebuild round-trips byte-identical |
| `.def`/`.log` parse/serialize | `texmod-core::def` | unit tests; parses real `texmod.def` from fixtures |
| Texture checksum | `texmod-core::hash` | unit tests; algorithm recovered, exact params pending (see `docs/re/hash.md`) |
| DDS parse/decode/write | `texmod-core::texture` | decodes real 1024×1024 DXT3 fixture to PPM; BC1–BC5 + uncompressed; `wrap_dds` round-trip tests |
| Package model, first-wins ordering | `texmod-core::package`, `texmod-host` | unit tests |
| IPC protocol + framing | `texmod-core::protocol`, `transport` | unit tests |
| CLI (`tpf info/extract/build`, `hash`, `def`, `dds`) | `texmod-cli` | run against real fixtures |
| DX9 proxy `d3d9.dll` | `backends/dx9` | builds; **exports verified in IDA** (`Direct3DCreate9`, `Direct3DCreate9Ex`); vtable hooks for CreateDevice/CreateTexture/SetTexture/EndScene/LockRect/UnlockRect; D3DX replacement + opt-in ID3DXFont OSD + save-all DDS logging |
| Named-pipe transport + server | `texmod-host::pipe`, `server` | tests round-trip over a real Windows named pipe; server broadcast test |
| Launcher (drop-in d3d9.dll + restore) | `texmod-host::launcher` | test installs/restores; refuses system directories |
| GUI (Package/Logging/Build) | `texmod-gui` | builds and launches (egui); wired to host server + launcher |

`cargo test --workspace`: 34 tests pass. `cargo clippy --workspace --all-targets` clean.
`cargo fmt` applied.

## Not yet done / unverified

- **Exact TexMod hash** (the compatibility bar). uMod uses its own 64-bit id; the original
  hashing DLL (other `tmrls.dll` / packed `Texmod.exe`) still needs unpacking. Until then the
  hash is the recovered `quick_checksum` over the locked level-0 surface (`pitch*height`).
  See `docs/re/hash.md`.
- **In-game validation.** The DX9 proxy, OSD, and logging compile and are structured, but have
  not been run against a real game (no DX9 title was launched in this environment).
- **In-game selection controls** (numpad `+`/`-`/`*`/`/`, log key): not implemented; only
  save-all logging is wired.
- **Launcher injection**: delivery is the drop-in `d3d9.dll` method; process injection/"add
  game" is not implemented.
- **Release packaging**: 32-bit (`i686-pc-windows-msvc`) build and an undecorated `.def` for the
  exports are not yet added; only the host x64 build is exercised.

## Suggested next steps

1. Unpack the original TexMod DLL and confirm the hash `size`/byte-source; add golden vectors.
2. Run the proxy against a DX9 game (e.g. the NFSU2 fixture pack) and iterate on
   LockRect/Pool handling and SetTexture substitution.
3. Implement the numpad selection + log-key controls and the "replace overlay".
4. Add the x86 build target + `.def`, and a release workflow.
