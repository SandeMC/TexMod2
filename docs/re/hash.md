# Texture hash (CONFIRMED)

Status: **resolved and verified.** TexMod's texture checksum is a reflected CRC-32 with
**no final inversion**, computed over `BitsPerPixel(format) * width * height / 8` bytes from
the start of the locked level-0 surface (pitch ignored). TexMod2 reproduces it exactly.

## Algorithm

```c
// uMod source (uMod_DX9/Mod_TextureFunction.cpp), crediting RS (author of TexMod):
//   "BIG THANKS TO RS, who gave me his hashing algorithm"
#define CRC32POLY 0xEDB88320u
#define ulCrc_in  0xffffffff

unsigned int GetCRC32(char *pcDatabuf, unsigned int ulDatalen) {
  unsigned int crc = ulCrc_in;
  for (unsigned int idx = 0; idx < ulDatalen; idx++) {
    unsigned int data = *pcDatabuf++;
    for (unsigned int bit = 0; bit < 8; bit++, data >>= 1)
      crc = (crc >> 1) ^ (((crc ^ data) & 1) ? CRC32POLY : 0);
  }
  return crc;   // NOTE: no final XOR
}
```

This is the standard reflected CRC-32 (IEEE / zlib) **without** the final `^ 0xFFFFFFFF`, so:

```rust
texmod_checksum(data) == !crc32fast::hash(data)
```

Implemented in `crates/texmod-core/src/hash.rs::texmod_checksum`.

## Size and byte source

`uMod_IDirect3DTexture9::GetHash` (and its Cube/Volume twins) lock level 0 and hash:

```c
int size = (GetBitsFromFormat(desc.Format) * desc.Width * desc.Height) / 8;
hash = GetCRC32((char*) d3dlr.pBits, size);
```

So the hashed bytes are the **first `bits * w * h / 8` bytes of the LockRect buffer**, from the
start, with the **row pitch ignored**. `d3dlr.pBits` is level 0; for `D3DPOOL_DEFAULT` textures
uMod resolves to a system-memory copy first, then locks.

`GetBitsFromFormat` (mirrored in `texture::d3dformat_bits_per_pixel`):

| format | bits |
|---|---|
| `D3DFMT_A1` | 1 |
| `R3G3B2`, `A8`, `A8P8`, `P8`, `L8`, `A4L4`, `S8_LOCKABLE` | 8 |
| `R5G6B5`, `X1R5G5B5`, `A1R5G5B5`, `A4R4G4B4`, `A8R3G3B2`, `X4R4G4B4`, `V8U8`, `L6V5U5`, `CxV8U8`, `A8L8`, `L16`, `R16F`, `D16*`, `D15S1`, `INDEX16`, `UYVY`, `YUY2`, `RGBG`, `GRGB` | 16 |
| `R8G8B8` | 24 |
| all 32-bit colour/depth formats (`A8R8G8B8`, `X8R8G8B8`, …), `INDEX32`, `R32F` | 32 |
| `A16B16G16R16*`, `G32R32F`, `Q16W16V16U16` | 64 |
| `A32B32G32R32F` | 128 |
| `DXT2`–`DXT5` | 8 |
| `DXT1`, ATI1/ATI2, and every unlisted/compressed format | 4 |

Consequences of ignoring pitch (documented as a TexMod quirk): for a 32-bit surface whose pitch is
padded beyond `w*4`, TexMod hashes raw pad bytes; compressed formats use the format's nominal bpp
(4 for DXT1, 8 for DXT2-5), which matches the tight level-0 size for dimensions that are multiples
of 4.

## Evidence

The decisive oracle is **original TexMod's own DDS dumps** in
`reference/binaries/TexMod Loader/TexMod/Out`, whose filenames carry the hash TexMod computed
(`SPEED2.EXE_0xHASH.dds`). For each dump, hashing the first `bits * w * h / 8` bytes of its level-0
surface with the algorithm above reproduces the filename hash:

- **68 / 69 dumps match exactly** (`tests/hash_vectors.rs`). The single non-match is
  `SPEED2.EXE_0x00000000.dds`, the sentinel `0` TexMod writes when it fails to hash a texture.
- **Compatibility bar cross-check:** 5 of the 110 hashes in `NFSU2.tpf`'s `texmod.def` also appear
  among the dump hashes (the other 105 originals were not dumped offline). Those 5
  (`0x018FDB67`, `0x16A440D9`, `0x62644A80`, `0x9FF09620`, `0xA8B456EB`) are reproduced directly,
  confirming the algorithm matches the `.tpf` compatibility target and not merely the dumps.
- Inline vectors: `texmod_checksum(&[0u8; 2048]) == 0x0E174561` (that same all-zero 256×2
  `A8R8G8B8` dump), and `texmod_checksum(b"123456789") == 0xCBF43926 ^ 0xFFFFFFFF`.

### Why earlier attempts failed (corrected record)

- `quick_checksum` (from secondary notes about OpenTexMod) was **wrong**. It returns 0 for an
  all-zero surface, which is why the all-zero `0x0E174561.dds` looked impossible; CRC-32 of zeros
  is non-zero.
- Prior CRC tests used the **standard zlib CRC-32 with the final XOR**. TexMod omits it.
- A DDS header was parsed with **width/height offsets swapped** (height is at 0x0C, width at
  0x10), producing bogus sizes and a spurious "two byte-identical surfaces, different hashes"
  conclusion. The DDS level-0 surface is in fact a faithful copy of the bytes TexMod hashed, which
  is exactly why the 68 vectors line up. BMP dumps (D3DX-decoded) remain unusable as vectors.
