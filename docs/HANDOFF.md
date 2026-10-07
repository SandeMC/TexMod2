# TexMod2 — Handoff / next-agent prompt

You are continuing **TexMod2**, a from-scratch Rust recreation of the classic Windows Direct3D 9
texture tool **TexMod** (RS, 2006). Repo: `D:\GitHub\TexMod2` (git, `master`, HEAD ~ `972c8bb`).
Read `AGENTS.md`, `docs/STATUS.md`, and `docs/re/*.md` first. `reference/` and `fixtures/` are
gitignored study/test material — never copy `reference/` code into `src/`, never ship `fixtures/`.

## Locked decisions (do not relitigate)

- **Scope:** v1 = strict parity with original TexMod on **Windows Direct3D 9**; cross-platform Rust
  core + pluggable backends (further APIs later, not now).
- **Language:** Rust workspace. **Strict parity:** byte-compatible `.tpf` read/write and hashes
  **identical to TexMod** so existing `.tpf` mods work. **No** new heuristics in v1.
- **Injection:** drop-in proxy `d3d9.dll` + a launcher (both behind one `Backend` interface).
- **GUI:** egui. **License:** MIT.

## Build / test / lint

```sh
cargo test --workspace          # 38 tests, all green as of the last commit
cargo clippy --workspace --all-targets
cargo fmt --all
cargo build -p texmod-gui --features gui                 # egui app
cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release  # 32-bit d3d9.dll -> target/i686-pc-windows-msvc/release/texmod_dx9.dll
cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release  # synthetic D3D9 host
```

`i686-pc-windows-msvc` target is installed. IDA Pro 9.1 + `ida-pro` MCP tools are available to the
agent (use them for RE; close sessions when done).

## What is done and VERIFIED (evidence)

- `crates/texmod-core`: TPF read/write (XOR `0x3FA43FA4` over LE `u32` words + tail `0xA4`; ZIP;
  ZipCrypto with the fixed 42-byte password), `.def`/`.log`, DDS parse/decode (BC1–BC5 +
  uncompressed) **and** `wrap_dds` write, package model, IPC protocol + framed transport.
  - Verified: reads real `fixtures/tpf/*.tpf` (111/112 entries) and real `NFSU2.tpf`; sampled
    rebuild round-trips byte-identical; decodes a real 1024×1024 DXT3.
- **Texture hash — RESOLVED AND VERIFIED.** TexMod's checksum is a reflected CRC-32
  (poly `0xEDB88320`, init `0xFFFFFFFF`) **without the final XOR**, computed over
  `BitsPerPixel(format) * width * height / 8` bytes from the start of the locked level-0 surface
  (pitch ignored). Equivalently `!crc32fast::hash(data)`. This reproduces **68/69** of original
  TexMod's own DDS dumps that are named with their hash (`tests/hash_vectors.rs`); the one miss is
  the sentinel `0` TexMod writes when it fails to hash. Source: the uMod C++ source
  (`reference/src/texmod/uMod_DX9/Mod_TextureFunction.cpp`, which credits RS) — see
  `docs/re/hash.md`. The old `quick_checksum` theory was wrong (it yields 0 for all-zero surfaces;
  CRC-32 does not).
- `crates/texmod-cli` (`texmod2`): `tpf info|extract|build`, `hash`, `def`, `dds info|to-ppm`.
- `crates/texmod-host`: connection handshake; **Windows named-pipe server** (peek-based, multi-game,
  broadcast); `launcher` (installs proxy as `d3d9.dll`, restores originals, refuses system dirs).
  - Verified by unit tests including a real named-pipe round-trip.
- `backends/dx9`: 32-bit `d3d9.dll` proxy. Exports verified (undecorated `Direct3DCreate9`/
  `Direct3DCreate9Ex`) by parsing the PE export table (`backends/dx9/tests/exports.rs`).
  - Hooks: `IDirect3D9::CreateDevice`/`CreateDeviceEx`; device vtable `CreateTexture`(23),
    `SetTexture`(65), `EndScene`(42); texture vtable `LockRect`(19), `UnlockRect`(20). Hashing now
    uses the confirmed CRC-32 over `bits*w*h/8` bytes of the locked level-0 buffer. Replacement via
    `D3DXCreateTextureFromFileInMemory` (d3dx9_43); opt-in ID3DXFont OSD; save-all DDS logging.
  - **Proxy mechanics VERIFIED** by `tools/d3d9test` (a synthetic 32-bit D3D9 host that links
    `d3d9.dll` by name, so our proxy loads): running it produced a log with
    `create-texture 64x64`, `unlock-rect0`, `set-texture`, `end-scene`. So the hooks fire.
