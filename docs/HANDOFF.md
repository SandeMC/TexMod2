# TexMod2 — Handoff / next-agent prompt

You are continuing **TexMod2**, a from-scratch Rust recreation of the classic Windows Direct3D 9
texture tool **TexMod** (RS, 2006). Repo: `D:\GitHub\TexMod2` (git, `master`, HEAD ~ `b481042`).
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
cargo test --workspace          # 36 tests, all green as of the last commit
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
  ZipCrypto with the fixed 42-byte password), `.def`/`.log`, `quick_checksum`, DDS parse/decode
  (BC1–BC5 + uncompressed) **and** `wrap_dds` write, package model, IPC protocol + framed transport.
  - Verified: reads real `fixtures/tpf/*.tpf` (111/112 entries) and real `NFSU2.tpf`; sampled
    rebuild round-trips byte-identical; decodes a real 1024×1024 DXT3.
- `crates/texmod-cli` (`texmod2`): `tpf info|extract|build`, `hash`, `def`, `dds info|to-ppm`.
- `crates/texmod-host`: connection handshake; **Windows named-pipe server** (peek-based, multi-game,
  broadcast); `launcher` (installs proxy as `d3d9.dll`, restores originals, refuses system dirs).
  - Verified by unit tests including a real named-pipe round-trip.
- `backends/dx9`: 32-bit `d3d9.dll` proxy. Exports verified (undecorated `Direct3DCreate9`/
  `Direct3DCreate9Ex`) by parsing the PE export table (`backends/dx9/tests/exports.rs`).
  - Hooks: `IDirect3D9::CreateDevice`/`CreateDeviceEx`; device vtable `CreateTexture`(23),
    `SetTexture`(65), `EndScene`(42); texture vtable `LockRect`(19), `UnlockRect`(20). Replacement
    via `D3DXCreateTextureFromFileInMemory` (d3dx9_43); opt-in ID3DXFont OSD; save-all DDS logging.
  - **Proxy mechanics VERIFIED** by `tools/d3d9test` (a synthetic 32-bit D3D9 host that links
    `d3d9.dll` by name, so our proxy loads): running it produced a log with
    `create-texture 64x64`, `unlock-rect0`, `set-texture`, `end-scene`. So the hooks fire.
- `crates/texmod-gui`: egui Package/Logging/Build modes wired to the host + launcher; builds+launches.

## The single remaining blocker: exact hash SIZE/bytes

The hash **algorithm is confirmed** as `quick_checksum` (see `docs/re/hash.md`) — the original
OpenTexMod author states it, but did **not** know the `size` passed (`width*height`, `/2`, or `/4`)
nor whether it is over the raw texture data. So we must determine the byte range.

Facts already established (do not re-derive):
- TexMod's saved **BMP and DDS dumps CANNOT validate the hash**: a 256×2 all-zero DDS dump has a
  non-zero filename hash, and two dumps with byte-identical surfaces have different hashes. Both
  formats are re-encoded by D3DX. (`tests/texmod_out_analysis.rs`, `tests/dds_hash_vectors.rs`,
  `tests/hash_fit.rs`, `tests/hash_brute.rs` — all print "0 matches".)
- The **oracle is `fixtures/NFSU2-game/NFSU2/NFSU2.tpf`**: its `texmod.def` has **110 hashes** that
  are TexMod's hashes of the original textures. Match our computed hashes against it.
- Our proxy currently hashes the `LockRect` level-0 surface with **`pitch * rows`** bytes
  (`rows = h` or `ceil(h/4)` for block formats) via `quick_checksum`, and dumps those exact bytes
  to `<%TEMP%|game dir>\texmod2_surfaces\<hash>_<w>x<h>_<fmt>.bin`, with a log at
  `<%TEMP%|game dir>\texmod2_hashes.txt`.

### What the last NFSU2 runs showed (important, do not repeat blindly)

