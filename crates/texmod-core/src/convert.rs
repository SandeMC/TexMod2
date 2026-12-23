//! Texture authoring conversions: DDS <-> PNG/JPEG/BMP/TGA and the batch tools
//! TexMod users previously needed external scripts for.
//!
//! These are deliberately dependency-light: DDS stays in [`crate::texture`],
//! ordinary image containers go through the `image` crate. The auto DXT1/DXT5
//! choice and optional mip chain mirror the workflow popularised by TexModTools
//! (auto-compress PNG mods before packaging); the implementation here is
//! original Rust code.

use crate::error::{Error, Result};
use crate::texture::{self, DdsCodec};
use std::path::{Path, PathBuf};

/// An uncompressed, top-down RGBA8 image.
#[derive(Debug, Clone)]
pub struct TextureImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl TextureImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::Unsupported("image has zero dimensions".into()));
        }
        let need = width as usize * height as usize * 4;
        if rgba.len() < need {
            return Err(Error::Unsupported(format!(
                "image buffer is {} bytes, need {need}",
                rgba.len()
            )));
        }
        let mut rgba = rgba;
        rgba.truncate(need);
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

/// Options for writing a DDS (also used when a build auto-compresses a PNG).
#[derive(Debug, Clone, Copy)]
pub struct DdsOptions {
    pub codec: DdsCodec,
    pub mipmaps: bool,
}

impl Default for DdsOptions {
    fn default() -> Self {
        Self {
            codec: DdsCodec::Auto,
            mipmaps: true,
        }
    }
}

/// Extensions we can read/open as a texture.
pub const TEXTURE_EXTENSIONS: [&str; 6] = ["dds", "png", "jpg", "jpeg", "bmp", "tga"];

pub fn is_texture_ext(ext: &str) -> bool {
    TEXTURE_EXTENSIONS
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext.trim_start_matches('.')))
}

fn image_format(ext: &str) -> Option<image::ImageFormat> {
    match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => Some(image::ImageFormat::Png),
        "jpg" | "jpeg" => Some(image::ImageFormat::Jpeg),
        "bmp" => Some(image::ImageFormat::Bmp),
        "tga" => Some(image::ImageFormat::Tga),
        _ => None,
    }
}

/// Lightweight metadata used by package inspectors (no pixel decode).
#[derive(Debug, Clone)]
pub struct TextureInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub mip_count: u32,
}

/// Read dimensions/format from a DDS/PNG/JPEG/BMP/TGA byte buffer without
/// decoding the pixels.
pub fn inspect_bytes(bytes: &[u8]) -> Result<TextureInfo> {
    if bytes.len() >= 4 && bytes[0..4] == *b"DDS " {
        let info = texture::parse_header(bytes)?;
        return Ok(TextureInfo {
            width: info.width,
            height: info.height,
            format: info.format.name(),
            mip_count: info.mip_count,
        });
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| Error::Unsupported(format!("image inspect failed: {e}")))?;
    let fmt = reader
        .format()
        .map(|f| format!("{f:?}").to_ascii_uppercase())
        .unwrap_or_else(|| "IMAGE".into());
    let (width, height) = reader
        .into_dimensions()
        .map_err(|e| Error::Unsupported(format!("image inspect failed: {e}")))?;
    Ok(TextureInfo {
        width,
        height,
        format: fmt,
        mip_count: 1,
    })
}

/// Read dimensions/format from a texture file without decoding its pixels.
///
/// DDS only needs the 128-byte header; ordinary images use the decoder's header
/// reader. This keeps Explorer/Build metadata scanning cheap even for huge packs.
pub fn inspect_path(path: &Path) -> Result<TextureInfo> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("dds") {
        use std::io::Read;
        let mut head = [0u8; 148];
        let mut f = std::fs::File::open(path)?;
        let n = f.read(&mut head)?;
        return inspect_bytes(&head[..n]);
    }
    let reader = image::ImageReader::open(path)
        .map_err(|e| Error::Unsupported(format!("image inspect failed: {e}")))?
        .with_guessed_format()
        .map_err(|e| Error::Unsupported(format!("image inspect failed: {e}")))?;
    let format = reader
        .format()
        .map(|f| format!("{f:?}").to_ascii_uppercase())
        .unwrap_or_else(|| ext.to_ascii_uppercase());
    let (width, height) = reader
        .into_dimensions()
        .map_err(|e| Error::Unsupported(format!("image inspect failed: {e}")))?;
    Ok(TextureInfo {
        width,
        height,
        format,
        mip_count: 1,
    })
}

