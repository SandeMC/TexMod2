//! TexMod2 headless CLI — the primary, game-free test surface.
//!
//! Usage:
//!   texmod2 hash <file>
//!   texmod2 def <def-file>
//!   texmod2 tpf info <file.tpf>
//!   texmod2 tpf def <file.tpf>
//!   texmod2 tpf extract <file.tpf> <out-dir>
//!   texmod2 tpf build <def-file> <out.tpf> [--comment "text"]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use texmod_core::def;
use texmod_core::hash::{format_hash, texmod_checksum};
use texmod_core::texture;
use texmod_core::tpf;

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
        "dds" => cmd_dds(rest),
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
       tpf build <def-file> <out.tpf> [--comment TEXT]\n\
       dds info <file.dds>                  print DDS header info\n\
       dds to-ppm <in.dds> <out.ppm>        decode the first mip to a PPM preview\n"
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
        .ok_or("usage: texmod2 tpf <info|def|extract|build> ...")?;
    let rest = &args[1..];
    match sub.as_str() {
        "info" => tpf_info(rest),
        "def" => tpf_def(rest),
        "extract" => tpf_extract(rest),
        "build" => tpf_build(rest),
        other => Err(format!("unknown tpf subcommand '{other}'")),
    }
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
    let comment = args
        .iter()
        .position(|a| a == "--comment")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str());

    let def_file = Path::new(def_path);
    let text = String::from_utf8_lossy(&read(def_path)?).into_owned();
    let entries = def::parse(&text).map_err(|e| e.to_string())?;
    let dir = def_file.parent().unwrap_or_else(|| Path::new("."));
    let bytes = tpf::build_from_def(&entries, dir, comment).map_err(|e| e.to_string())?;
    std::fs::write(out, &bytes).map_err(|e| format!("write '{out}': {e}"))?;
    println!(
        "wrote {out} ({} bytes, {} entries)",
        bytes.len(),
        entries.len()
    );
    Ok(())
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