- `texmod2_hashes.txt` contained only `# loaded: Direct3DCreate9`, `# device-created #0`,
  `# end-scene #0` — **no `create-texture`, no `set-texture`**.
- Because the synthetic host proves the hooks work, this means those game sessions never created or
  bound a texture (intro/untextured screen), i.e. the capture window was wrong — **not** a proxy bug.
- A **much earlier** run DID produce 54 hashes (`0x…|256x256|0x00000015` = A8R8G8B8) — so NFSU2
  can be captured; that run presumably reached in-game content.
- An `IDirect3DDevice9Ex` vtable patch was attempted; its QueryInterface failed (no
  `device-ex-vtable` line), so NFSU2 uses the plain `IDirect3DDevice9` vtable (which we patch).
- The latest build logs **every `CreateTexture` with format**, first 5 `SetTexture`, and `EndScene`
  at frames 1/100/1000, to distinguish "not rendering" / "rendering untextured" / "textures".

### Game/environment specifics

- Game: `fixtures/NFSU2-game/NFSU2/SPEED2.EXE` (32-bit DX9). It is **SafeDisc-protected**: the
  **agent cannot launch it** (exits immediately when run via the agent), but **the user can** by
  double-clicking. The proxy is currently installed at `fixtures/NFSU2-game/NFSU2/d3d9.dll`.
- `SPEED2.EXE.i64` (a full IDA database of the game) exists in that folder — usable **offline** by
  the agent to see how the game creates textures/devices if needed.
- Original TexMod (packed with nspack, no static symbols): `reference/binaries/TexMod Loader/...`
  and `fixtures/NFSU2-game/NFSU2/Texmod.exe`. Its logging output is in
  `reference/binaries/TexMod Loader/TexMod/Out` (BMPs + DDS + `TexMod.log`).
- uMod (NOT packed, analyzable): `reference/binaries/uMod/uMod_d3d9_HI.dll` etc.

## Recommended next steps (in order)

1. **Get one in-game capture.** Have the user double-click the game, **start an actual race**, stay
   ~60 s. Then read `texmod2_hashes.txt`. If `create-texture …` + `0x…|WxH|…` lines and
   `texmod2_surfaces\*.bin` appear, proceed to step 2. If the game renders (`#100`/`#999`) but still
   no `create-texture`, hook `UpdateSurface`/`UpdateTexture` too and re-check (the game may upload
   that way).
2. **Pin the size offline.** With the dumped surfaces, compute `quick_checksum` over candidate
   ranges (`w*h`, `w*h/2`, `w*h/4`, `pitch*h`, full surface) for each `.bin` and compare against the
   110 hashes in `NFSU2.tpf`'s def. Pick the range that matches; hard-code it in the proxy and add a
   golden-vector test. (Mirror the approach in `tests/oracle.rs`, which currently compares proxy
   hashes to the def.)
3. If step 1 is not possible soon, the **offline alternative**: open `SPEED2.EXE.i64` in IDA and
   trace the texture-creation path (which device factory, `CreateDevice` vs `Ex`, `LockRect` vs
   `UpdateSurface`) to make sure our hooks cover it.
4. After hashing is locked: implement the numpad selection/log-key controls and the replace overlay
   (parity items the readme references); then release packaging (already have the x86 build + export
   test; a `.def` is not needed since `#[export_name]` yields undecorated exports — verified).

## Gotchas / don't-repeat list

- Do **not** copy the proxy into a system directory (launcher already guards this).
- Do **not** try to launch `SPEED2.EXE` from the agent — SafeDisc exits it; only the user can run it.
- Do **not** re-test BMP/DDS dumps as hash ground truth — proven impossible.
- Do **not** re-add a path change or Ex-vtable patch "just in case" — both already evaluated.
- Diagnostics are written to **both** `%TEMP%` and the game dir now.
- Keep `texmod-core` free of `#[cfg(windows)]`; all game-side hooks must fail open.
