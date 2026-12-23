<p align="center">
  <img src="assets/texmod2-wordmark.png" alt="TexMod2" width="420">
</p>

TexMod2 is an open-source (MIT) recreation of **TexMod**, the classic Direct3D 9 texture
finder and replacer for Windows games. It reads and writes the original `.tpf` package format
and computes TexMod-compatible texture hashes, so existing TexMod mods work unchanged.

The desktop app is a native Rust application with a Slint interface. On Windows it is a single
`texmod2-gui.exe`; on Linux it is a native executable that launches Windows games through
Steam Proton. The in-game overlay, texture browser, package editor and Chaos Mix are built in.

## Download

Release builds publish two standalone executables:

| Platform | File | Notes |
|---|---|---|
| Windows x64 | `texmod2-gui.exe` | 64-bit app; embeds the 32-bit and 64-bit Direct3D 9 proxies and injector helpers. |
| Linux x64 | `texmod2-gui-linux-x86_64` | Native Linux app; make it executable with `chmod +x`. Games and the injector helper run through Steam Proton. |

Windows builds require a 64-bit Windows 10/11 system and the Microsoft Visual C++ 2015-2022
Redistributable (x64, plus x86 for 32-bit games). Linux builds require an x86_64 desktop with
X11 or Wayland, fontconfig, and Steam with Proton installed for Windows games.

No installer is needed. Configuration, logs and caches are written to the per-user state
directory, not next to the executable:

- Windows: `%LOCALAPPDATA%\TexMod2`
- Linux: `$XDG_DATA_HOME/TexMod2` (usually `~/.local/share/TexMod2`)

## Getting started

1. Run the app and choose **Add** on the **Game** tab to select a game executable, or open the
   **Steam library** picker to choose from installed Steam games.
2. Add `.tpf`, `.zip` or single-texture packages in the **Packages** section. Packages are
   stored per game, can be reordered, and are enabled or disabled individually.
3. Leave **Delivery** on `Auto` and press **Play**. `Auto` tries direct injection, then ASI
   loading (only when a real ASI loader is present), then the drop-in `d3d9.dll` proxy.
   File-based methods used by Play are removed or restored when the game exits.
4. Press **Install** to make the mods permanent and portable: TexMod2 writes `texmod2.asi` or
   `d3d9.dll` with the portable flag embedded, plus `texmod2.portable.json`. The game then
   applies the selected packages without TexMod2 running. The confirmation offers to copy the
   enabled packages into `texmod2/packages`.
5. Use **Logging** for texture output, overlay controls and hotkeys. The in-game overlay
   (`F8` by default) provides a thumbnail browser, search, preview, extraction and the
   **Freeze viewport** texture picker.

With **Launch through Steam** enabled, Play starts the game with `steam -applaunch`. Direct
injection cannot pre-load into a Steam-started process, so `Auto` falls back to ASI or the
drop-in proxy for that launch. On Linux, Play runs selected Windows executables and the
injector helper through Proton unless Steam launch is enabled.

## Features

- **Package compat**: `.tpf` (original TexMod), plain `.zip` mods (a `texmod.def`,
  `NAME_0xHASH.dds` entries, optional `Comment.txt`) and single hash-named
  `.dds`/`.png`/`.jpg`/`.bmp`/`.tga` textures.
- **Package manager**: per-game lists, ordering, enabled state, duplicate-hash warnings,
  archive conflict reporting (top package wins), package comments and live reload.
- **Game library and Steam picker**: automatic game name/icon detection, a persistent
  per-game library, Steam library scanning and executable ranking, plus launch arguments,
  optional DX9 switches and a configurable launcher executable.
- **Portable install and identity checks**: `.asi` or `d3d9.dll`, embedded portable mode,
  `texmod2.portable.json`, optional package copy and safe install/uninstall that recognizes
  TexMod2 files by PE exports and marker rather than by filename alone.
- **In-game overlay**: live texture browser with thumbnails, multi-select, green in-world
  highlight of selected textures, texture format/folder controls and extraction from inside
  the game. Mouse input is captured while the overlay is open and released when it closes.
- **Texture browser and logging**: Save all, original-texture cache for before/after
  comparison, named exports that record hashes in `texmod.log`, and a Ctrl+click/Shift+click
  multi-selection shared between the desktop app and overlay.
- **Texture tools and Build**: create or update packages from folders or existing archives,
  import/extract/merge packages, convert between DDS and PNG/JPEG/BMP/TGA, auto DXT1/DXT5
  compression with mipmaps, alpha splitting, and a searchable virtualized texture explorer.
- **Chaos Mix**: randomly transplant textures from a donor folder into a target game.
  1. Extract the textures from a donor game (Textures tab - Save All, or select and export
     your chosen textures using the overlay).
  2. Launch the target game at least once with TexMod2 and make sure all the textures you
     want to see replaced were loaded by the game at least once. You can close the game
     after that.
  3. Generate the mix using the buttons below, then ensure it's enabled in Setup and start
     the game with TexMod2 - you should now see the Chaos Mix in action.

  Donor and replace percentages are adjustable (replace defaults to 100%). Exact-size and
  aspect-ratio modes are available, plus an unsafe any-size mode; normal-map slots are skipped.
  Per-game texture addresses are cached between runs (hashes and dimensions only, never texture
  data) so later mixes work without recapturing the target.
