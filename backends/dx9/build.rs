//! Compiles the vendored Dear ImGui C++ sources (core + D3D9 + Win32 backends)
//! and our small C ABI shim into a static library the proxy links against.
//!
//! Only Windows targets need this: the crate is an empty library elsewhere, so
//! the C++ is skipped and the cross-platform workspace still builds.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor/imgui");
    println!("cargo:rerun-if-changed=src/imgui_shim.cpp");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    // `IMGUI_IMPL_API` defaults to C++ linkage; the shim (also C++) calls the
    // backends directly, so no C-linkage override is needed. Gamepad support is
    // off (we only want mouse/keyboard), and the IniFilename is disabled at
    // runtime so ImGui never writes an imgui.ini next to the game.
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .include("vendor/imgui")
        .warnings(false)
        .define("IMGUI_IMPL_WIN32_DISABLE_GAMEPAD", None)
        .flag_if_supported("/EHsc")
        .flag_if_supported("/utf-8");

    for f in [
        "vendor/imgui/imgui.cpp",
        "vendor/imgui/imgui_draw.cpp",
        "vendor/imgui/imgui_tables.cpp",
        "vendor/imgui/imgui_widgets.cpp",
        "vendor/imgui/imgui_impl_dx9.cpp",
        "vendor/imgui/imgui_impl_win32.cpp",
        "src/imgui_shim.cpp",
    ] {
        build.file(f);
        println!("cargo:rerun-if-changed={f}");
    }
    build.compile("texmod_imgui");

    // System libraries the backends reference. Rust links these by name; adding
    // them here keeps the C++ objects self-contained.
    println!("cargo:rustc-link-lib=user32");
    println!("cargo:rustc-link-lib=gdi32");
    println!("cargo:rustc-link-lib=dwmapi");
}
