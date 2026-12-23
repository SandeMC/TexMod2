# Texture hash

TexMod's texture checksum is a reflected CRC-32 with polynomial `0xEDB88320`, initial value
`0xFFFFFFFF`, and **no final inversion**. In other words, it is the standard IEEE CRC-32 used
by zlib, with the final XOR omitted:

```rust
texmod_checksum(data) == !crc32fast::hash(data)
```

The implementation is `crates/texmod-core/src/hash.rs::texmod_checksum`.

## Input bytes

The checksum is computed over the first `bits_per_pixel(format) * width * height / 8` bytes of
the locked level-0 surface, starting at the beginning of the buffer. Row pitch is ignored: if a
surface is padded beyond its tight width, those padding bytes are part of the hash.

`bits_per_pixel` follows the Direct3D 9 format table mirrored in
`texmod_core::texture::d3dformat_bits_per_pixel`:

| Format(s) | Bits per pixel |
|---|---|
| `D3DFMT_A1` | 1 |
| `R3G3B2`, `A8`, `A8P8`, `P8`, `L8`, `A4L4`, `S8_LOCKABLE` | 8 |
| `R5G6B5`, `X1R5G5B5`, `A1R5G5B5`, `A4R4G4B4`, `A8R3G3B2`, `X4R4G4B4`, `V8U8`, `L6V5U5`, `CxV8U8`, `A8L8`, `L16`, `R16F`, `D16*`, `D15S1`, `INDEX16`, `UYVY`, `YUY2`, `RGBG`, `GRGB` | 16 |
| `R8G8B8` | 24 |
| 32-bit colour/depth formats (`A8R8G8B8`, `X8R8G8B8`, ...), `INDEX32`, `R32F` | 32 |
| `A16B16G16R16*`, `G32R32F`, `Q16W16V16U16` | 64 |
| `A32B32G32R32F` | 128 |
| `DXT2` through `DXT5` | 8 |
| `DXT1`, ATI1/ATI2, and other compressed or unlisted formats | 4 |

Compressed formats use their nominal bits per pixel (for example 4 for DXT1 and 8 for
DXT2-DXT5). For dimensions that are multiples of four this equals the tight level-0 surface
size.

## Examples

- `texmod_checksum(&[0u8; 2048]) == 0x0E174561`
- `texmod_checksum(b"123456789") == 0xCBF43926 ^ 0xFFFFFFFF`

The algorithm and byte range were validated against textures whose `.tpf` definition entries
carry hashes computed by the original TexMod, and against original TexMod DDS dumps whose file
names contain the computed hash. The test code in `crates/texmod-core/tests/hash_vectors.rs`
uses those development-only dumps when present and skips when they are absent.
