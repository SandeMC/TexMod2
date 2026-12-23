//! TexMod2 headless CLI — the primary, game-free test surface.
//!
//! Usage:
//!   texmod2 hash <file>
//!   texmod2 def <def-file>
//!   texmod2 tpf info <file.tpf>
//!   texmod2 tpf def <file.tpf>
//!   texmod2 tpf extract <file.tpf> <out-dir>
//!   texmod2 tpf build <def-file> <out.tpf> [--comment "text"]
//!   texmod2 tpf build-dir <folder> <out.tpf> [--comment "text"]
//!   texmod2 tpf update <base.tpf> <folder> <out.tpf> [--comment "text"]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use texmod_core::convert::{self, DdsOptions};
use texmod_core::def;
use texmod_core::hash::{format_hash, texmod_checksum};
use texmod_core::package::Package;
use texmod_core::texture::{self, DdsCodec};
use texmod_core::tpf::{self, BuildOptions};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let (cmd, rest) = args.split_first().ok_or_else(usage)?;
    match cmd.as_str() {
        "hash" => cmd_hash(rest),
        "def" => cmd_def(rest),
        "tpf" => cmd_tpf(rest),
        "package" => cmd_package(rest),
        "convert" => cmd_convert(rest),
        "convert-dir" => cmd_convert_dir(rest),
        "dds" => cmd_dds(rest),
        "inject" => cmd_inject(rest),
        "help" | "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown command '{other}'\n{}", usage())),
    }
}

fn usage() -> String {
    "texmod2 <command>\n\
     \n\
     Commands:\n\
       hash <file>                          print the TexMod checksum (DDS level-0 surface)\n\
       def <def-file>                       parse and print a .def/.log\n\
       tpf info <file.tpf>                  list entries, def, and comment\n\
       tpf def <file.tpf>                   print every texmod.def mapping\n\
       tpf extract <file.tpf> <out-dir>     extract entries to a directory\n\
       tpf build <def-file> <out.tpf|out.zip> [--comment TEXT] [--compress [auto|dxt1|dxt5|none]] [--no-mipmaps]\n\
                                            build from a .def/.log definition\n\
       tpf build-dir <folder> <out.tpf|out.zip> [--comment TEXT] [--compress [auto|dxt1|dxt5|none]] [--no-mipmaps]\n\
                                            build from a folder of hash-named textures\n\
                                            (NAME_0xHASH.ext); no definition file needed\n\
       tpf update <base.tpf> <folder> <out.tpf|out.zip> [--comment TEXT]\n\
                                            overlay a folder's textures onto an existing package\n\
       package info <file>                   inspect a .tpf/.zip/single-texture mod\n\
       package extract <file> <dir>          extract any mod as files + texmod.def\n\
       package check <file>                  validate hashes, def entries and textures\n\
       package merge <out> <in...> [--comment TEXT]\n\
                                            merge mods (first wins); out may be .tpf or .zip\n\
       package convert <in> <out>            convert between .tpf and .zip\n\
       convert <in> <out> [--compress ...] [--no-mipmaps]\n\
                                            DDS <-> PNG/JPEG/BMP/TGA, auto DXT1/DXT5\n\
       convert-dir <dir> [--to png|dds] [--recursive] [--overwrite]\n\
                     [--split-alpha] [--compress ...] [--no-mipmaps]\n\
                                            batch texture conversion / alpha masks\n\
       dds info <file.dds>                  print DDS header info\n\
       dds to-ppm <in.dds> <out.ppm>        decode the first mip to a PPM preview\n\
       inject --exe <game.exe> --dll <texmod_dx9.dll> [-- <game args>]\n\
                                            start the game and inject the proxy (no files written)\n"
        .to_string()
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read '{path}': {e}"))
}

fn cmd_hash(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: texmod2 hash <file>")?;
    let data = read(path)?;
    // For a DDS, compute TexMod's texture hash over the level-0 surface
    // (`bits_per_pixel * w * h / 8` bytes); otherwise hash the raw bytes.
    let hash = match texture::parse_header(&data) {
        Ok(info) if info.width > 0 && info.height > 0 => {
            let size = texmod_core::hash::texmod_hash_len(
                info.format.bits_per_pixel(),
                info.width,
                info.height,
            );
            let start = info.data_offset.min(data.len());
            let end = (start + size).min(data.len());
            texmod_checksum(&data[start..end])
        }
        _ => texmod_checksum(&data),
    };
    println!("{}", format_hash(hash));
    Ok(())
}

