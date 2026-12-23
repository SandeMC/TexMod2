# TPF format

TexMod `.tpf` packages wrap a ZIP archive in a simple whole-file XOR obfuscation. TexMod2 reads
and writes this format in `crates/texmod-core/src/tpf.rs`, `zip.rs` and `zipcrypto.rs`.

## Layout

1. **Obfuscation.** XOR the file as follows (the transform is symmetric):
   - every 32-bit little-endian word with `0x3FA43FA4`;
   - the trailing `len % 4` bytes (1 to 3 bytes), each with `0xA4` (the low byte of the key).
2. **Body.** The de-obfuscated payload is a standard ZIP archive.
3. **Encryption.** ZIP entries are ZipCrypto-encrypted with the fixed 42-byte password below.
   Entry compression is DEFLATE (method 8).
4. **Definition.** An optional `texmod.def` entry maps `0xHASH|entry/name.ext`; paths are
   relative to the archive root and use `/` separators. If no definition is present, textures
   are found by the `*_0xHASH.ext` naming rule.
5. **Comment.** Author/comment text may follow the ZIP data. TexMod2 writes it as trailing text
   after the archive and reads it best-effort.

## Fixed ZipCrypto password (42 bytes)

```
73 2A 63 7D 5F 0A A6 BD 7D 65 7E 67 61 2A 7F 7F
74 61 67 5B 60 70 45 74 5C 22 74 5D 6E 6A 73 41
77 6E 46 47 77 49 0C 4B 46 6F
```

## Reader and writer notes

- ZIP encryption uses the standard ZipCrypto 12-byte header. Its check byte is not required:
  TexMod2 validates decrypted entries with the CRC after inflation.
- The reader does not trim trailing zero bytes after de-obfuscation. Some tools trim them, but
  trimming can remove an EOCD comment-length field and is unnecessary for reading a ZIP.
- TexMod2 writes a valid `.tpf` that it can read back. Byte-for-byte identity with the original
  TexMod writer (compression level, timestamps and comment placement) is not claimed.
- Definitions use the `0xCHECKSUM|path/to/texture.ext` text format parsed by
  `crates/texmod-core/src/def.rs`; the checksum algorithm is documented in
  [`hash.md`](hash.md).