/// Downscale an image to fit `max` on its longest side (thumbnail cache).
pub fn thumbnail(image: &TextureImage, max: u32) -> TextureImage {
    if max == 0 || (image.width <= max && image.height <= max) {
        return image.clone();
    }
    let scale = max as f32 / image.width.max(image.height) as f32;
    let w = ((image.width as f32 * scale).round() as u32).max(1);
    let h = ((image.height as f32 * scale).round() as u32).max(1);
    let Some(src) = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
    else {
        return image.clone();
    };
    let dst = image::imageops::resize(&src, w, h, image::imageops::FilterType::Triangle);
    TextureImage {
        width: w,
        height: h,
        rgba: dst.into_raw(),
    }
}

/// Load a texture and return a downscaled RGBA thumbnail.
pub fn load_thumbnail(path: &Path, max: u32) -> Result<TextureImage> {
    Ok(thumbnail(&load(path)?, max))
}

/// Resize an image to exact dimensions (used by the chaos mixer to match a target
/// texture's resolution safely).
pub fn resize_exact(image: &TextureImage, width: u32, height: u32) -> TextureImage {
    if image.width == width && image.height == height {
        return image.clone();
    }
    let Some(src) = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
    else {
        return image.clone();
    };
    let dst = image::imageops::resize(
        &src,
        width.max(1),
        height.max(1),
        image::imageops::FilterType::Triangle,
    );
    TextureImage {
        width: width.max(1),
        height: height.max(1),
        rgba: dst.into_raw(),
    }
}

/// Decode DDS or a common image container from memory.
pub fn load_bytes(bytes: &[u8]) -> Result<TextureImage> {
    if bytes.len() >= 4 && bytes[0..4] == *b"DDS " {
        let info = texture::parse_header(bytes)?;
        let rgba = texture::decode_rgba8(bytes, &info)?;
        return TextureImage::new(info.width, info.height, rgba);
    }
    let decoded = image::load_from_memory(bytes)
        .map_err(|e| Error::Unsupported(format!("image decode failed: {e}")))?
        .to_rgba8();
    TextureImage::new(decoded.width(), decoded.height(), decoded.into_raw())
}

/// Read any supported texture file.
pub fn load(path: &Path) -> Result<TextureImage> {
    let bytes = std::fs::read(path)?;
    load_bytes(&bytes).map_err(|e| match e {
        Error::Unsupported(msg) => Error::Unsupported(format!("{}: {msg}", path.display())),
        other => other,
    })
}

/// Encode an image as DDS with the requested codec/mip options.
pub fn encode_dds(image: &TextureImage, options: DdsOptions) -> Vec<u8> {
    texture::encode_dds_rgba(
        image.width,
        image.height,
        &image.rgba,
        options.codec,
        options.mipmaps,
    )
}

/// Encode an image in an ordinary container (`png`, `jpg`, `bmp`, `tga`).
pub fn encode_image(image: &TextureImage, ext: &str) -> Result<Vec<u8>> {
    let fmt = image_format(ext)
        .ok_or_else(|| Error::Unsupported(format!("unsupported output image format '{ext}'")))?;
    let rgba = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
        .ok_or_else(|| Error::Unsupported("bad image buffer".into()))?;
    let dynamic = if fmt == image::ImageFormat::Jpeg {
        image::DynamicImage::ImageRgba8(rgba).to_rgb8().into()
    } else {
        image::DynamicImage::ImageRgba8(rgba)
    };
    let mut out = std::io::Cursor::new(Vec::new());
    dynamic
        .write_to(&mut out, fmt)
        .map_err(|e| Error::Unsupported(format!("image encode failed: {e}")))?;
    Ok(out.into_inner())
}

/// Encode an image for a target extension. `.dds` uses `options`; the other
/// containers are written losslessly (JPEG excepted, by design).
pub fn encode_for(image: &TextureImage, ext: &str, options: DdsOptions) -> Result<Vec<u8>> {
    if ext.trim_start_matches('.').eq_ignore_ascii_case("dds") {
        Ok(encode_dds(image, options))
    } else {
        encode_image(image, ext)
    }
}

/// Result of converting a single file.
#[derive(Debug, Clone)]
pub struct Converted {
    pub source: PathBuf,
    pub target: PathBuf,
    pub input_format: String,
    pub output_format: String,
}

/// Convert one texture file to another format. `.dds` targets are compressed
/// according to `options`; PNG/BMP/TGA preserve alpha; JPEG does not.
pub fn convert_file(src: &Path, target: &Path, options: DdsOptions) -> Result<Converted> {
    let image = load(src)?;
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| Error::Unsupported("target has no extension".into()))?;
    if !ext.eq_ignore_ascii_case("dds") && image_format(ext).is_none() {
        return Err(Error::Unsupported(format!(
            "cannot write '{ext}' textures (use dds, png, jpg, bmp or tga)"
        )));
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_for(&image, ext, options)?;
    std::fs::write(target, &bytes)?;
    let input_format = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("?")
        .to_ascii_uppercase();
    let output_format = if ext.eq_ignore_ascii_case("dds") {
        format!(
            "DDS/{}",
            match options.codec {
                DdsCodec::Auto => {
                    if texture::has_alpha(&image.rgba) {
                        "DXT5"
                    } else {
                        "DXT1"
                    }
                }
                DdsCodec::Bc1 => "DXT1",
                DdsCodec::Bc3 => "DXT5",
                DdsCodec::Uncompressed => "A8R8G8B8",
            }
        )
    } else {
        ext.to_ascii_uppercase()
    };
    Ok(Converted {
        source: src.to_path_buf(),
        target: target.to_path_buf(),
        input_format,
        output_format,
    })
}

