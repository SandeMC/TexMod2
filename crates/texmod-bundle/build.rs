use std::path::{Path, PathBuf};

fn find(root: &Path, env: &str, candidates: &[&str]) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(env) {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    for rel in candidates {
        let p = root.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn main() {
    for var in [
        "TEXMOD2_REQUIRE_BUNDLE",
        "TEXMOD2_BUNDLE_PROXY_X86",
        "TEXMOD2_BUNDLE_PROXY_X64",
        "TEXMOD2_BUNDLE_INJECTOR_X86",
        "TEXMOD2_BUNDLE_INJECTOR_X64",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&manifest)
        .to_path_buf();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let require = std::env::var_os("TEXMOD2_REQUIRE_BUNDLE").is_some();
    let assets = [
        (
            "TEXMOD2_BUNDLE_PROXY_X86",
            "proxy_x86",
            vec!["target/i686-pc-windows-msvc/release/texmod_dx9.dll"],
        ),
        (
            "TEXMOD2_BUNDLE_PROXY_X64",
            "proxy_x64",
            vec!["target/x86_64-pc-windows-msvc/release/texmod_dx9.dll"],
        ),
        (
            "TEXMOD2_BUNDLE_INJECTOR_X86",
            "injector_x86",
            vec!["tools/texmod-inject/target/i686-pc-windows-msvc/release/texmod-inject.exe"],
        ),
        (
            "TEXMOD2_BUNDLE_INJECTOR_X64",
            "injector_x64",
            vec!["tools/texmod-inject/target/x86_64-pc-windows-msvc/release/texmod-inject.exe"],
        ),
    ];
    let mut generated = String::new();
    for (env, name, candidates) in assets {
        match find(&root, env, &candidates) {
            Some(src) => {
                println!("cargo:rerun-if-changed={}", src.display());
                let dest = out.join(format!("{name}.bin"));
                std::fs::copy(&src, &dest).expect("copy bundle asset");
                generated.push_str(&format!(
                    "pub static {}: &[u8] = include_bytes!({:?});\n",
                    name.to_ascii_uppercase(),
                    dest
                ));
            }
            None => {
                if require {
                    panic!(
                        "bundle asset {name} not found under {}; build the proxies/injectors first",
                        root.display()
                    );
                }
                generated.push_str(&format!(
                    "pub static {}: &[u8] = &[];\n",
                    name.to_ascii_uppercase()
                ));
            }
        }
    }
    std::fs::write(out.join("assets.rs"), generated).expect("write generated assets");
}
