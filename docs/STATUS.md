# TexMod2 implementation status

_Last updated: 2026-10-08_

## Done and verified

| Area | Where | Evidence |
|---|---|---|
| TPF read/write (XOR `0x3FA43FA4`, ZIP, ZipCrypto 42-byte pw) | `texmod-core::tpf`, `zip`, `zipcrypto` | reads `fixtures/tpf/NFSU2.tpf` (111 entries/110 defs) and `NfsMwWorldTexMod.tpf` (112); sampled rebuild round-trips byte-identical |
| `.def`/`.log` parse/serialize | `texmod-core::def` | unit tests; parses real `texmod.def` from fixtures |
| Texture checksum | `texmod-core::hash` | **CONFIRMED**: reflected CRC-32 (`0xEDB88320`, init `0xFFFFFFFF`, no final XOR) over `bits*w*h/8` bytes of the locked level-0 surface; reproduces 68/69 original TexMod DDS-dump hashes (`tests/hash_vectors.rs`); see `docs/re/hash.md` |
| DDS parse/decode/write | `texmod-core::texture` | decodes real 1024×1024 DXT3 fixture to PPM; BC1–BC5 + uncompressed; `wrap_dds` round-trip tests |
| Package model, first-wins ordering | `texmod-core::package`, `texmod-host` | unit tests |
| IPC protocol + framing | `texmod-core::protocol`, `transport` | unit tests |
| CLI (`tpf info/extract/build`, `hash`, `def`, `dds`) | `texmod-cli` | run against real fixtures |
| DX9 proxy `d3d9.dll` | `backends/dx9` | builds; **exports verified in IDA** (`Direct3DCreate9`, `Direct3DCreate9Ex`); vtable hooks for CreateDevice/CreateTexture/SetTexture/EndScene/Present/LockRect/UnlockRect; **hook-locks** its device slots against the ASI stack restoring the vtable; D3DX replacement + opt-in ID3DXFont OSD + save-all DDS logging |
| **In-game DX9 capture** | `backends/dx9` | one real NFSU2 race → **2041 unique hashes** + 2041 surface dumps (DXT1/DXT3/DXT5 + A8R8G8B8, all `D3DPOOL_MANAGED`); **69/110 `NFSU2.tpf` def hashes match exactly** (`tests/oracle.rs`) |
| Named-pipe transport + server | `texmod-host::pipe`, `server` | tests round-trip over a real Windows named pipe; server broadcast test |
| Launcher (drop-in d3d9.dll + restore) | `texmod-host::launcher` | test installs/restores; refuses system directories |
| GUI (Package/Logging/Build) | `texmod-gui` | builds and launches (egui); wired to host server + launcher |

`cargo test --workspace`: 38 tests pass. `cargo clippy --workspace --all-targets` clean.
`cargo fmt` applied.

## Not yet done / unverified

- **In-game selection controls** (numpad `+`/`-`/`*`/`/`, log key): not implemented; only
  save-all logging is wired.
- **Launcher injection**: delivery is the drop-in `d3d9.dll` method; process injection/"add
  game" is not implemented.
- **Release packaging**: the 32-bit (`i686-pc-windows-msvc`) build exists and its exports are
  undecorated (`#[export_name]`, verified in `backends/dx9/tests/exports.rs`); a release workflow
  is still to be added.

## Suggested next steps

1. Implement the numpad selection + log-key controls and the "replace overlay".
2. Add a release workflow for the x86 proxy.
3. Optional: `D3DPOOL_DEFAULT` copy-to-`SYSTEMMEM` hashing and `UpdateSurface`/`UpdateTexture`
   hooks, if a future capture misses textures (none did in the NFSU2 race above).
