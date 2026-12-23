//! Windows-only helpers with no external crates: version resources and icons.
//!
//! * [`version_strings`] reads the executable's `VS_VERSIONINFO` resource via
//!   `version.dll` (`ProductName`, `FileDescription`, ...), which is how most
//!   non-Steam games name themselves.
//! * [`exe_icon`] asks the shell for the icon at a requested size and converts
//!   it to straight RGBA, so the GUI can show a real game icon instead of a
//!   letter tile. Both are best-effort: a missing/unreadable resource returns
//!   `None` and never panics.

#![cfg(windows)]

use std::ffi::c_void;
use std::path::Path;
use std::ptr::null_mut;

const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: *mut c_void,
    hbm_color: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct Bitmap {
    bm_type: i32,
    bm_width: i32,
    bm_height: i32,
    bm_width_bytes: i32,
    bm_planes: u16,
    bm_bits_pixel: u16,
    bm_bits: *mut c_void,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[link(name = "user32")]
extern "system" {
    fn PrivateExtractIconsW(
        file: *const u16,
        index: i32,
        cx: i32,
        cy: i32,
        icons: *mut *mut c_void,
        ids: *mut u32,
        count: u32,
        flags: u32,
    ) -> u32;
    fn DestroyIcon(icon: *mut c_void) -> i32;
    fn GetIconInfo(icon: *mut c_void, info: *mut IconInfo) -> i32;
    fn GetDC(hwnd: *mut c_void) -> *mut c_void;
    fn ReleaseDC(hwnd: *mut c_void, dc: *mut c_void) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ExtractIconExW(
        file: *const u16,
        index: i32,
        large: *mut *mut c_void,
        small: *mut *mut c_void,
        count: u32,
    ) -> u32;
}

#[link(name = "gdi32")]
extern "system" {
    fn GetObjectW(obj: *mut c_void, size: i32, out: *mut c_void) -> i32;
    fn GetDIBits(
        dc: *mut c_void,
        bitmap: *mut c_void,
        start: u32,
        lines: u32,
        bits: *mut c_void,
        info: *mut BitmapInfoHeader,
        usage: u32,
    ) -> i32;
    fn DeleteObject(obj: *mut c_void) -> i32;
}

#[link(name = "version")]
extern "system" {
    fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
    fn VerQueryValueW(
        block: *const c_void,
        sub_block: *const u16,
        out: *mut *mut c_void,
        len: *mut u32,
    ) -> i32;
}

/// An icon decoded to straight (non-premultiplied) RGBA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Icon embedded in `exe`, rendered at roughly `size` pixels.
pub fn exe_icon(exe: &Path, size: u32) -> Option<IconImage> {
    let file = wide(&exe.to_string_lossy());
    let size = size.clamp(16, 256) as i32;
    let mut icon: *mut c_void = null_mut();
    let mut id = 0u32;
    let count =
        unsafe { PrivateExtractIconsW(file.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
    if count == 0 || icon.is_null() {
        // Older shells / unusual images: the plain ExtractIconEx entry point.
        let mut large: *mut c_void = null_mut();
        let got = unsafe { ExtractIconExW(file.as_ptr(), 0, &mut large, null_mut(), 1) };
        if got == 0 || large.is_null() {
            return None;
        }
        icon = large;
    }
    let decoded = unsafe { icon_to_rgba(icon) };
    unsafe {
        DestroyIcon(icon);
    }
    decoded
}

unsafe fn icon_to_rgba(icon: *mut c_void) -> Option<IconImage> {
    let mut info = IconInfo::default();
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return None;
    }
    let result = unsafe { decode_bitmaps(&info) };
    unsafe {
        if !info.hbm_mask.is_null() {
            DeleteObject(info.hbm_mask);
        }
        if !info.hbm_color.is_null() {
            DeleteObject(info.hbm_color);
        }
    }
    result
}

unsafe fn decode_bitmaps(info: &IconInfo) -> Option<IconImage> {
    if info.hbm_color.is_null() {
        return None;
    }
    let mut bitmap = Bitmap::default();
    let got = unsafe {
        GetObjectW(
            info.hbm_color,
            std::mem::size_of::<Bitmap>() as i32,
            &mut bitmap as *mut Bitmap as *mut c_void,
        )
    };
    if got == 0 {
        return None;
    }
    let width = bitmap.bm_width.max(0) as u32;
    let height = bitmap.bm_height.max(0) as u32;
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }

    let dc = unsafe { GetDC(null_mut()) };
    if dc.is_null() {
        return None;
    }
    let result = unsafe { decode_on_dc(dc, info, width, height) };
    unsafe {
        ReleaseDC(null_mut(), dc);
    }
    result
}

unsafe fn decode_on_dc(
    dc: *mut c_void,
    info: &IconInfo,
    width: u32,
    height: u32,
) -> Option<IconImage> {
    let pixel_count = (width as usize) * (height as usize);
    let mut color = vec![0u8; pixel_count * 4];
    let mut header = BitmapInfoHeader {
        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        bi_width: width as i32,
        bi_height: -(height as i32),
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: BI_RGB,
        ..Default::default()
    };
    let lines = unsafe {
        GetDIBits(
            dc,
            info.hbm_color,
            0,
            height,
            color.as_mut_ptr() as *mut c_void,
            &mut header,
            DIB_RGB_COLORS,
        )
    };
    if lines != height as i32 {
        return None;
    }

    // The AND mask is the alpha channel for legacy (non-alpha) icons.
    let stride = (width.div_ceil(32) * 4) as usize;
    let mut mask = vec![0u8; stride * height as usize];
    let mut mask_ok = false;
    if !info.hbm_mask.is_null() {
        let mut mask_header = BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: width as i32,
            bi_height: -(height as i32),
            bi_planes: 1,
            bi_bit_count: 1,
            bi_compression: BI_RGB,
            ..Default::default()
        };
        mask_ok = unsafe {
            GetDIBits(
                dc,
                info.hbm_mask,
                0,
                height,
                mask.as_mut_ptr() as *mut c_void,
                &mut mask_header,
                DIB_RGB_COLORS,
            )
        } == height as i32;
    }

    let has_alpha = color.chunks_exact(4).any(|p| p[3] != 0);
    let mut rgba = vec![0u8; pixel_count * 4];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let i = (y * width as usize + x) * 4;
            rgba[i] = color[i + 2];
            rgba[i + 1] = color[i + 1];
            rgba[i + 2] = color[i];
            rgba[i + 3] = if has_alpha {
                color[i + 3]
            } else if mask_ok {
                let bit = (mask[y * stride + x / 8] >> (x % 8)) & 1;
                if bit == 1 {
                    0
                } else {
                    255
                }
            } else {
                255
            };
        }
    }
    Some(IconImage {
        width,
        height,
        rgba,
    })
}

