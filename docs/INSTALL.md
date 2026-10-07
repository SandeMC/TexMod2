# Installing and using TexMod2

TexMod2 replaces the classic **TexMod** Direct3D 9 texture finder/replacer. It reads and writes the
original `.tpf` package format and produces texture hashes identical to TexMod, so existing `.tpf`
mods keep working. This page covers building it and the three ways to use it.

## Build

```sh
cargo build                                     # fast: core + CLI
cargo build --workspace                         # core, CLI, host, GUI, DX9 proxy
cargo build -p texmod-gui --features gui        # egui desktop app
cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release   # 32-bit proxy
```

Artifacts:

- `target/release/texmod2.exe` — headless CLI.
- `target/release/texmod2-gui.exe` — egui GUI (needs `--features gui`).
- `target/i686-pc-windows-msvc/release/texmod_dx9.dll` — the proxy; ship it as **`d3d9.dll`**.

Most Direct3D 9 games are 32-bit, so build the proxy for `i686-pc-windows-msvc`.

## Usage modes

### 1. Drop-in proxy `d3d9.dll`

Windows loads `d3d9.dll` from the game's own folder before the system copy. To use the proxy
without the GUI:

1. Build the 32-bit proxy (see above).
2. Copy `texmod_dx9.dll` next to the game executable and rename it to `d3d9.dll`.
3. Start the game. The proxy hooks Direct3D 9, hashes textures, and applies matching replacements.
4. To uninstall, delete the proxy `d3d9.dll` (or restore the copy the launcher saved).

### 2. GUI launcher ("Launch game")

Run `texmod2-gui.exe`. In **Package** mode, set the **Proxy DLL** path, click **Launch game…**,
and pick the game executable. The launcher installs the proxy as `d3d9.dll` beside that executable,
starts the game, and restores the original layout when the game exits. If a real `d3d9.dll` is
already there, the launcher preserves it for restore.

### 3. Package / Logging / Build modes

- **Package** — load one or more `.tpf`/`.zip` packages, enable them, and order them (the top of
  the list wins when two packages replace the same texture). Start the local server and **Commit to
  games** to push replacements to a running, hooked game.
- **Logging** — capture textures loaded by the game to an output folder (DDS, PNG, TGA, BMP, or
  JPG). "Save all textures" dumps every hashed surface; the in-game keys are numpad `+`/`-` to
  select, `*` to filter drawn textures, `/` to reset, `,` to reload the definition file.
- **Build** — turn a definition file (`.log`/`.def`) plus the corresponding textures into a new
  `.tpf` package.

## Where `d3d9.dll` goes

The proxy **must** sit in the same folder as the game executable (`game.exe` next to `d3d9.dll`).
The launcher refuses to install anywhere else.

> **Never copy `d3d9.dll` into a Windows system directory** (`C:\Windows\System32`,
> `C:\Windows\SysWOW64`, or `WinSxS`). Doing so hijacks the real Direct3D 9 library for every
> program on the machine and can leave Windows unable to start games or the desktop correctly.

## Anti-cheat and online use

Like the original TexMod, TexMod2 modifies a running game's process and textures. **Do not use it
with anti-cheat-protected or online/multiplayer games.** Such systems may detect it as cheating and
your account can be permanently banned. Use TexMod2 for offline/single-player games only.

## Diagnostics

The proxy writes a hash log and, when logging, per-surface dumps:

- `texmod2_hashes.txt` — one line per hashed texture (`0xHASH|WxH|format`) plus `# event` markers.
- `texmod2_surfaces\` — the exact level-0 bytes that were hashed, named `HASH_WxH_format.bin`.

By default these are written **next to the game executable** (older builds also wrote a `%TEMP%`
copy; current builds write to the game folder only). Override the destinations with the
`TEXMOD2_HASHLOG` and `TEXMOD2_SURFACEDIR` environment variables.

The CLI can reproduce a hash from a dumped surface or any file:

```sh
texmod2 hash texmod2_surfaces\0E174561_256x2_00000015.bin
texmod2 tpf info mod.tpf
texmod2 def texmod.def
```

## License

MIT. See `LICENSE`.
