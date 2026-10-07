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
| In-game controls (parity) | `backends/dx9` | numpad `+`/`-` select the current texture, `*` filters to drawn, `/`/`,` reset/reload; configurable log key saves the selected texture as DDS; OSD shows `repl/selection/hash/dims` |
| Replacement hot path (efficiency) | `backends/dx9` | `SetTexture`/`EndScene` return their original via `AtomicPtr`; with no package loaded they pass through with **no lock**; diagnostics are opt-in (`TEXMOD2_DEBUG`), so normal play does no file I/O |
| Release packaging / CI | `.github/workflows/ci.yml`, `docs/INSTALL.md` | fmt + clippy `-D warnings` + tests on `windows-latest`; release job builds/upload `d3d9.dll` (x86), `texmod2.exe`, `texmod2-gui.exe` |
| Named-pipe transport + server | `texmod-host::pipe`, `server` | tests round-trip over a real Windows named pipe; server broadcast test |
| Launcher (drop-in d3d9.dll + restore) | `texmod-host::launcher` | test installs/restores; refuses system directories |
| GUI (Package/Logging/Build) | `texmod-gui` | builds and launches (egui); wired to host server + launcher |

`cargo test --workspace`: 39 tests pass. `cargo clippy --workspace --all-targets` clean.
`cargo fmt` applied.

## Not yet done / unverified

- **Launcher injection**: delivery is the drop-in `d3d9.dll` method; process injection/"add game"
  is not implemented.
- **Replace overlay** is a status line only (no texture preview / green "replaced" tint).
- **`D3DPOOL_DEFAULT` textures**: only lockable (`MANAGED`/`SYSTEMMEM`) surfaces are hashed; none
  were missed in the NFSU2 capture above.

## Suggested next steps

1. Texture-preview / replaced-tint overlay; selection reported to the GUI over IPC.
2. Launcher "add game" via injection for games that don't load a local `d3d9.dll`.
3. Optional `D3DPOOL_DEFAULT` copy-to-`SYSTEMMEM` hashing and `UpdateSurface`/`UpdateTexture`
   hooks, if a future capture misses textures.