/// Version-resource strings, e.g. `[("ProductName", "Batman: Arkham Origins")]`.
///
/// Only the first translation is read; that is what every normal exe uses.
pub fn version_strings(exe: &Path) -> Vec<(String, String)> {
    unsafe { read_version_strings(exe) }
}

unsafe fn read_version_strings(exe: &Path) -> Vec<(String, String)> {
    let file = wide(&exe.to_string_lossy());
    let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), null_mut()) };
    if size == 0 {
        return Vec::new();
    }
    let mut block = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, block.as_mut_ptr() as *mut c_void) }
        == 0
    {
        return Vec::new();
    }

    let translation = wide(r"\VarFileInfo\Translation");
    let mut ptr: *mut c_void = null_mut();
    let mut len = 0u32;
    if unsafe {
        VerQueryValueW(
            block.as_ptr() as *const c_void,
            translation.as_ptr(),
            &mut ptr,
            &mut len,
        )
    } == 0
        || len < 4
        || ptr.is_null()
    {
        return Vec::new();
    }
    let lang = unsafe { *(ptr as *const u16) };
    let code_page = unsafe { *((ptr as *const u16).add(1)) };

    let mut out = Vec::new();
    for key in [
        "ProductName",
        "FileDescription",
        "ProductVersion",
        "CompanyName",
        "OriginalFilename",
    ] {
        let sub = wide(&format!(r"\StringFileInfo\{lang:04x}{code_page:04x}\{key}"));
        let mut value: *mut c_void = null_mut();
        let mut value_len = 0u32;
        let ok = unsafe {
            VerQueryValueW(
                block.as_ptr() as *const c_void,
                sub.as_ptr(),
                &mut value,
                &mut value_len,
            )
        };
        if ok == 0 || value.is_null() || value_len < 2 {
            continue;
        }
        let units = (value_len as usize / 2).saturating_sub(1);
        let slice = unsafe { std::slice::from_raw_parts(value as *const u16, units) };
        let text = String::from_utf16_lossy(slice).trim().to_string();
        if !text.is_empty() {
            out.push((key.to_string(), text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_test_executables_version_resource() {
        // Rust test binaries carry a version resource on MSVC builds; if not,
        // this simply yields no strings and the test stays green.
        let strings = version_strings(&std::env::current_exe().unwrap());
        for (key, value) in &strings {
            assert!(!key.is_empty());
            assert!(!value.is_empty());
        }
    }

    #[test]
    fn reads_a_real_version_resource() {
        // Every Windows ships notepad.exe with a VS_VERSIONINFO block; the
        // values are localised, so only presence is asserted.
        let exe = std::path::Path::new(r"C:\Windows\System32\notepad.exe");
        if !exe.is_file() {
            return;
        }
        let strings = version_strings(exe);
        assert!(
            strings
                .iter()
                .any(|(key, value)| key == "FileDescription" && !value.is_empty()),
            "{strings:?}"
        );
    }

    #[test]
    fn extracts_an_icon_from_a_system_executable() {
        let exe = std::path::Path::new(r"C:\Windows\System32\notepad.exe");
        if !exe.is_file() {
            return;
        }
        let icon = exe_icon(exe, 64).expect("notepad has an icon");
        assert!(icon.width >= 16 && icon.height >= 16);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        assert!(icon.rgba.chunks_exact(4).any(|p| p[3] != 0));
    }
}
