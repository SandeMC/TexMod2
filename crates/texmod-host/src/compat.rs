//! Static compatibility probe for a game executable.
//!
//! Before launching, TexMod2 inspects the PE image (no game installed/running
//! required) to answer the questions that decided the "injects but nothing
//! happens" reports:
//!
//! * **bitness** — the proxy, injector and game must all match (32-bit or
//!   64-bit); a mismatch cannot load at all.
//! * **graphics API imports** — a D3D11/DXGI-only game never calls
//!   `Direct3DCreate9`, so hooking D3D9 cannot see a device (H4). A game that
//!   only imports `d3d8.dll`/`ddraw.dll` needs a d3d8to9/ddrawcompat wrapper.
//! * **module layout** — a local `d3d9.dll` (ENB/DXVK/HelixMod or a foreign
//!   proxy) is the module the game imports; the hook must target that module,
//!   not System32 (H2).
//! * **loader presence** — ASI delivery needs a real `InitializeASI` export, not
//!   just a `scripts\` folder (H5).
//!
//! The report is advisory: the host logs/display it and refuses only when the
//! bitness makes the selected delivery impossible.

use std::path::{Path, PathBuf};

use crate::delivery;
use crate::pe::{self, Bitness};

/// Graphics API imported by the executable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphicsApi {
    D3D8,
    D3D9,
    D3D10,
    D3D11,
    D3D12,
    DDraw,
    Dxgi,
    OpenGl,
    Vulkan,
}

impl GraphicsApi {
    pub fn label(self) -> &'static str {
        match self {
            GraphicsApi::D3D8 => "D3D8",
            GraphicsApi::D3D9 => "D3D9",
            GraphicsApi::D3D10 => "D3D10",
            GraphicsApi::D3D11 => "D3D11",
            GraphicsApi::D3D12 => "D3D12",
            GraphicsApi::DDraw => "DirectDraw",
            GraphicsApi::Dxgi => "DXGI",
            GraphicsApi::OpenGl => "OpenGL",
            GraphicsApi::Vulkan => "Vulkan",
        }
    }

    fn from_import(name: &str) -> Option<Self> {
        let n = name.to_ascii_lowercase();
        Some(match n.as_str() {
            "d3d8.dll" => GraphicsApi::D3D8,
            "d3d9.dll" => GraphicsApi::D3D9,
            "d3d10.dll" | "d3d10_1.dll" => GraphicsApi::D3D10,
            "d3d11.dll" => GraphicsApi::D3D11,
            "d3d12.dll" => GraphicsApi::D3D12,
            "ddraw.dll" => GraphicsApi::DDraw,
            "dxgi.dll" => GraphicsApi::Dxgi,
            "opengl32.dll" => GraphicsApi::OpenGl,
            "vulkan-1.dll" => GraphicsApi::Vulkan,
            _ => return None,
        })
    }
}

/// Classify imported module names into APIs, de-duplicated and in a stable
/// order (the order of first appearance).
pub fn classify_imports<I, S>(names: I) -> Vec<GraphicsApi>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<GraphicsApi> = Vec::new();
    for name in names {
        if let Some(api) = GraphicsApi::from_import(name.as_ref()) {
            if !out.contains(&api) {
                out.push(api);
            }
        }
    }
    out
}

/// API spelled out in the image (ASCII or UTF-16LE), for renderers that are
/// loaded dynamically and therefore never appear in the import table.
const API_STRINGS: &[(&str, GraphicsApi)] = &[
    ("D3D11CreateDeviceAndSwapChain", GraphicsApi::D3D11),
    ("D3D11CreateDevice", GraphicsApi::D3D11),
    ("d3d11.dll", GraphicsApi::D3D11),
    ("D3D12CreateDevice", GraphicsApi::D3D12),
    ("d3d12.dll", GraphicsApi::D3D12),
    ("D3D10CreateDevice", GraphicsApi::D3D10),
    ("d3d10.dll", GraphicsApi::D3D10),
    ("CreateDXGIFactory", GraphicsApi::Dxgi),
    ("d3d8.dll", GraphicsApi::D3D8),
    ("vkCreateInstance", GraphicsApi::Vulkan),
    ("vulkan-1.dll", GraphicsApi::Vulkan),
    ("wglCreateContext", GraphicsApi::OpenGl),
    ("opengl32.dll", GraphicsApi::OpenGl),
    ("Direct3DCreate9", GraphicsApi::D3D9),
];

