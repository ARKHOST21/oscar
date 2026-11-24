//! Embeds the repository's `skills/` tree, so the single `oscar` binary
//! carries its bundled skills. Files are listed in a stable order.

use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            // A new file changes its directory, so watch every directory.
            println!("cargo:rerun-if-changed={}", path.display());
            collect(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../../skills");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    collect(&root, &mut files);
    // The user documentation (docs/*.md) is also the oscar-agent skill's
    // reference set: one source for the website and for Oscar's knowledge of
    // itself.
    let docs = manifest.join("../../docs");
    println!("cargo:rerun-if-changed={}", docs.display());
    let mut doc_files: Vec<PathBuf> = std::fs::read_dir(&docs)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file())
                .collect()
        })
        .unwrap_or_default();
    doc_files.sort();

    let mut code = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for doc in &doc_files {
        println!("cargo:rerun-if-changed={}", doc.display());
        let name = doc.file_name().unwrap().to_string_lossy();
        let abs = doc.canonicalize().unwrap();
        code.push_str(&format!(
            "    (\"oscar/oscar-agent/references/{name}\", include_bytes!({:?})),\n",
            abs.display().to_string()
        ));
    }
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let abs = file.canonicalize().unwrap();
        code.push_str(&format!(
            "    ({rel:?}, include_bytes!({:?})),\n",
            abs.display().to_string()
        ));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bundled_files.rs");
    std::fs::write(out, code).unwrap();
}