/// Batch-convert every texture in `dir` to `to_ext`.
///
/// `overwrite` replaces an existing target file; otherwise the pair is skipped.
/// `recursive` walks subfolders. Alpha masks (`*_a.png`) are left alone.
pub fn convert_dir(
    dir: &Path,
    to_ext: &str,
    options: DdsOptions,
    overwrite: bool,
    recursive: bool,
) -> Result<ConvertReport> {
    let to_ext = to_ext.trim_start_matches('.').to_ascii_lowercase();
    if !to_ext.eq_ignore_ascii_case("dds") && !is_texture_ext(&to_ext) {
        return Err(Error::Unsupported(format!(
            "unsupported target format '{to_ext}'"
        )));
    }
    if !dir.is_dir() {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("'{}' is not a folder", dir.display()),
        )));
    }
    let mut files = Vec::new();
    collect_textures(dir, recursive, &mut files)?;
    files.sort();

    let mut report = ConvertReport::default();
    for path in files {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if stem.to_ascii_lowercase().ends_with("_a") {
            report.skipped += 1;
            continue;
        }
        let from = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if from == to_ext {
            report.skipped += 1;
            continue;
        }
        let target = path.with_extension(&to_ext);
        if target.exists() && !overwrite {
            report.skipped += 1;
            continue;
        }
        match convert_file(&path, &target, options) {
            Ok(c) => report.converted.push(c),
            Err(e) => report.failed.push((path, e.to_string())),
        }
    }
    Ok(report)
}

fn collect_textures(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            if recursive {
                collect_textures(&path, true, out)?;
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_texture_ext(&ext) {
            out.push(path);
        }
    }
    Ok(())
}

/// Report from [`convert_dir`].
#[derive(Debug, Clone, Default)]
pub struct ConvertReport {
    pub converted: Vec<Converted>,
    pub skipped: usize,
    pub failed: Vec<(PathBuf, String)>,
}

impl ConvertReport {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} converted, {} skipped",
            self.converted.len(),
            self.skipped
        );
        if !self.failed.is_empty() {
            s.push_str(&format!(", {} failed", self.failed.len()));
        }
        s
    }
}

/// Split a PNG's alpha channel into `<stem>_a.png` (grayscale) and remove the
/// alpha channel from the original file, the workflow TexModTools' `splitAlpha`
/// script provides for editing RGB and transparency separately.
///
/// Returns the alpha file when the image actually had varying alpha.
pub fn split_alpha(path: &Path) -> Result<Option<PathBuf>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ext != "png" {
        return Err(Error::Unsupported(
            "splitting alpha is supported for PNG files only".into(),
        ));
    }
    let image = load(path)?;
    let first_alpha = image.rgba.get(3).copied().unwrap_or(255);
    let uniform = image.rgba.chunks_exact(4).all(|p| p[3] == first_alpha);
    if uniform {
        // A constant alpha channel is not worth a separate mask (and removing
        // it would silently change the texture); leave the file untouched.
        return Ok(None);
    }

    let alpha_path = path.with_file_name(format!(
        "{}_a.png",
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("texture")
    ));
    let luma: Vec<u8> = image.rgba.chunks_exact(4).map(|p| p[3]).collect();
    let alpha_img = image::GrayImage::from_raw(image.width, image.height, luma)
        .ok_or_else(|| Error::Unsupported("bad alpha buffer".into()))?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(alpha_img)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| Error::Unsupported(format!("alpha encode failed: {e}")))?;
    std::fs::write(&alpha_path, out.into_inner())?;

    let mut rgb = image.rgba.clone();
    for p in rgb.chunks_exact_mut(4) {
        p[3] = 255;
    }
    let rgb_img = image::RgbaImage::from_raw(image.width, image.height, rgb)
        .ok_or_else(|| Error::Unsupported("bad image buffer".into()))?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgb_img)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| Error::Unsupported(format!("png encode failed: {e}")))?;
    std::fs::write(path, out.into_inner())?;
    Ok(Some(alpha_path))
}

