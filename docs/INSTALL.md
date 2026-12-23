# Installing and using TexMod2

TexMod2 is a Direct3D 9 texture finder and replacer for Windows games. It is an independent,
MIT-licensed implementation of the TexMod workflow: it reads and writes `.tpf` packages,
produces TexMod-compatible texture hashes, and adds a native desktop app, in-game overlay,
texture browser and mod-authoring tools.

## Download and run

Release builds are standalone executables; there is no installer or archive to unpack.

| Platform | Release asset | Requirements |
|---|---|---|
| Windows x64 | `texmod2-gui.exe` | 64-bit Windows 10/11 and the Microsoft Visual C++ 2015-2022 Redistributable (x64, plus x86 for 32-bit games). |
| Linux x64 | `texmod2-gui-linux-x86_64` | x86_64 Linux with an X11 or Wayland desktop, fontconfig, and Steam with Proton for Windows games. |

Windows: run `texmod2-gui.exe`. The app embeds the 32-bit and 64-bit DX9 proxies and injector
helpers and extracts verified copies on demand under `%LOCALAPPDATA%\TexMod2\tools`.

Linux:

```sh
chmod +x texmod2-gui-linux-x86_64
./texmod2-gui-linux-x86_64
```

The Linux build is a native application. Windows games and the Windows injector helper run
through Proton; see [Linux / Proton](#linux--proton) below.

## Quick start

1. On the **Game** tab, click **Add** and choose the game's executable, or open the **Steam
   library** picker and choose an installed game. The library remembers per-game packages,
   launch arguments, DX9 switches, delivery choice and an optional launcher executable.
2. Add packages in **Packages** with **Add packages...**. `.tpf`, `.zip` and single hash-named
   texture files are supported. Order the list so the package that should win conflicts is on
   top, and tick the packages to enable. Conflicts between enabled archives are reported by
   archive name.
3. Choose a **Delivery** method (leave it on `Auto`) and press **Play**.
4. To make the mods self-contained, press **Install** and confirm the portable-install prompt.
   **Uninstall** removes the portable TexMod2 files again.

While a game started by TexMod2 is running, **Play** becomes **Force stop**. It asks for
confirmation, ends the game process and lets the normal cleanup restore or remove temporary
files.

## Delivery methods

`Auto` tries the following in order, stopping at the first method that works:

1. **Inject (no files)** starts the game suspended, loads the matching proxy and installs its
   Direct3D 9 hooks before the game's first frame. Nothing is written into the game folder.
   For Steam games TexMod2 also supplies `SteamAppId`/`SteamGameId`; if a game still requires
   the Steam client, enable **Launch through Steam**.
2. **ASI** copies the proxy in as `texmod2.asi`. It is chosen automatically only when the game
   folder contains a real ASI loader. It adds one file; Play removes it again when the game
   exits.
3. **Drop-in proxy** copies the proxy in as `d3d9.dll`, backing up an existing
   `d3d9.dll.texmod2-backup` if one is present. Play restores the backup when the game exits.

Choosing `Inject`, `ASI` or `Drop-in proxy` explicitly reports an error instead of silently
switching method. Only the proxy, injector helper and game with matching bitness can work
together; TexMod2 detects the game's architecture and picks the matching embedded pair.

### Launch options

- **Launch options**: arguments appended to the game command line, for example
  `-windowed -res=1920x1080`. Quotes group words containing spaces.
- **Add DX9 options**: appends `-dx9 -directx9 -d3d9` without duplicating switches already
  present. This helps games with several renderers select Direct3D 9.
- **Launch through Steam**: starts the game with `steam -applaunch <appid> <args>`. The App ID
  is read from `steam_appid.txt` or the library's `appmanifest_<id>.acf`. Because Steam starts
  the process, injection cannot run first; `Auto` uses ASI or the drop-in proxy for this run.
- **Launcher**: an optional launcher executable. TexMod2 starts it and injects the proxy into
  the selected game process once it appears. Useful for store clients and launcher stubs.
  This is best-effort for a process that is already running; ASI and drop-in remain the
  deterministic choices. On Linux the launcher must be a Windows executable and runs through
  Proton.

Several games can run at the same time from one TexMod2 instance. Each enabled library entry
keeps its own running state, package list and launch settings.

## Portable install

**Install** is always a portable install: TexMod2 writes either `texmod2.asi` (with a real ASI
loader) or `d3d9.dll`, embeds its portable flag in that file, and writes
`texmod2.portable.json` next to the game. It offers to copy the enabled `.tpf` packages into
`texmod2\packages`; existing different files are never overwritten.

The resulting game is self-contained and runs without TexMod2 or any GUI. The proxy reads
`texmod2.portable.json` and applies the listed packages. In portable mode the overlay, hotkeys,
texture capture, dumping, original cache and proxy log are disabled; only texture replacement
runs. To change mods, use TexMod2 to enable the new packages and install again, or run the game
through Play/TexMod2 with the desired packages loaded.

Install and uninstall checks require a genuine TexMod2 proxy: a PE export table plus the
TexMod2 marker, not just a filename. Another application's `d3d9.dll` or `texmod2.asi` is not
claimed, overwritten or removed as if it were TexMod2. Temporary copies created by Play are
removed or restored when the game exits.

Manual use is also possible: build or extract the proxy, copy it next to the game executable
as `d3d9.dll` (never rename it to `d3d9.dll` in a Windows system folder), and delete it to
uninstall. Keep a backup of any original local `d3d9.dll`.

## Chaos Mix

Chaos Mix creates a new package by transplanting textures from a donor folder into a target
game's texture slots.

1. Extract the textures from a donor game (Textures tab - Save All, or select and export your
   chosen textures using the overlay).
2. Launch the target game at least once with TexMod2 and make sure all the textures you want
   to see replaced were loaded by the game at least once. You can close the game after that.
3. Generate the mix using the buttons below, then ensure it's enabled in Setup and start the
   game with TexMod2 - you should now see the Chaos Mix in action.

The target game's texture addresses are cached per game (hashes and dimensions only, never
texture images) when a TexMod2 session ends. Donor and replace percentages are adjustable;
replace defaults to 100%. Safe modes prefer equal sizes or matching aspect ratios; the
**Any size/aspect (unsafe)** mode rescales any donor to any target. ATI1/ATI2 normal-map slots
are skipped and the mix always contains at least one texture. After building, TexMod2 can ask
whether to add the new package to the target game's loaded packages.