fn cmd_def(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: texmod2 def <def-file>")?;
    let data = read(path)?;
    let text = String::from_utf8_lossy(&data);
    let entries = def::parse(&text).map_err(|e| e.to_string())?;
    for e in &entries {
        println!("{}  {}", format_hash(e.hash), e.path);
    }
    println!("({} entries)", entries.len());
    Ok(())
}

fn cmd_tpf(args: &[String]) -> Result<(), String> {
    let sub = args
        .first()
        .ok_or("usage: texmod2 tpf <info|def|extract|build|build-dir|update> ...")?;
    let rest = &args[1..];
    match sub.as_str() {
        "info" => tpf_info(rest),
        "def" => tpf_def(rest),
        "extract" => tpf_extract(rest),
        "build" => tpf_build(rest),
        "build-dir" | "pack" | "new" => tpf_build_dir(rest),
        "update" | "merge" => tpf_update(rest),
        other => Err(format!("unknown tpf subcommand '{other}'")),
    }
}

/// `--comment TEXT` helper.
fn comment_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|a| a == "--comment")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str())
}

/// Value of `--name value` or `--name=value`, when it is not another flag.
fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it
                .next()
                .map(|s| s.as_str())
                .filter(|s| !s.starts_with("--"));
        }
        if let Some(v) = a.strip_prefix(&prefix) {
            return Some(v);
        }
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// `--compress [auto|dxt1|dxt5|none]` (no value = auto). `None` means the flag
/// was absent and existing files should be packed unchanged.
fn compress_arg(args: &[String]) -> Option<DdsCodec> {
    let present = args
        .iter()
        .any(|a| a == "--compress" || a.starts_with("--compress="));
    if !present {
        return None;
    }
    Some(
        arg_value(args, "--compress")
            .and_then(DdsCodec::parse)
            .unwrap_or(DdsCodec::Auto),
    )
}

fn mipmaps_arg(args: &[String]) -> bool {
    !has_flag(args, "--no-mipmaps")
}

fn dds_options(args: &[String]) -> DdsOptions {
    DdsOptions {
        codec: compress_arg(args).unwrap_or(DdsCodec::Auto),
        mipmaps: mipmaps_arg(args),
    }
}

fn build_options(args: &[String]) -> BuildOptions {
    match compress_arg(args) {
        Some(codec) => BuildOptions {
            compress: true,
            codec,
            mipmaps: mipmaps_arg(args),
        },
        None => BuildOptions::default(),
    }
}

/// Positional arguments, skipping flags and the values of `value_flags`.
fn positionals<'a>(args: &'a [String], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with("--") {
            let consumes_value = value_flags.contains(&a)
                || (a == "--compress"
                    && args
                        .get(i + 1)
                        .is_some_and(|v| DdsCodec::parse(v).is_some()));
            i += if consumes_value { 2 } else { 1 };
            continue;
        }
        out.push(a);
        i += 1;
    }
    out
}

fn write_package(pkg: &Package, out: &str) -> Result<(), String> {
    let ext = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let bytes = match ext.as_str() {
        "tpf" => pkg.to_tpf(),
        "zip" => pkg.to_zip(),
        other => {
            return Err(format!(
                "unknown package output '.{other}' (use .tpf or .zip)"
            ))
        }
    }
    .map_err(|e| e.to_string())?;
    std::fs::write(out, &bytes).map_err(|e| format!("write '{out}': {e}"))?;
    println!(
        "wrote {out} ({} bytes, {} textures)",
        bytes.len(),
        pkg.entries.len()
    );
    Ok(())
}

