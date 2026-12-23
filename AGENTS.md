# TexMod2 contributor guide

TexMod2 is an MIT-licensed, independent Rust implementation of the TexMod Direct3D 9 texture
finder/replacer. The repository contains a native desktop app, the Windows DX9 in-process proxy,
the host/injector, a CLI and supporting libraries.

## Repository layout

- `crates/texmod-core` - cross-platform library with no OS or graphics dependencies: `.tpf`,
  `.zip`/single-texture and `.def` parsing, TexMod texture hash, DDS decode/encode and
  conversion, project/manifest handling, package model, Chaos Mix, address cache, IPC protocol
  and framing.
- `crates/texmod-host` - Windows/Linux host: IPC server (named pipe on Windows, authenticated
  loopback TCP on Linux), game/process discovery, delivery planning, injection helper launcher,
  portable installer/identity checks, Steam/Proton launching, Wine path helpers and per-user
  state directories.
- `crates/texmod-gui` - Slint desktop app (`ui/app.slint` plus `src/main.rs`); enable it with
  `--features gui`.
- `crates/texmod-bundle` - embeds the 32/64-bit proxies and injector helpers into the GUI
  executable and extracts verified copies on demand.
- `crates/texmod-cli` - developer/headless CLI (`texmod2`).
- `backends/dx9` - Windows Direct3D 9 proxy (`d3d9.dll`), 32-bit and 64-bit; vendors Dear ImGui
  for the in-game overlay.
- `tools/texmod-inject` - standalone Windows injector helper (own Cargo workspace/lockfile).
- `tools/d3d9test` - standalone synthetic Direct3D 9 test host, including a local wrapper DLL.
- `.github/workflows` - `ci.yml` checks both platforms; `release.yml` publishes raw release
  executables.
- `docs` - user documentation, credits and published format notes.

Local-only directories are gitignored and must not be committed: `target/`, `dist/`,
`.scratch/`, `.agents/`, `fixtures/` and `reference/`. `fixtures/` and `reference/` hold
development/test material; tests that need them skip cleanly when they are absent.

## Build

Windows release build order matters because the GUI embeds the other artifacts:

```powershell
rustup target add i686-pc-windows-msvc x86_64-pc-windows-msvc
cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
cargo build -p texmod-dx9 --target x86_64-pc-windows-msvc --release
cargo build --manifest-path tools/texmod-inject/Cargo.toml --target i686-pc-windows-msvc --release
cargo build --manifest-path tools/texmod-inject/Cargo.toml --target x86_64-pc-windows-msvc --release
$env:TEXMOD2_REQUIRE_BUNDLE = "1"
cargo build -p texmod-gui --features gui --release
```

`build.bat` runs the Windows steps and stages `dist/texmod2-gui.exe`. Building without
`--features gui` produces only a stub binary; release builds always include the feature.

Linux prerequisites (Ubuntu/Debian package names): `pkg-config libfontconfig1-dev
libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev libxrandr-dev libxi-dev libxcursor-dev
libgl1-mesa-dev`. The Windows proxy DLLs and injector helpers are Windows PE artifacts; build
them on Windows first, then point the bundle build at them:

```sh
TEXMOD2_REQUIRE_BUNDLE=1 \
TEXMOD2_BUNDLE_PROXY_X86=/path/to/texmod_dx9_x86.dll \
TEXMOD2_BUNDLE_PROXY_X64=/path/to/texmod_dx9_x64.dll \
TEXMOD2_BUNDLE_INJECTOR_X86=/path/to/texmod-inject-x86.exe \
TEXMOD2_BUNDLE_INJECTOR_X64=/path/to/texmod-inject-x64.exe \
cargo build -p texmod-gui --features gui --release
```

The result is `target/release/texmod2-gui`. `TEXMOD2_REQUIRE_BUNDLE` makes a missing asset a
build error; without it empty bundle slots are compiled and callers fall back to external files.
`build.rs` in `texmod-bundle` copies each source into `OUT_DIR` and emits an
`include_bytes!` table.

The CLI is built with `cargo build -p texmod-cli --release` (`target/release/texmod2.exe` on
Windows, `texmod2` on Linux). Usage is available from `texmod2 --help`.