## Textures, logging and the overlay

- **Textures** shows every texture reported by the running game, with preview, named export
  and **Save all**. Exporting under a custom name records `0xHASH|<name>` in `texmod.log` so the
  hash is preserved.
- **Logging** controls the output folder, output format (DDS, PNG, TGA, BMP or JPG), Save all
  as textures load, Cache originals, overlay visibility and opacity, green highlight and the
  in-game keys.
- **Cache originals** disables package replacement while enabled and writes one original DDS
  per texture hash to the per-user cache. The explorer can compare a project file with that
  original even without the game running; **Save original** works offline.
- **Overlay** (`F8` by default, configurable in Logging): a thumbnails browser with preview,
  search, extraction and a **Freeze viewport** picker for clicking a texture in a captured
  frame. Selected textures are tinted green in the game. While the overlay is open, mouse
  input is captured by the overlay; closing it returns input to the game.
- Default in-game controls: numpad `+`/`-` select next/previous texture, `*` filters to
  textures currently drawn, `/` resets the filter, and `,` reloads edited packages from disk.
  The overlay keys are rebindable in Logging.

## Package and texture tools

- **Build** has two modes: **New package** (source folder to package) and **Update existing
  package** (`base.tpf` plus edited folder to updated package). A source can be a texture
  folder, an imported `.tpf`/`.zip`, or an extraction/merge of the packages enabled on Setup.
  If a `.def`/`.log` manifest is found, a prompt lets you inspect and use or ignore it.