- `crates/texmod-gui`: egui Package/Logging/Build modes wired to the host + launcher; builds+launches.

## What remains

1. **In-game capture (needs a human).** The proxy is installed at
   `fixtures/NFSU2-game/NFSU2/d3d9.dll` and now computes the correct hash. Have the user
   double-click `SPEED2.EXE` (the agent cannot — SafeDisc), **start an actual race**, and stay
   ~60 s. Then read `texmod2_hashes.txt` and run `cargo test -p texmod-core --test oracle`.
   Success = `create-texture` lines, `0x…|WxH|fmt` hashes, and `texmod2_surfaces\*.bin`, with the
   hashes present in `NFSU2.tpf`'s def.
   - Prior runs only logged `# loaded` / `# device-created` / `# end-scene` (intro/untextured
     screens) — **not** a proxy bug. If the game renders (`#100`/`#999`) but still logs no
     `create-texture`, hook `UpdateSurface`/`UpdateTexture` too.
2. **Parity features.** Numpad controls — `+`/`-` select next/previous texture, `*` filter drawn
   textures, `/` reset filter, `,` reload the definition file (see `Readme.txt`) — and the
   replacement overlay (OSD already scaffolded).
3. **Release packaging.** The x86 build and undecorated exports exist; add a release workflow.

## Gotchas / don't-repeat list

- Do **not** copy the proxy into a system directory (launcher already guards this).
- Do **not** try to launch `SPEED2.EXE` from the agent — SafeDisc exits it; only the user can run it.
- Do **not** restore `quick_checksum`: it is disproven (see `docs/re/hash.md`).
- Do **not** re-add a path change or Ex-vtable patch "just in case" — both already evaluated.
- Sub-rectangle level-0 `LockRect`s are **skipped** for hashing (fail open): only whole-surface
  locks are hashed, since a rect lock has an offset origin and a smaller mapping. TexMod avoids
  this by locking the whole surface itself; the proxy could do the same if a capture shows misses.

## In-game capture: RESOLVED (2026-10-08)

NFSU2 now captures live: **2041 unique texture hashes** and 2041 surface dumps from one race
session, and **69 of the 110 hashes in `NFSU2.tpf`'s `texmod.def` match exactly**
(`cargo test -p texmod-core --test oracle` → `tpf def hashes: 110 | proxy hashes: 2041 |
intersection: 69`). Captured formats: DXT1/DXT3/DXT5 and A8R8G8B8, all `D3DPOOL_MANAGED`
(`pool=1`), which is why LockRect hashing works. (The 41 unmatched defs are textures this
race/session never loaded — the def spans the whole game.)

The failure mode and fix, kept for the record and for future API backends:

- Symptom: the proxy logged only `# loaded` / `# device-created #0` / `# end-scene #0` /
  `# present #0` — our hooks ran for the first frame, then stopped.
- Cause (named by the `# vtmon` watchdog): the game's ASI stack — Ultimate ASI Loader
  (`dinput8.dll`, v9.7.1) plus `scripts\*.asi` including `NFSUnderground2.WidescreenFix.asi` —
  **restores the `IDirect3DDevice9` vtable to the pristine `C:\WINDOWS\system32\d3d9.dll`
  functions** shortly after we patch it, silencing our hooks:

```
# vtmon create-texture slot=23 REPLACED by 0x… in C:\WINDOWS\system32\d3d9.dll
# vtmon set-texture   slot=65 REPLACED by 0x… in C:\WINDOWS\system32\d3d9.dll
# vtmon end-scene     slot=42 REPLACED by 0x… in C:\WINDOWS\system32\d3d9.dll
# vtmon present       slot=17 REPLACED by 0x… in C:\WINDOWS\system32\d3d9.dll
```

- Fix: the proxy **hook-locks** its slots (`start_vtable_monitor`): a 100 ms watchdog detects the
  change, re-installs our hook, and records the displaced pointer so our hook still chains through
  it. It does **not** remove or disable `dinput8.dll`/the widescreen fix. Bounded (50 retries per
  slot), read-only until a change, fail-open.

Note: NFSU2 also creates a few `D3DPOOL_DEFAULT` textures (IDA: `sub_5BC5D0`/`sub_5BA060`), which
are not lockable. None appeared in this capture (all `pool=1`), but the `D3DPOOL_DEFAULT`
copy-to-`SYSTEMMEM` path is still unimplemented if a future capture misses them.
- Diagnostics are written **next to the game executable only** (no `%TEMP%` copies).
- Keep `texmod-core` free of `#[cfg(windows)]`; all game-side hooks must fail open.