## Test and lint

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p texmod-dx9 --target i686-pc-windows-msvc --lib
cargo test -p texmod-dx9 --target x86_64-pc-windows-msvc --lib
```

Harness E2E tests use `tools/d3d9test/target/<triple>/release/d3d9test.exe` and the matching
proxy under `target/<triple>/release/texmod_dx9.dll`; build those first for the architecture
being tested. They skip when the harness/proxy is not built or the named pipe is unavailable.
Linux host tests run with `cargo test -p texmod-host --lib --test ipc_tcp` in addition to the
core/CLI tests.

## Architecture and invariants

- **Compatibility:** TexMod's texture hash is reflected CRC-32 (`0xEDB88320`, init `0xFFFFFFFF`)
  without the final XOR, over the first `bits * width * height / 8` bytes of the locked level-0
  surface (pitch ignored). Package formats are `.tpf`, uMod `.zip`, single hash-named textures
  and plain folders plus `.def` manifests. Keep `texmod-core` free of OS-specific code.
- **Two architectures:** 32-bit and 64-bit games require matching proxy DLLs and injector
  helpers. `texmod-host::pe` inspects PE bitness/imports/exports; never mix architectures.
- **Fail open:** game-side hooks and detours must never crash the host game. Bad pointers or
  unsupported prologues skip/revert rather than jumping. Only one TexMod2 module may hook a
  process; the first claims a per-process mutex and the GUI/CLI removes other methods'
  artifacts before launching. The backend logs go to the state directory.
- **Delivery:** GUI Play uses `Auto` (Inject -> ASI only with a real loader -> drop-in proxy) or
  an explicit method. File-based Play methods are ephemeral and restored/removed on game exit.
  **Install** is always the portable install: `.asi` or `d3d9.dll` with the embedded portable
  flag plus `texmod2.portable.json`; enabled packages are optionally copied to
  `texmod2/packages` without overwriting a different file. The proxy ignores texture bytes in
  config and supports subset/order/auto-discovery. Portable mode disables overlay, hotkeys,
  capture, dumping, cache writes and proxy logging unless debug env enables logs. Uninstall and
  install must only recognize genuine TexMod2 PEs (PE exports + marker), never a foreign file
  that happens to share a name.
- **IPC and state:** Windows uses a named pipe (`TexMod2`); Linux uses a loopback TCP listener
  with a random per-run token and a `texmod2-ipc.json` discovery file in the game folder. State
  lives in `%LOCALAPPDATA%\TexMod2` or `$XDG_DATA_HOME/TexMod2`/`~/.local/share/TexMod2`
  (override with `TEXMOD2_DATA_DIR`), never next to the exe. A legacy next-to-exe config is
  imported once.
- **Linux/Proton:** the host/GUI are native Linux programs. Windows games and the Windows
  injector helper run through Proton (`texmod-host::proton`, `proton run`, `TEXMOD2_PROTON`
  override). Play mirrors Windows: direct Proton launch unless "Launch through Steam" is
  enabled, same delivery chain and optional launcher helper. Steam games use their
  `compatdata/<appid>` prefix; non-Steam games use a state-dir prefix. Paths crossing the Wine
  boundary convert between Linux `/...` and Wine `Z:\...`.
- **GUI:** Slint sheet is `crates/texmod-gui/ui/app.slint`, logic in `src/main.rs`. The app is
  a single executable with embedded proxies/injectors. Release builds use the Windows GUI
  subsystem (no console window); debug builds and tests keep the console for logs. Keep UI copy
  compact: package conflicts list only archive names that share textures; Chaos Mix uses the
  three-step instruction text and headings `1 - Donor folder`, `2 - Target game`, `3 - Mix
  options` with the dynamic target info line under the target heading. Install shows the
  confirmation immediately, before probing the game or planning package copies. After building
  a package, prompt whether to add it to the loaded package list.
- **Release workflow:** `.github/workflows/release.yml` runs on `v*` tags and
  `workflow_dispatch`. Windows builds the proxies/helpers and `texmod2-gui.exe`; Linux downloads
  the Windows bundle and builds the native ELF that embeds it. Tag runs create a GitHub Release
  containing exactly `texmod2-gui.exe` and `texmod2-gui-linux-x86_64` as raw files (no archives).
  Do not add installers, debug symbols or intermediate artifacts to the release assets.

## Conventions

- Rust 2021, standard `rustfmt`; no new exceptions without a note.
- Use UTF-8 for docs. Keep user-facing docs (`README.md`, `docs/`) accurate and free of local
  paths, personal data and internal session notes.
- No source from `reference/`, fixtures, third-party mod tools or game assets may be copied into
  the repository. Third-party dependencies are allowed under their compatible licenses and must
  be reflected in `docs/CREDITS.md`; bundled Dear ImGui retains its license file.
- Do not commit generated build output (`target/`, `dist/`), logs, caches or local test data.
- Never push, publish a release, tag or open a PR unless explicitly asked. Keep commits focused.

## Interoperability constants

- TPF XOR key: `0x3FA43FA4`, applied as little-endian `u32` words; trailing 1-3 bytes XORed
  with `0xA4` each. TexMod2 does not trim trailing zero bytes after de-obfuscation.
- TPF body: standard ZIP with ZipCrypto-encrypted entries using the fixed 42-byte password in
  `crates/texmod-core/src/zipcrypto.rs`; optional `texmod.def`.
- Definition format: `0xCHECKSUM|path/to/texture.ext`.
- Texture checksum: reflected CRC-32 (poly `0xEDB88320`, init `0xFFFFFFFF`, no final XOR), i.e.
  `!crc32fast::hash(data)`, over the first `bits_per_pixel * width * height / 8` bytes of level-0
  surface data. See `docs/re/hash.md`.
- Default in-game controls: F8 toggles the overlay; numpad `+`/`-` select previous/next,
  `*` filters to textures drawn this frame, `/` resets the filter, `,` reloads packages. Keys
  are rebindable in Logging.