- **Convert** encodes loose PNG/JPEG/BMP/TGA files to DDS, including automatic DXT1/DXT5
  compression and mipmaps; **Split alpha** writes `<name>_a.png` masks.
- **Texture explorer** provides virtualized list and grid views, inline rename with hash
  preservation, format conversion, compression warnings and an edited-versus-original
  comparison.
- **Supported mod formats**:
  - TexMod `.tpf` packages;
  - uMod-style `.zip` packages with a `texmod.def`, `NAME_0xHASH.ext` entries and/or
    `Comment.txt`;
  - a single `.dds`, `.png`, `.jpg`, `.bmp` or `.tga` with the target hash in its filename
    (for example `car_paint_0x11223344.png`).

## Where state is stored

TexMod2 stores configuration and diagnostics per user, never in the game folder:

- Windows: `%LOCALAPPDATA%\TexMod2`
- Linux: `$XDG_DATA_HOME/TexMod2` (default `~/.local/share/TexMod2`)
- Override: set `TEXMOD2_DATA_DIR`

Contents include `texmod2.json` (settings and per-game package lists), `texmod2-gui.log`,
`texmod2_proxy.log`, `orig-cache/` (original textures when cached), `address-cache/` (Chaos
Mix address metadata) and `tools/` (verified proxies/injectors extracted from the app). A
legacy `texmod2.json` next to the executable is imported once.

The proxy lifecycle log is written to the state directory for every delivery method. Optional
diagnostics can be redirected or enabled with `TEXMOD2_HASHLOG`, `TEXMOD2_SURFACEDIR` and
`TEXMOD2_DEBUG`. `TEXMOD2_NO_PORTABLE=1` disables portable mode; `TEXMOD2_PORTABLE_DEBUG=1`
allows a portable-mode proxy log.

## Linux / Proton

The desktop app and host are native Linux programs. Selected Windows executables (the game and
the injector helper) run through the Steam Proton installation in the game's prefix; packages,
Play, Install, Chaos Mix, overlay settings and logs behave like they do on Windows.

- Play launches the selected game executable through Proton (`proton run <exe> <args>`) unless
  **Launch through Steam** is enabled, in which case Steam starts it with `steam -applaunch`.
- `Auto` delivery follows the same Inject, ASI, then drop-in order. The optional **Launcher**
  helper must be a Windows executable and runs through Proton in the target game's prefix.
- The host writes `texmod2-ipc.json` into the game folder before launch with a random loopback
  port and token. The Windows proxy connects to `127.0.0.1:<port>` and authenticates; Windows
  hosts keep using the named pipe.
- Portable Install writes `texmod2.asi` or `d3d9.dll` into the Proton prefix together with
  `texmod2.portable.json`; enabled packages can be copied into `texmod2/packages`.
- Proton is discovered from installed Steam tools. Override it with
  `TEXMOD2_PROTON=/path/to/proton`. Steam games use their `compatdata/<appid>` prefix;
  non-Steam games use `~/.local/share/TexMod2/proton-prefix`.

## Build from source

Requirements: Rust stable and Cargo. Windows needs Visual Studio's C++ build tools and the
`i686-pc-windows-msvc`/`x86_64-pc-windows-msvc` Rust targets. Linux needs the Slint/winit
development packages.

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

`build.bat` runs these steps and stages `dist/texmod2-gui.exe`. Build the proxies and injector
helpers before the GUI so they are embedded. `cargo build -p texmod-cli --release` produces the
optional CLI at `target/release/texmod2.exe`.

Linux (Ubuntu/Debian package names):