- **Linux and Proton**: native Linux host with the same Play, Install, delivery and launcher
  flow as Windows. The Windows proxy connects to the native host over authenticated loopback
  TCP with a per-launch discovery file. See [`docs/INSTALL.md`](docs/INSTALL.md#linux--proton).

## Command line

The CLI is a separate developer tool, not included in the release assets. Build it with
`cargo build -p texmod-cli --release` to get `target/release/texmod2` (`texmod2.exe` on Windows).

```sh
texmod2 package info mod.tpf                 # inspect a .tpf/.zip/single-texture package
texmod2 package extract mod.zip out/         # unpack to files + texmod.def
texmod2 package check mod.tpf                # validate entries, hashes and definitions
texmod2 package merge out.tpf a.tpf b.zip    # merge packages (first wins)
texmod2 package convert mod.tpf mod.zip      # convert between .tpf and .zip
texmod2 convert tex.dds tex.png              # DDS <-> PNG/JPEG/BMP/TGA
texmod2 convert tex.png tex.dds --compress auto --no-mipmaps
texmod2 convert-dir textures --to dds --compress auto --recursive
texmod2 convert-dir textures --split-alpha   # write <name>_a.png alpha masks
texmod2 tpf build-dir textures mod.tpf --compress --comment "my mod"
texmod2 tpf build def.txt mod.tpf
texmod2 tpf update base.tpf edited/ updated.tpf
texmod2 tpf info mod.tpf
texmod2 tpf extract mod.tpf out/
texmod2 hash surface.bin
```

On Windows, `texmod2 inject --exe game.exe --dll texmod_dx9.dll` starts a game with the proxy
injected and writes no files. Run `texmod2 --help` for the full command list.

## Build from source

Requirements: Rust stable (edition 2021, workspace MSRV 1.74), plus the Visual Studio C++
build tools on Windows or the Slint system libraries on Linux.

Windows:

```powershell
rustup target add i686-pc-windows-msvc x86_64-pc-windows-msvc
cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
cargo build -p texmod-dx9 --target x86_64-pc-windows-msvc --release
cargo build --manifest-path tools/texmod-inject/Cargo.toml --target i686-pc-windows-msvc --release
cargo build --manifest-path tools/texmod-inject/Cargo.toml --target x86_64-pc-windows-msvc --release
$env:TEXMOD2_REQUIRE_BUNDLE = "1"
cargo build -p texmod-gui --features gui --release
```

`build.bat` runs the Windows steps and stages `dist/texmod2-gui.exe`. The GUI release build
must run after the proxies and injector helpers so they are embedded in the executable.

Linux (Ubuntu/Debian package names):

```sh
sudo apt-get install pkg-config libfontconfig1-dev libxkbcommon-dev libwayland-dev \
  libx11-dev libxcb1-dev libxrandr-dev libxi-dev libxcursor-dev libgl1-mesa-dev
# Supply the Windows release artifacts built above (for example by downloading the
# windows-bundle artifact from the Release workflow), then:
TEXMOD2_REQUIRE_BUNDLE=1 \
TEXMOD2_BUNDLE_PROXY_X86=/path/to/texmod_dx9_x86.dll \
TEXMOD2_BUNDLE_PROXY_X64=/path/to/texmod_dx9_x64.dll \
TEXMOD2_BUNDLE_INJECTOR_X86=/path/to/texmod-inject-x86.exe \
TEXMOD2_BUNDLE_INJECTOR_X64=/path/to/texmod-inject-x64.exe \
cargo build -p texmod-gui --features gui --release
```

On Linux the result is `target/release/texmod2-gui`; the embedded Windows proxy and injector
assets are extracted on demand into `~/.local/share/TexMod2/tools`.

Tests and lint:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Backend detour tests run in their own architecture: `cargo test -p texmod-dx9 --target
i686-pc-windows-msvc --lib` and likewise for `x86_64-pc-windows-msvc`. Tests that need
development-only fixtures or reverse-engineering material skip cleanly when those folders are
absent.

Release automation lives in [`.github/workflows/release.yml`](.github/workflows/release.yml).
Pushing a `v*` tag builds the Windows executable and Linux executable and creates a GitHub
Release containing only those two raw files. Manual runs produce the same executables as
workflow artifacts.

## Documentation

- [Installation and usage](docs/INSTALL.md)
- [Credits and third-party licensing](docs/CREDITS.md)
- [Texture hash](docs/re/hash.md)
- [TPF format](docs/re/tpf-format.md)

## License

MIT. See [`LICENSE`](LICENSE).

Third-party components and prior-art acknowledgements are listed in
[`docs/CREDITS.md`](docs/CREDITS.md). Development-only fixture data and reference material are
not part of this repository or the MIT-licensed distribution.