/// Graphics APIs the image *references* (loaded dynamically). Engines that ship
/// several renderers — UE3's D3D9 and D3D11 RHIs, for instance — import only the
/// fallback, so the import table alone cannot tell which one actually renders.
pub fn referenced_apis(image: &[u8]) -> Vec<GraphicsApi> {
    // Bucket the needles by first byte so the whole-image pass stays linear.
    let mut buckets: [Vec<usize>; 256] = std::array::from_fn(|_| Vec::new());
    for (i, (name, _)) in API_STRINGS.iter().enumerate() {
        buckets[name.as_bytes()[0] as usize].push(i);
    }
    let mut hit = [false; API_STRINGS.len()];
    for i in 0..image.len() {
        let candidates = &buckets[image[i] as usize];
        for &idx in candidates {
            if hit[idx] {
                continue;
            }
            let needle = API_STRINGS[idx].0.as_bytes();
            if image.len() - i < needle.len() {
                continue;
            }
            let ascii = &image[i..i + needle.len()] == needle;
            let wide = !ascii
                && image.len() - i >= needle.len() * 2
                && needle
                    .iter()
                    .enumerate()
                    .all(|(k, &c)| image[i + k * 2] == c && image[i + k * 2 + 1] == 0);
            if ascii || wide {
                hit[idx] = true;
            }
        }
    }
    let mut out = Vec::new();
    for (i, (_, api)) in API_STRINGS.iter().enumerate() {
        if hit[i] && !out.contains(api) {
            out.push(*api);
        }
    }
    out
}

/// Static compatibility facts about a game executable/folder.
#[derive(Clone, Debug, Default)]
pub struct Compatibility {
    pub bitness: Bitness,
    /// APIs named in the import table.
    pub apis: Vec<GraphicsApi>,
    /// APIs the image references by name (dynamically loaded renderers).
    pub referenced_apis: Vec<GraphicsApi>,
    /// `Some(path)` when the game folder contains a `d3d9.dll`.
    pub local_d3d9: Option<PathBuf>,
    /// That local file is TexMod2's own drop-in proxy.
    pub local_d3d9_is_ours: bool,
    /// A real ASI loader (`InitializeASI` export) in the game folder.
    pub asi_loader: Option<PathBuf>,
    /// `scripts\` and/or an `.asi` exists (a hint, not a loader).
    pub asi_artifacts: bool,
}

impl Compatibility {
    /// Probe `exe` and its folder. Missing/unreadable files yield `Unknown`
    /// fields rather than an error, so the host can still try.
    pub fn probe(exe: &Path) -> Self {
        let bytes = std::fs::read(exe).ok();
        let info = bytes.as_deref().and_then(pe::parse);
        let dir = exe.parent();
        let local = dir.map(|d| d.join(delivery::PROXY_FILE));
        let local_d3d9 = local.filter(|p| p.is_file());
        let local_d3d9_is_ours = local_d3d9
            .as_deref()
            .map(delivery::is_texmod_proxy)
            .unwrap_or(false);
        Self {
            bitness: info.as_ref().map(|i| i.bitness).unwrap_or_default(),
            apis: info
                .as_ref()
                .map(|i| classify_imports(i.imports.iter()))
                .unwrap_or_default(),
            referenced_apis: bytes.as_deref().map(referenced_apis).unwrap_or_default(),
            local_d3d9,
            local_d3d9_is_ours,
            asi_loader: dir.and_then(delivery::detect_asi_loader),
            asi_artifacts: dir.map(delivery::has_asi_artifacts).unwrap_or(false),
        }
    }

    /// Non-DX9 APIs the executable can select at runtime.
    pub fn runtime_renderers(&self) -> Vec<GraphicsApi> {
        self.referenced_apis
            .iter()
            .copied()
            .filter(|a| {
                matches!(
                    a,
                    GraphicsApi::D3D10
                        | GraphicsApi::D3D11
                        | GraphicsApi::D3D12
                        | GraphicsApi::Dxgi
                        | GraphicsApi::Vulkan
                )
            })
            .collect()
    }

    /// Both x86 and x64 are supported; the proxy/helper must match the game's
    /// bitness (checked separately by the injector/delivery layer).
    pub fn supports_dx9_backend(&self) -> bool {
        matches!(self.bitness, Bitness::X86 | Bitness::X64)
    }

