# TPF format (recovered)

Status: **read + write validated** against `fixtures/tpf/NFSU2.tpf` (111 entries, 110 def
mappings) and `fixtures/tpf/NfsMwWorldTexMod.tpf` (112 entries), plus an in-process build →
parse round-trip.

## Layout

1. **Obfuscation.** The entire file is XOR-ed as follows (symmetric):
   - Every 32-bit **little-endian** word is XOR-ed with `0x3FA43FA4`.
   - The trailing `len % 4` bytes (1-3) are each XOR-ed with `0xA4` (the low byte of the key).
   - (uMod additionally trims trailing zero bytes after de-XOR. Reading a ZIP does not need
     this and trimming can remove the EOCD comment-length field, so TexMod2 does not trim.)
2. **Body.** The de-obfuscated payload is a standard **ZIP** archive.
3. **Encryption.** Every ZIP entry is **ZipCrypto**-encrypted with the fixed 42-byte password
   below. Entry compression is DEFLATE (method 8).
4. **Definition.** An optional `texmod.def` entry maps `0xHASH|entry/name.ext` (paths are
   relative to the archive root, `/`-separated after normalization). If absent, textures are
   discovered by the `*_0xHASH.ext` naming rule.
5. **Comment.** Author/comment text follows the ZIP. TexMod2 writes it as trailing text after
   the ZIP; read is best-effort.

## Fixed password (42 bytes)

```
73 2A 63 7D 5F 0A A6 BD 7D 65 7E 67 61 2A 7F 7F
74 61 67 5B 60 70 45 74 5C 22 74 5D 6E 6A 73 41
77 6E 46 47 77 49 0C 4B 46 6F
```

## Evidence

Recovered from `reference/src/texmod/uMod_GUI/uMod_File.cpp`
(`UnXOR()` → `TPF_XOR = 0x3FA43FA4`; `AddZip(tpf=true)` → password byte array) and confirmed by
decoding the fixture packs above with `texmod-core` (`tpf.rs`, `zip.rs`, `zipcrypto.rs`).

## Notes / open items

- The ZipCrypto 12-byte header's check byte convention varies between writers; TexMod2 ignores
  it and relies on the post-inflate CRC check.
- Exact original write behavior (whether TexMod stores the comment in the EOCD archive comment
  vs. trailing bytes, compression level, DOS timestamp) is not yet confirmed; TexMod2's writer is
  spec-valid and re-readable but byte-identity with original TexMod output is not claimed.
