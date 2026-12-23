# Credits, prior art, and licensing

TexMod2 is MIT-licensed (see [`LICENSE`](../LICENSE)). It is an independent Rust implementation;
no source code from the original TexMod, uMod, OpenTexMod, TexModTools, TexWizard, or the
dxproxy reference project is present in this repository's source.

## Prior art and interoperability references

These projects were studied for interoperability and workflow parity. Their own licenses remain
in force for their own files and distributions.

- **TexMod** by RS (2006) - original idea, `.tpf` container, texture checksum and the numpad
  control scheme. TexMod2 reproduces the on-disk format and hash so existing mods keep working.
  No TexMod code is included.
- **uMod / Universal Modding Engine** - loose `.zip` mods, single-texture mods, `Comment.txt`,
  live reload and save filtering. TexMod2 implements these behaviours independently.
- **OpenTexMod** - used as a compatibility reference for `.tpf` packages.
- **TexModTools** by Jakob Wapenhensch (CC BY-NC 4.0) - studied for the DDS/PNG, split-alpha,
  auto-DXT1/DXT5 and mipmap workflow. The Rust implementation in
  `crates/texmod-core/src/convert.rs` is original; no TexModTools Python code was copied or
  translated.
- **TexWizard** - studied for its "never overwrite game files" approach. Its game-specific
  global-file substitution is not part of TexMod2.
- **dxproxy** - studied as a Direct3D 9 proxy reference. TexMod2's proxy is an independent
  implementation and does not copy it.

## Bundled third-party code

- **Dear ImGui v1.91.9b** - MIT; vendored under `backends/dx9/vendor/imgui/` with its
  `LICENSE.txt`. Used for the in-game overlay.
- **Slint** - used for the desktop interface. See the crate metadata and its upstream license
  files.
- **Rust crates** including `rfd`, `image`, `serde`, `serde_json`, `flate2`, `crc32fast`,
  `thiserror`, `windows` and their transitive dependencies - used under their respective
  MIT/Apache-2.0 or compatible licenses. `Cargo.lock` records the exact versions.

The BC1/BC3 block encoder and mipmap generator are original implementations of the publicly
documented S3TC/DXT block layouts; they do not incorporate third-party encoder source.

## Development-only material

Reverse-engineering notes and game/test assets that were used locally during development are
not part of this repository or the MIT-licensed distribution. Nothing from that material is
included in the source or release executables. Published format notes under `docs/re/` describe
the interoperability facts implemented by TexMod2.