    /// Whether the delivered proxy/helper must be the 64-bit build.
    pub fn needs_x64_proxy(&self) -> bool {
        self.bitness == Bitness::X64
    }

    /// True when the executable imports D3D9 directly (the only API the current
    /// backend hooks without a wrapper).
    pub fn imports_d3d9(&self) -> bool {
        self.apis.contains(&GraphicsApi::D3D9)
    }

    /// Human-readable warnings/notes, suitable for the status bar and log.
    pub fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.bitness {
            Bitness::X86 => {}
            Bitness::X64 => out.push(
                "64-bit executable: use the 64-bit proxy and injector (x86_64-pc-windows-msvc)"
                    .into(),
            ),
            Bitness::Other => {
                out.push("unsupported PE architecture: the DX9 proxy supports x86 and x64".into())
            }
            Bitness::Unknown => {
                out.push("could not read the executable's PE header/bitness".into())
            }
        }
        if self.supports_dx9_backend() && !self.imports_d3d9() {
            if self.apis.is_empty() {
                if self.runtime_renderers().is_empty() {
                    out.push(
                        "no graphics API import found; the DX9 backend only sees a D3D9 device"
                            .into(),
                    );
                }
            } else if self.apis.iter().any(|a| {
                matches!(
                    a,
                    GraphicsApi::D3D10
                        | GraphicsApi::D3D11
                        | GraphicsApi::D3D12
                        | GraphicsApi::Dxgi
                )
            }) {
                out.push(format!(
                    "imports {} but not d3d9.dll; the DX9 backend will not see a device unless \
                     the game is switched to a DX9 mode",
                    self.apis
                        .iter()
                        .map(|a| a.label())
                        .collect::<Vec<_>>()
                        .join("+")
                ));
            } else if self
                .apis
                .iter()
                .any(|a| matches!(a, GraphicsApi::D3D8 | GraphicsApi::DDraw))
            {
                out.push(
                    "imports d3d8/ddraw; TexMod2 hooks D3D9, so it only works through a \
                     d3d8to9/ddrawcompat wrapper"
                        .into(),
                );
            }
        }
        // A shipped-but-dynamically-loaded renderer is invisible to the import
        // table: UE3 games import d3d9.dll and only load d3d11.dll when their
        // DX11 path is selected, which looks exactly like "injected but nothing
        // happens".
        let runtime = self.runtime_renderers();
        if self.supports_dx9_backend() && !runtime.is_empty() {
            let list = runtime
                .iter()
                .map(|a| a.label())
                .collect::<Vec<_>>()
                .join("+");
            if self.imports_d3d9() {
                out.push(format!(
                    "also references {list} at runtime (dynamically loaded); if the game runs in \
                     that mode the DX9 backend will not see a device — switch the game to its DX9 \
                     mode if it has one"
                ));
            } else {
                out.push(format!(
                    "references {list} at runtime; the DX9 backend only hooks a D3D9 device"
                ));
            }
        }
        if let Some(p) = &self.local_d3d9 {
            if self.local_d3d9_is_ours {
                out.push("game folder has TexMod2's own d3d9.dll installed".into());
            } else {
                out.push(format!(
                    "game folder has a local d3d9.dll ({}); TexMod2 will hook that module",
                    p.display()
                ));
            }
        }
        match (&self.asi_loader, self.asi_artifacts) {
            (Some(p), _) => {
                let evidence = delivery::asi_loader_evidence(p)
                    .map(|e| format!(" ({})", e.label()))
                    .unwrap_or_default();
                out.push(format!("ASI loader detected: {}{evidence}", p.display()))
            }
            (None, true) => out.push(
                "scripts/ or .asi files present but no ASI loader; ASI delivery will not load \
                 texmod2.asi"
                    .into(),
            ),
            (None, false) => {}
        }
        out
    }

    /// Compact one-line summary (`bitness | api=... | layout | loader`).
    pub fn summary(&self) -> String {
        let apis = if self.apis.is_empty() {
            "none".to_string()
        } else {
            self.apis
                .iter()
                .map(|a| a.label())
                .collect::<Vec<_>>()
                .join("+")
        };
        let layout = match &self.local_d3d9 {
            Some(_) if self.local_d3d9_is_ours => "local d3d9=texmod2",
            Some(_) => "local d3d9=foreign",
            None => "d3d9=system",
        };
        let loader = if self.asi_loader.is_some() {
            "asi-loader=yes"
        } else if self.asi_artifacts {
            "asi-artifacts-only"
        } else {
            "asi-loader=no"
        };
        let runtime = self.runtime_renderers();
        let dyn_refs = if runtime.is_empty() {
            String::new()
        } else {
            format!(
                " | dyn={}",
                runtime
                    .iter()
                    .map(|a| a.label())
                    .collect::<Vec<_>>()
                    .join("+")
            )
        };
        format!(
            "{} | api={apis} | {layout} | {loader}{dyn_refs}",
            self.bitness.label()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_imports_case_insensitively() {
        assert_eq!(
            classify_imports(["D3D9.DLL", "kernel32.dll"]),
            vec![GraphicsApi::D3D9]
        );
        assert_eq!(
            classify_imports(["d3d11.dll", "dxgi.dll", "d3d11.dll"]),
            vec![GraphicsApi::D3D11, GraphicsApi::Dxgi]
        );
        assert_eq!(
            classify_imports(["d3d8.dll", "ddraw.dll"]),
            vec![GraphicsApi::D3D8, GraphicsApi::DDraw]
        );
        assert!(classify_imports(["opus.dll", "steam_api.dll"]).is_empty());
    }

    #[test]
    fn d3d11_only_game_is_flagged() {
        let c = Compatibility {
            bitness: Bitness::X86,
            apis: classify_imports(["d3d11.dll", "dxgi.dll"]),
            ..Default::default()
        };
        let notes = c.notes().join("\n");
        assert!(notes.contains("will not see a device"), "{notes}");
        assert!(c.summary().contains("api=D3D11+DXGI"));
    }

    #[test]
    fn detects_dynamically_loaded_renderers() {
        let mut image = b"MZ....".to_vec();
        image.extend_from_slice(b"..D3D11CreateDeviceAndSwapChain..");
        image.extend_from_slice(b"Direct3DCreate9");
        let apis = referenced_apis(&image);
        assert!(apis.contains(&GraphicsApi::D3D11), "{apis:?}");
        assert!(apis.contains(&GraphicsApi::D3D9), "{apis:?}");

        let mut wide = Vec::new();
        for unit in "d3d11.dll".encode_utf16() {
            wide.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(referenced_apis(&wide).contains(&GraphicsApi::D3D11));
        assert!(!referenced_apis(b"no graphics here").contains(&GraphicsApi::D3D11));
    }

    #[test]
    fn d3d9_game_that_can_switch_to_d3d11_warns() {
        let c = Compatibility {
            bitness: Bitness::X86,
            apis: classify_imports(["d3d9.dll"]),
            referenced_apis: vec![GraphicsApi::D3D9, GraphicsApi::D3D11, GraphicsApi::Dxgi],
            ..Default::default()
        };
        let notes = c.notes().join("\n");
        assert!(notes.contains("references D3D11"), "{notes}");
        assert!(notes.contains("DX9 mode"), "{notes}");
        assert!(c.summary().contains("dyn=D3D11+DXGI"), "{}", c.summary());
    }

    #[test]
    fn d3d9_game_has_no_api_warning() {
        let c = Compatibility {
            bitness: Bitness::X86,
            apis: classify_imports(["d3d9.dll"]),
            ..Default::default()
        };
        assert!(!c.notes().iter().any(|n| n.contains("will not see")));
        assert!(c.supports_dx9_backend());
    }

    #[test]
    fn x64_game_is_supported_with_the_x64_proxy() {
        let c = Compatibility {
            bitness: Bitness::X64,
            apis: classify_imports(["d3d9.dll"]),
            ..Default::default()
        };
        assert!(c.supports_dx9_backend());
        assert!(c.needs_x64_proxy());
        let notes = c.notes().join("\n");
        assert!(notes.contains("64-bit"), "{notes}");
        assert!(notes.contains("x86_64-pc-windows-msvc"), "{notes}");
    }

    #[test]
    fn scripts_only_is_not_a_loader() {
        let c = Compatibility {
            bitness: Bitness::X86,
            apis: classify_imports(["d3d9.dll"]),
            asi_artifacts: true,
            ..Default::default()
        };
        let notes = c.notes().join("\n");
        assert!(notes.contains("no ASI loader"), "{notes}");
        assert!(c.asi_loader.is_none());
    }
}