/// Result of [`split_alpha_dir`].
#[derive(Debug, Clone, Default)]
pub struct AlphaReport {
    pub split: Vec<(PathBuf, PathBuf)>,
    pub skipped: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// Split alpha channels for every PNG in `dir` (used by the GUI's batch tool).
pub fn split_alpha_dir(dir: &Path, recursive: bool) -> Result<AlphaReport> {
    let mut files = Vec::new();
    collect_textures(dir, recursive, &mut files)?;
    let mut report = AlphaReport::default();
    for path in files {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        if !ext.eq_ignore_ascii_case("png") {
            continue;
        }
        match split_alpha(&path) {
            Ok(Some(mask)) => report.split.push((path, mask)),
            Ok(None) => report.skipped += 1,
            Err(e) => report.failed.push((path, e.to_string())),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texture::{DdsFormat, DdsInfo};

    fn gradient(w: u32, h: u32) -> TextureImage {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    (x * 255 / w.max(1)) as u8,
                    (y * 255 / h.max(1)) as u8,
                    80,
                    255,
                ]);
            }
        }
        TextureImage::new(w, h, rgba).unwrap()
    }

    #[test]
    fn round_trips_png_through_dxt1() {
        let img = gradient(16, 8);
        let dds = encode_dds(
            &img,
            DdsOptions {
                codec: DdsCodec::Bc1,
                mipmaps: false,
            },
        );
        let info = texture::parse_header(&dds).unwrap();
        assert_eq!(info.format, DdsFormat::Bc1);
        assert_eq!((info.width, info.height), (16, 8));
        let back = load_bytes(&dds).unwrap();
        assert_eq!((back.width, back.height), (16, 8));
        // DXT1 is lossy, but the channels should stay in the right ballpark.
        assert!(back.rgba[0] < 40);
        assert!(back.rgba[1] < 40);
        assert!(back.rgba[3] == 255);
    }

    #[test]
    fn auto_uses_dxt5_for_transparent_images() {
        let mut img = gradient(8, 8);
        img.rgba[3] = 0;
        let dds = encode_dds(&img, DdsOptions::default());
        let info = texture::parse_header(&dds).unwrap();
        assert_eq!(info.format, DdsFormat::Bc3);
    }

    #[test]
    fn builds_mip_chain() {
        let img = gradient(32, 16);
        let dds = encode_dds(
            &img,
            DdsOptions {
                codec: DdsCodec::Bc1,
                mipmaps: true,
            },
        );
        let info = texture::parse_header(&dds).unwrap();
        assert_eq!(info.mip_count, 6); // 32x16 down to 1x1
        assert!(dds.len() > 128 + 32 * 16 / 2);
    }

    #[test]
    fn writes_and_reads_png() {
        let dir = temp_dir("png");
        let img = gradient(9, 7);
        let png = encode_image(&img, "png").unwrap();
        let path = dir.join("x.png");
        std::fs::write(&path, &png).unwrap();
        let back = load(&path).unwrap();
        assert_eq!((back.width, back.height), (9, 7));
        assert_eq!(back.rgba, img.rgba);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_alpha_into_mask() {
        let dir = temp_dir("alpha");
        let mut img = gradient(8, 8);
        img.rgba[3] = 10;
        let png = encode_image(&img, "png").unwrap();
        let path = dir.join("car_0x11223344.png");
        std::fs::write(&path, png).unwrap();
        let alpha = split_alpha(&path).unwrap().expect("alpha mask");
        assert_eq!(alpha.file_name().unwrap(), "car_0x11223344_a.png");
        let mask = load(&alpha).unwrap();
        assert_eq!(mask.rgba[3], 255); // grayscale read back as opaque RGBA
        assert!(mask.rgba[0] == 10);
        let rgb = load(&path).unwrap();
        assert!(rgb.rgba.iter().skip(3).step_by(4).all(|&a| a == 255));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("texmod2-convert-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn uniform_alpha_is_not_split() {
        let dir = temp_dir("alpha-uniform");
        let mut img = gradient(8, 8);
        for p in img.rgba.chunks_exact_mut(4) {
            p[3] = 128;
        }
        let png = encode_image(&img, "png").unwrap();
        let path = dir.join("flat_0x11223344.png");
        std::fs::write(&path, &png).unwrap();
        assert!(split_alpha(&path).unwrap().is_none());
        assert!(std::fs::read(&path).unwrap() == png);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_codec_names() {
        assert_eq!(DdsCodec::parse("DXT5"), Some(DdsCodec::Bc3));
        assert_eq!(DdsCodec::parse("auto"), Some(DdsCodec::Auto));
        assert_eq!(DdsCodec::parse("none"), Some(DdsCodec::Uncompressed));
        assert_eq!(DdsCodec::parse("wat"), None);
    }

    #[test]
    fn dds_info_remains_public() {
        // Guard the API used by the GUI/CLI.
        let _ = std::mem::size_of::<DdsInfo>();
    }
}