/// Write freshly built TPF bytes, converting to a uMod ZIP when the output name
/// ends in `.zip`.
fn write_build_output(tpf_bytes: Vec<u8>, out: &str) -> Result<(), String> {
    let ext = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("tpf")
        .to_ascii_lowercase();
    let bytes = if ext == "zip" {
        Package::from_tpf_bytes(&tpf_bytes)
            .map_err(|e| e.to_string())?
            .to_zip()
            .map_err(|e| e.to_string())?
    } else {
        tpf_bytes
    };
    std::fs::write(out, &bytes).map_err(|e| format!("write '{out}': {e}"))?;
    println!("wrote {out} ({} bytes)", bytes.len());
    Ok(())
}

fn cmd_package(args: &[String]) -> Result<(), String> {
    let sub = args
        .first()
        .ok_or("usage: texmod2 package <info|extract|check|merge|convert> ...")?;
    let rest = &args[1..];
    match sub.as_str() {
        "info" => package_info(rest),
        "extract" => package_extract(rest),
        "check" => package_check(rest),
        "merge" => package_merge(rest),
        "convert" => package_convert(rest),
        other => Err(format!("unknown package subcommand '{other}'")),
    }
}

fn package_info(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or("usage: texmod2 package info <file.tpf|file.zip|texture_0xHASH.dds>")?;
    let pkg = Package::from_path(Path::new(path)).map_err(|e| e.to_string())?;
    println!(
        "kind: {}",
        match pkg.kind() {
            texmod_core::package::PackageKind::Tpf => "TPF",
            texmod_core::package::PackageKind::Zip => "ZIP",
            texmod_core::package::PackageKind::Texture => "single texture",
        }
    );
    if let Some(c) = &pkg.comment {
        println!("comment: {c}");
    }
    println!(
        "{} textures, {} bytes",
        pkg.entries.len(),
        pkg.total_bytes()
    );
    for e in &pkg.entries {
        match convert::inspect_bytes(&e.data) {
            Ok(info) => println!(
                "  {}  {:>4}x{:<4} {:<14} {:>9} B  {}",
                format_hash(e.hash),
                info.width,
                info.height,
                info.format,
                e.data.len(),
                e.name
            ),
            Err(err) => println!(
                "  {}  {:>14} {:>9} B  {}  ({err})",
                format_hash(e.hash),
                "?",
                e.data.len(),
                e.name
            ),
        }
    }
    let dups = pkg.duplicate_hashes();
    if !dups.is_empty() {
        println!("duplicate hashes: {}", dups.len());
        for h in dups {
            println!("  {}", format_hash(h));
        }
    }
    Ok(())
}

fn package_extract(args: &[String]) -> Result<(), String> {
    let pos = positionals(args, &[]);
    if pos.len() < 2 {
        return Err("usage: texmod2 package extract <file> <out-dir>".into());
    }
    let pkg = Package::from_path(Path::new(pos[0])).map_err(|e| e.to_string())?;
    let (n, manifest) = pkg
        .extract_to(Path::new(pos[1]))
        .map_err(|e| e.to_string())?;
    println!(
        "extracted {n} textures to {} (manifest {})",
        pos[1],
        manifest.display()
    );
    Ok(())
}

fn package_check(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or("usage: texmod2 package check <file.tpf|file.zip>")?;
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut bad = false;
    if ext == "tpf" {
        let bytes = read(path)?;
        let report = tpf::verify(&bytes).map_err(|e| e.to_string())?;
        println!("{}", report.summary());
        if let Some(c) = &report.comment {
            println!("comment: {c}");
        }
        for h in &report.duplicates {
            println!("duplicate hash: {}", format_hash(*h));
        }
        for m in &report.missing {
            println!("missing entry: {m}");
        }
        for u in &report.unlisted {
            println!("unlisted texture: {u}");
        }
        for (e, why) in &report.undecodable {
            println!("undecodable: {e}: {why}");
        }
        bad = !report.is_healthy() || !report.duplicates.is_empty();
    } else {
        let pkg = Package::from_path(Path::new(path)).map_err(|e| e.to_string())?;
        println!(
            "{} textures, {} bytes",
            pkg.entries.len(),
            pkg.total_bytes()
        );
        let dups = pkg.duplicate_hashes();
        for h in &dups {
            println!("duplicate hash: {}", format_hash(*h));
        }
        bad |= !dups.is_empty();
        for e in &pkg.entries {
            if let Err(err) = convert::load_bytes(&e.data) {
                println!("undecodable: {}: {err}", e.name);
                bad = true;
            }
        }
    }
    if bad {
        Err("package has problems (see above)".into())
    } else {
        println!("OK");
        Ok(())
    }
}

