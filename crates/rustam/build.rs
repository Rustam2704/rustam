#[path = "src/anim/validate.rs"]
mod validate;

use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/anim");
    let mut paths: Vec<PathBuf> = fs::read_dir("assets/anim")
        .expect("assets/anim")
        .map(|entry| entry.expect("asset entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "tgs"))
        .collect();
    paths.sort();
    let mut generated = String::from("pub const EMBEDDED: &[(&str, &[u8])] = &[\n");
    for path in paths {
        let name = path.file_stem().unwrap().to_str().expect("UTF-8 asset name");
        assert!(name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "invalid asset name: {name}");
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{} → {e}", path.display()));
        validate::check_tgs(&bytes).unwrap_or_else(|e| panic!("{} → {e}", path.display()));
        generated.push_str(&format!("    ({name:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/anim/{name}.tgs\"))),\n"));
    }
    generated.push_str("];\n");
    fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("anim_assets.rs"), generated).unwrap();
}