```sh
sudo apt-get install pkg-config libfontconfig1-dev libxkbcommon-dev libwayland-dev \
  libx11-dev libxcb1-dev libxrandr-dev libxi-dev libxcursor-dev libgl1-mesa-dev
# Make the Windows-built release artifacts available, then:
TEXMOD2_REQUIRE_BUNDLE=1 \
TEXMOD2_BUNDLE_PROXY_X86=/path/to/texmod_dx9_x86.dll \
TEXMOD2_BUNDLE_PROXY_X64=/path/to/texmod_dx9_x64.dll \
TEXMOD2_BUNDLE_INJECTOR_X86=/path/to/texmod-inject-x86.exe \
TEXMOD2_BUNDLE_INJECTOR_X64=/path/to/texmod-inject-x64.exe \
cargo build -p texmod-gui --features gui --release
```

The Linux result is `target/release/texmod2-gui`; rename or copy it to
`texmod2-gui-linux-x86_64`. The bundle environment variables point at the Windows proxy DLLs
and injector helpers that the Linux app embeds and extracts under `~/.local/share/TexMod2/tools`.

`.github/workflows/release.yml` automates both platforms. Pushing a tag matching `v*` builds
the executables and creates a GitHub Release with exactly these raw assets:

- `texmod2-gui.exe`
- `texmod2-gui-linux-x86_64`

A manual workflow run builds the same executables as workflow artifacts without creating a
release. `.github/workflows/ci.yml` runs formatting, linting, build checks and tests on Windows
and Linux.

Tests and lint:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests that depend on development-only fixtures or reverse-engineering material skip cleanly
when those directories are absent. Detour tests run separately per target architecture:
`cargo test -p texmod-dx9 --target i686-pc-windows-msvc --lib` and the same with
`x86_64-pc-windows-msvc`.

## CLI reference

The CLI is optional and is not part of the release assets.

```sh
texmod2 hash surface.bin
texmod2 package info mod.tpf
texmod2 package extract mod.zip out/
texmod2 package check mod.tpf
texmod2 package merge out.tpf a.tpf b.zip
texmod2 package convert mod.tpf mod.zip
texmod2 convert in.dds out.png
texmod2 convert in.png out.dds --compress auto --no-mipmaps
texmod2 convert-dir textures --to dds --compress auto --recursive
texmod2 convert-dir textures --split-alpha
texmod2 tpf info mod.tpf
texmod2 tpf extract mod.tpf out/
texmod2 tpf def mod.tpf
texmod2 tpf build def.txt out.tpf --comment "my mod"
texmod2 tpf build-dir textures out.tpf --compress auto
texmod2 tpf update base.tpf edited/ updated.tpf
```

On Windows, `texmod2 inject --exe game.exe --dll texmod_dx9.dll [-- game args]` starts a game
with the proxy injected and writes no files into the game folder. Run `texmod2 --help` for all
commands and options.

## Safety notes

- **Do not use TexMod2 with anti-cheat-protected or online multiplayer games.** It modifies a
  running game process and textures; anti-cheat systems can detect this and ban accounts. Use
  it for offline single-player games.
- **Never place `d3d9.dll` in a Windows system directory** (`System32`, `SysWOW64`, `WinSxS`).
  A proxy belongs only next to the game executable or inside a Proton game prefix.
- **Antivirus false positives**: the injector helper is an unsigned process injector; the
  release bundles it as embedded data inside `texmod2-gui.exe` and it keeps normal Windows
  version metadata. Some security products may flag an extracted helper heuristically. If that
  happens, restore it, add an exclusion for the TexMod2 state directory, and consider reporting
  the false positive to your antivirus vendor. ASI and drop-in delivery use only the proxy DLL.

## License and credits

TexMod2 is MIT-licensed; see [`../LICENSE`](../LICENSE). Prior-art acknowledgements and
third-party components are listed in [`CREDITS.md`](CREDITS.md). Format notes are in
[`re/hash.md`](re/hash.md) and [`re/tpf-format.md`](re/tpf-format.md).