fn package_merge(args: &[String]) -> Result<(), String> {
    let pos = positionals(args, &["--comment"]);
    if pos.len() < 3 {
        return Err(
            "usage: texmod2 package merge <out.tpf|out.zip> <in...> [--comment TEXT]".into(),
        );
    }
    let out = pos[0];
    let mut packages = Vec::new();
    for p in &pos[1..] {
        packages.push(Package::from_path(Path::new(p)).map_err(|e| format!("{p}: {e}"))?);
    }
    let merged = texmod_core::package::merge(&packages, comment_arg(args));
    write_package(&merged, out)
}

fn package_convert(args: &[String]) -> Result<(), String> {
    let pos = positionals(args, &["--comment"]);
    if pos.len() < 2 {
        return Err("usage: texmod2 package convert <in> <out.tpf|out.zip>".into());
    }
    let mut pkg = Package::from_path(Path::new(pos[0])).map_err(|e| e.to_string())?;
    if let Some(c) = comment_arg(args) {
        pkg.comment = Some(c.to_string());
    }
    write_package(&pkg, pos[1])
}

fn cmd_convert(args: &[String]) -> Result<(), String> {
    let pos = positionals(args, &["--compress"]);
    if pos.len() < 2 {
        return Err(
            "usage: texmod2 convert <in> <out> [--compress auto|dxt1|dxt5|none] [--no-mipmaps]"
                .into(),
        );
    }
    let c = convert::convert_file(Path::new(pos[0]), Path::new(pos[1]), dds_options(args))
        .map_err(|e| e.to_string())?;
    println!(
        "{} ({}) -> {} ({})",
        c.source.display(),
        c.input_format,
        c.target.display(),
        c.output_format
    );
    Ok(())
}

fn cmd_convert_dir(args: &[String]) -> Result<(), String> {
    let pos = positionals(args, &["--to", "--compress"]);
    let dir = pos.first().ok_or(
        "usage: texmod2 convert-dir <dir> [--to png|dds] [--recursive] [--overwrite] \
         [--split-alpha] [--compress ...] [--no-mipmaps]",
    )?;
    let explicit_to = arg_value(args, "--to").map(|s| s.to_string());
    let recursive = has_flag(args, "--recursive");
    let split = has_flag(args, "--split-alpha");
    if split {
        let dir = Path::new(dir);
        let mut files = Vec::new();
        collect_pngs(dir, recursive, &mut files)?;
        let mut count = 0usize;
        for p in &files {
            match convert::split_alpha(p) {
                Ok(Some(mask)) => {
                    count += 1;
                    println!("alpha: {} -> {}", p.display(), mask.display());
                }
                Ok(None) => {}
                Err(e) => println!("alpha failed: {}: {e}", p.display()),
            }
        }
        println!("split alpha: {count} texture(s)");
        // `--split-alpha` alone must not also convert DDS files to PNG.
        if explicit_to.is_none() {
            return Ok(());
        }
    }
    let to = explicit_to.unwrap_or_else(|| "png".to_string());
    let report = convert::convert_dir(
        Path::new(dir),
        &to,
        dds_options(args),
        has_flag(args, "--overwrite"),
        recursive,
    )
    .map_err(|e| e.to_string())?;
    for c in report.converted.iter().take(20) {
        println!(
            "{} ({}) -> {} ({})",
            c.source.display(),
            c.input_format,
            c.target.display(),
            c.output_format
        );
    }
    if report.converted.len() > 20 {
        println!("... {} more", report.converted.len() - 20);
    }
    for (p, why) in &report.failed {
        println!("failed: {}: {why}", p.display());
    }
    println!("{}", report.summary());
    if report.failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} file(s) failed", report.failed.len()))
    }
}

