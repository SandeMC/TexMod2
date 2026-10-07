# Texture hash (recovered)

Status: **algorithm implemented; exact call parameters still to confirm** against the original
binaries via IDA.

## Algorithm

Community notes attribute TexMod's texture identity to a 32-bit rolling checksum, not a real
CRC-32:

```c
DWORD QuickChecksum(DWORD *pData, int size) {
  if (!pData) return 0;
  DWORD sum = *pData;
  for (int i = 1; i < (size / 4); i++) {
    DWORD tmp = pData[i];
    tmp = (DWORD)(sum >> 29) + tmp;
    tmp = (DWORD)(sum >> 17) + tmp;
    sum = (DWORD)(sum << 3) ^ tmp;
  }
  return sum;
}
```

Implemented verbatim in `crates/texmod-core/src/hash.rs::quick_checksum` over 32-bit
little-endian words.

## Still to confirm (Phase 1, IDA)

- The **effective byte length** passed as `size` (candidates: surface `width*height`, `/2`, `/4`).
- **Which bytes** are hashed: the initial create-time data vs. the locked surface data, and how
  pitch/stride is handled.
- Behavior for non-lockable textures (`D3DPOOL_DEFAULT`).

Exact-match hashes are the compatibility bar (every existing `.tpf` must keep working), so this
must be reproduced byte-for-byte.

## Validation

- Unit tests cover the trivial cases (empty → 0, single word → itself) and determinism.
- Golden end-to-end vectors require an original in-game texture paired with its `0xHASH`; the
  fixtures' `0xHASH` values are hashes of the *original* game textures (not of the replacement
  files), so they cannot validate the hash without those originals. Capture paired
  (original texture, hash) samples from a DX9 game in Phase 1 and add them as vectors.

## IDA notes (2026-10-07)

- `reference/binaries/uMod/uMod_d3d9_HI.dll` (session `522beba6`): the texture-save format string
  is `"%ls\\%ls_W%u_F%u_C_%#llX.dds"` (and a `W...` variant). It prints a **64-bit** checksum
  from a texture record at `record+0x18` (low) / `+0x1C` (high). So uMod uses its own 64-bit id
  and its own `<game>_W{width}_F{format}_C_{hash}.dds` naming — distinct from original TexMod's
  32-bit `GAMENAME.EXE_0xHASH.dds`.
- A byte search for the compiled `shr r,0x1D` / `shr r,0x11` pair found only CRT false positives
  in that DLL, so the checksum is not present in that exact shape there.
- `reference/binaries/TexMod Loader/HelixMod Autoload/tmrls.dll` is only a loader stub
  (imports `LoadLibraryA`/`GetProcAddress`/`VirtualProtect`/`VirtualAlloc`/`VirtualFree`;
  6 functions) — not the hashing code.
- The original TexMod hashing DLL is likely the other `tmrls.dll` under
  `reference/binaries/TexMod Loader/Loader/` and/or the packed payload in `Texmod.exe`
  (upstream notes mention nspack), which will need unpacking before the 32-bit checksum and its
  `size` argument can be confirmed.

**Conclusion:** `quick_checksum` remains the working model; confirming the exact `size` argument
and byte source is still an open Phase 1 task and remains the compatibility risk.

## Confirmation (2026-10-08)

The original OpenTexMod author (laetemn, Google Groups "Introduction of OpenTexMod") states the
hash is exactly this `QuickChecksum`, but that he did **not** know the size to pass
(`width*height`, `/2`, or `/4`), nor whether it is computed over the raw texture data. So the
**algorithm is right**; only the byte range/size needs pinning.

Consequence: we no longer need TexMod's saved output. The `NFSU2.tpf` `texmod.def` (110 hashes,
which are TexMod's hashes of the originals) is the oracle. Once our proxy dumps the exact locked
surface bytes, we can test every size hypothesis offline against those 110 hashes and pick the one
that matches.

## Validation evidence (2026-10-07)

- `reference/binaries/TexMod Loader/TexMod/Out` holds 42 textures dumped by **original TexMod**
  (as 32-bit BMP) plus `TexMod.log` mapping `0xHASH|<file>.bmp`.
- Brute-forcing every 32-bit channel permutation (24 orders) x row order x alpha fill over the BMP
  pixel data reproduced **0/42** hashes. So the hash is over the **original D3D surface bytes**
  (typically compressed DXT), not the decoded image TexMod saved. BMP/PNG dumps can't validate it.
- `Texmod.exe` and the loader `tmrls.dll` are nspack-packed (7 strings / 6 functions), so the
  hashing code is not statically visible without unpacking.

### DDS dumps (2026-10-07)

- `TexMod/Out` also has 19 `.dds` dumps named with the hash. `quick_checksum` **and** CRC-32 over
  the DDS surface and the whole file matched **0/19** (`tests/dds_hash_vectors.rs`).
- Decisive: `SPEED2.EXE_0x0E174561.dds` is a 256x2 32-bit texture whose surface is **all zero
  bytes**, yet its filename hash is non-zero; and `0x00000000.dds` and `0x4647A9E4.dds` have
  **byte-identical surfaces** but different hashes. So TexMod's hash is **not a function of the
  saved image** — the DDS/BMP save re-encodes/reorders (D3DX save), so neither dump format can
  validate the hash.
- The hash must therefore be validated against the bytes TexMod actually sees in the D3D call it
  hooks. Our proxy hashes the `LockRect` level-0 surface; the oracle is the in-game run below.

### Decisive oracle (needs a machine that runs the game)

Install the built `backends/dx9` DLL as `d3d9.dll` beside the game, run it, and read
`%TEMP%\texmod2_hashes.txt` (each line `0xHASH|WxH|fmt`). Those hashes must appear in the
`NFSU2.tpf` `texmod.def`, because the mod's originals were hashed by TexMod. A match confirms the
algorithm and `size`; a mismatch localizes the difference. (This build environment could not launch
the SafeDisc-protected `SPEED2.EXE`, so this test must run where the game starts.)