fn collect_pngs(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("read '{}': {e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_pngs(&path, true, out)?;
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn tpf_info(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: texmod2 tpf info <file.tpf>")?;
    let bytes = read(path)?;
    let entries = tpf::read_entries(&bytes).map_err(|e| e.to_string())?;
    if let Some(c) = tpf::read_comment(&bytes) {
        println!("comment: {c}");
    }
    println!("{} entries:", entries.len());
    for e in &entries {
        println!("  {:>10}  {}", e.data.len(), e.name);
    }
    match tpf::def_from_entries(&entries) {
        Some(Ok(defs)) => {
            println!("texmod.def: {} mappings", defs.len());
            for d in defs.iter().take(10) {
                println!("  {}  {}", format_hash(d.hash), d.path);
            }
            if defs.len() > 10 {
                println!("  ... {} more", defs.len() - 10);
            }
        }
        Some(Err(e)) => println!("texmod.def present but invalid: {e}"),
        None => println!("no texmod.def"),
    }
    Ok(())
}

fn tpf_def(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: texmod2 tpf def <file.tpf>")?;
    let bytes = read(path)?;
    match tpf::read_def_text(&bytes).map_err(|e| e.to_string())? {
        Some(text) => {
            let entries = def::parse(&text).map_err(|e| e.to_string())?;
            for e in &entries {
                println!("{}|{}", format_hash(e.hash), e.path);
            }
            println!("({} mappings)", entries.len());
        }
        None => println!("no texmod.def in package"),
    }
    Ok(())
}

fn tpf_extract(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or("usage: texmod2 tpf extract <file.tpf> <out-dir>")?;
    let out = args
        .get(1)
        .ok_or("usage: texmod2 tpf extract <file.tpf> <out-dir>")?;
    let out_dir = PathBuf::from(out);
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create '{out}': {e}"))?;

    let bytes = read(path)?;
    let entries = tpf::read_entries(&bytes).map_err(|e| e.to_string())?;
    for e in &entries {
        let rel =
            safe_rel_path(&e.name).ok_or_else(|| format!("unsafe entry name '{}'", e.name))?;
        let dest = out_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        std::fs::write(&dest, &e.data).map_err(|e| format!("write {}: {e}", dest.display()))?;
        println!("{}  ({} bytes)", rel.display(), e.data.len());
    }
    Ok(())
}

fn tpf_build(args: &[String]) -> Result<(), String> {
    let def_path = args
        .first()
        .ok_or("usage: texmod2 tpf build <def-file> <out.tpf> [--comment TEXT]")?;
    let out = args
        .get(1)
        .ok_or("usage: texmod2 tpf build <def-file> <out.tpf> [--comment TEXT]")?;
    let comment = comment_arg(args);

    let def_file = Path::new(def_path);
    let text = String::from_utf8_lossy(&read(def_path)?).into_owned();
    let entries = def::parse(&text).map_err(|e| e.to_string())?;
    let dir = def_file.parent().unwrap_or_else(|| Path::new("."));
    let bytes = tpf::build_from_def_with(&entries, dir, comment, build_options(args))
        .map_err(|e| e.to_string())?;
    write_build_output(bytes, out)
}

/// Build a package straight from a folder of hash-named textures
/// (`NAME_0xHASH.ext`), no definition file needed.
fn tpf_build_dir(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .ok_or("usage: texmod2 tpf build-dir <folder> <out.tpf> [--comment TEXT]")?;
    let out = args
        .get(1)
        .ok_or("usage: texmod2 tpf build-dir <folder> <out.tpf> [--comment TEXT]")?;
    let comment = comment_arg(args);
    if let Ok(dups) = def::duplicate_hash_files(Path::new(dir)) {
        for (hash, paths) in &dups {
            println!(
                "warning: {} is claimed by {} files (first wins): {}",
                format_hash(*hash),
                paths.len(),
                paths.join(", ")
            );
        }
    }
    let bytes = tpf::build_from_dir_with(Path::new(dir), comment, build_options(args))
        .map_err(|e| e.to_string())?;
    write_build_output(bytes, out)
}

/// Overlay a folder of hash-named textures onto an existing package.
fn tpf_update(args: &[String]) -> Result<(), String> {
    let base = args
        .first()
        .ok_or("usage: texmod2 tpf update <base.tpf> <folder> <out.tpf> [--comment TEXT]")?;
    let dir = args
        .get(1)
        .ok_or("usage: texmod2 tpf update <base.tpf> <folder> <out.tpf> [--comment TEXT]")?;
    let out = args
        .get(2)
        .ok_or("usage: texmod2 tpf update <base.tpf> <folder> <out.tpf> [--comment TEXT]")?;
    let comment = comment_arg(args);
    let base_bytes = read(base)?;
    let bytes =
        tpf::update_from_dir(&base_bytes, Path::new(dir), comment).map_err(|e| e.to_string())?;
    write_build_output(bytes, out)
}

fn cmd_inject(args: &[String]) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = args;
        Err(
            "the inject command requires a Windows host; on Linux/Proton use ASI or the \
             Drop-in d3d9.dll via Steam/Proton instead"
                .into(),
        )
    }
    #[cfg(windows)]
    {
        let mut exe: Option<String> = None;
        let mut dll: Option<String> = None;
        let mut game_args: Vec<std::ffi::OsString> = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--exe" => exe = it.next().cloned(),
                "--dll" => dll = it.next().cloned(),
                "--" => {
                    game_args.extend(it.map(std::ffi::OsString::from));
                    break;
                }
                other => return Err(format!("unexpected argument '{other}'")),
            }
        }
        let usage =
            "usage: texmod2 inject --exe <game.exe> --dll <texmod_dx9.dll> [-- <game args>]";
        let exe = exe.ok_or(usage)?;
        let dll = dll.ok_or(usage)?;
        let exe_path = Path::new(&exe);
        let compat = texmod_host::Compatibility::probe(exe_path);
        println!("compat: {}", compat.summary());
        for note in compat.notes() {
            println!("note: {note}");
        }
        if !compat.supports_dx9_backend() {
            return Err(format!(
                "{} is {}; the DX9 backend supports 32-bit and 64-bit games",
                exe_path.display(),
                compat.bitness.label()
            ));
        }
        // Ensure no leftover drop-in/ASI artifact would double-hook the device.
        if let Some(dir) = exe_path.parent() {
            let _ = texmod_host::delivery::deactivate_other(dir, texmod_host::Method::Inject);
        }
        let mut launched =
            texmod_host::injector::launch_injected(exe_path, &game_args, Path::new(&dll))
                .map_err(|e| e.to_string())?;
        println!(
            "injected pid={} proxy={}",
            launched.pid,
            launched.dll.display()
        );
        launched.wait_and_restore().map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn cmd_dds(args: &[String]) -> Result<(), String> {
    let sub = args.first().ok_or("usage: texmod2 dds <info|to-ppm> ...")?;
    let rest = &args[1..];
    match sub.as_str() {
        "info" => {
            let path = rest.first().ok_or("usage: texmod2 dds info <file.dds>")?;
            let data = read(path)?;
            let info = texture::parse_header(&data).map_err(|e| e.to_string())?;
            println!(
                "{}x{}  mips={}  format={}",
                info.width,
                info.height,
                info.mip_count,
                info.format.name()
            );
            Ok(())
        }
        "to-ppm" => {
            let inp = rest
                .first()
                .ok_or("usage: texmod2 dds to-ppm <in.dds> <out.ppm>")?;
            let outp = rest
                .get(1)
                .ok_or("usage: texmod2 dds to-ppm <in.dds> <out.ppm>")?;
            let data = read(inp)?;
            let info = texture::parse_header(&data).map_err(|e| e.to_string())?;
            let px = texture::decode_rgba8(&data, &info).map_err(|e| e.to_string())?;
            let pixels = (info.width * info.height) as usize;
            let mut out = Vec::with_capacity(15 + pixels * 3);
            out.extend_from_slice(format!("P6\n{} {}\n255\n", info.width, info.height).as_bytes());
            for i in 0..pixels {
                out.push(px[i * 4]);
                out.push(px[i * 4 + 1]);
                out.push(px[i * 4 + 2]);
            }
            std::fs::write(outp, &out).map_err(|e| format!("write '{outp}': {e}"))?;
            println!("wrote {outp} ({}x{})", info.width, info.height);
            Ok(())
        }
        other => Err(format!("unknown dds subcommand '{other}'")),
    }
}

/// Reject absolute paths and `..` so extraction cannot escape the target dir.
fn safe_rel_path(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}
