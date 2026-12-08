//! Rust source discovery, dependency extraction (`Cargo.toml`), risks, and `pub fn` exports
//! for analyzing and migrating existing Rust workspaces into pure Cluster (`.cl`).

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;

use crate::risks::Risk;
use crate::ts::deps::CrateMatch;
use crate::ts::discover::{FileKind, Package, SourceFile, Workspace};
use crate::ts::exports::{ExportedClass, ExportedFn, Param};
use crate::ts::scan::{FileFacts, Import};

const SKIP_DIRS: &[&str] = &[
    "target",
    ".git",
    "node_modules",
    "dist",
    "build",
    "vendor",
    "fixtures",
    "examples",
    "docs",
    "website",
];

/// Discover Cargo manifests, declared dependencies, and `.rs` source/test files in `root`.
pub fn discover(root: &Path) -> Result<Workspace> {
    let mut manifests = Vec::new();
    let mut files = Vec::new();
    let walker = crate::walk::filtered(root, |e| {
        !(e.file_type().is_some_and(|t| t.is_dir())
            && SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
    })
    .hidden(true)
    .require_git(false)
    .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        if name == "Cargo.toml" {
            let dir = rel
                .rsplit_once('/')
                .map_or(String::new(), |(d, _)| d.to_string());
            if !manifests.contains(&dir) {
                manifests.push(dir);
            }
        } else if name.ends_with(".rs") {
            let is_test = name.ends_with("_test.rs")
                || rel
                    .split('/')
                    .any(|p| matches!(p, "tests" | "test" | "benches"));
            files.push((
                rel,
                if is_test {
                    FileKind::Test
                } else {
                    FileKind::Source
                },
            ));
        }
    }

    let mut packages: Vec<Package> = manifests
        .iter()
        .map(|dir| read_package(root, dir))
        .collect();
    if !packages.iter().any(|p| p.dir.is_empty()) {
        packages.push(read_package(root, ""));
    }
    packages.sort_by(|a, b| a.dir.cmp(&b.dir));
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let source_files = files
        .into_iter()
        .map(|(path, kind)| {
            let package = packages
                .iter()
                .enumerate()
                .filter(|(_, p)| p.dir.is_empty() || path.starts_with(&format!("{}/", p.dir)))
                .max_by_key(|(_, p)| p.dir.len())
                .map_or(0, |(i, _)| i);
            SourceFile {
                path,
                kind,
                package,
            }
        })
        .collect();

    Ok(Workspace {
        packages,
        files: source_files,
    })
}

fn read_package(root: &Path, dir: &str) -> Package {
    let manifest_path = if dir.is_empty() {
        root.join("Cargo.toml")
    } else {
        root.join(dir).join("Cargo.toml")
    };
    let text = std::fs::read_to_string(&manifest_path).unwrap_or_default();
    let mut name = if dir.is_empty() {
        root.file_name()
            .map_or_else(|| "root".into(), |n| n.to_string_lossy().into_owned())
    } else {
        dir.to_string()
    };
    let mut deps = BTreeSet::new();
    let mut dev_deps = BTreeSet::new();

    if let Ok(doc) = text.parse::<toml_edit::DocumentMut>() {
        if let Some(pkg_name) = doc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
        {
            name = pkg_name.to_string();
        }
        let collect_deps = |tbl: &toml_edit::Table, out: &mut BTreeSet<String>| {
            for (k, v) in tbl.iter() {
                // Skip local path-only workspace crates from external dependency reports
                let is_path = v.get("path").is_some();
                if !is_path {
                    out.insert(k.to_string());
                }
            }
        };
        if let Some(t) = doc.get("dependencies").and_then(|d| d.as_table()) {
            collect_deps(t, &mut deps);
        }
        if let Some(t) = doc.get("dev-dependencies").and_then(|d| d.as_table()) {
            collect_deps(t, &mut dev_deps);
        }
        if let Some(targets) = doc.get("target").and_then(|t| t.as_table()) {
            for (_, tv) in targets.iter() {
                if let Some(dt) = tv.get("dependencies").and_then(|d| d.as_table()) {
                    collect_deps(dt, &mut deps);
                }
            }
        }
    }

    let src_root = if dir.is_empty() {
        if root.join("src").is_dir() {
            "src".into()
        } else {
            String::new()
        }
    } else if root.join(dir).join("src").is_dir() {
        format!("{dir}/src")
    } else {
        dir.to_string()
    };

    Package {
        name,
        dir: dir.to_string(),
        src_root,
        deps: deps.into_iter().collect(),
        dev_deps: dev_deps.into_iter().collect(),
        namespaces: Vec::new(),
    }
}

/// Scan a `.rs` file for `use` imports, platform flags, and line/loop stats.
pub fn scan(_path: &str, text: &str) -> FileFacts {
    let mut facts = FileFacts {
        loc: text.lines().filter(|l| !l.trim().is_empty()).count(),
        ..FileFacts::default()
    };
    let mut in_block_comment = false;
    let mut in_raw_str = false;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let line_no = (idx + 1) as u32;
        if in_block_comment {
            if trimmed.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("/*") {
            if !trimmed.contains("*/") {
                in_block_comment = true;
            }
            continue;
        }
        if in_raw_str {
            if trimmed.contains("\"#") {
                in_raw_str = false;
            }
            continue;
        }
        if trimmed.contains("r#\"") && !trimmed.matches("\"#").next().is_some() {
            in_raw_str = true;
        }
        if trimmed.starts_with("//") || trimmed.starts_with('"') {
            continue;
        }
        if trimmed.contains("for ") || trimmed.contains("while ") || trimmed.contains("loop ") {
            facts.loops += 1;
        }
        if trimmed.contains("unsafe ") || trimmed.contains("unsafe{") {
            facts
                .risks
                .entry(Risk::PlatformSpecific)
                .or_default()
                .push(line_no);
        }
        if let Some(rest) = trimmed
            .strip_prefix("use ")
            .or_else(|| trimmed.strip_prefix("pub use "))
            && (rest.contains("::") || rest.trim_end().ends_with(';'))
        {
            let root = rest
                .split("::")
                .next()
                .unwrap_or("")
                .trim()
                .trim_end_matches(';');
            let valid_ident = !root.is_empty()
                && root.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !root.starts_with(|c: char| c.is_ascii_digit());
            if valid_ident && !matches!(root, "crate" | "self" | "super" | "std" | "core" | "alloc") {
                facts.imports.push(Import {
                    specifier: root.to_string(),
                    type_only: false,
                    dynamic: false,
                });
            }
        }
    }
    facts
}

/// Map common Rust crate names (when migrating Rust -> Cluster or analyzing dependencies).
pub fn crate_for(name: &str) -> Option<CrateMatch> {
    match name {
        "serde" | "serde_json" => Some(CrateMatch {
            crates: "std/json",
            fit: crate::ts::deps::Fit::Good,
            note: "Map JSON/serialization to Cluster std/json.",
            row: 0,
        }),
        "libc" | "nix" | "rustix" => Some(CrateMatch {
            crates: "std/sysutil",
            fit: crate::ts::deps::Fit::Partial,
            note: "Map OS syscalls to std/sysutil and Cluster Linux FFI packages.",
            row: 1,
        }),
        "sha2" | "ring" | "rustls" | "rcgen" => Some(CrateMatch {
            crates: "std/crypto, std/tls",
            fit: crate::ts::deps::Fit::Good,
            note: "Map crypto/TLS to std/crypto & std/tls.",
            row: 2,
        }),
        "ureq" | "reqwest" | "hyper" | "axum" => Some(CrateMatch {
            crates: "std/http",
            fit: crate::ts::deps::Fit::Good,
            note: "Map HTTP client/server to std/http.",
            row: 3,
        }),
        "regex" | "regex-lite" => Some(CrateMatch {
            crates: "std/strbuf",
            fit: crate::ts::deps::Fit::Partial,
            note: "Map string scanning/regex to std/strbuf.",
            row: 4,
        }),
        _ => None,
    }
}

fn map_rust_type(ty: &str) -> String {
    let t = ty.trim();
    if t.is_empty() || t == "()" {
        return "void".to_string();
    }
    if matches!(t, "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize") {
        return "int".to_string();
    }
    if matches!(t, "f32" | "f64") {
        return "number".to_string();
    }
    if t == "bool" {
        return "boolean".to_string();
    }
    if matches!(t, "str" | "&str" | "String" | "&String") {
        return "string".to_string();
    }
    if t == "&[u8]" || t == "Vec<u8>" {
        return "bytes".to_string();
    }
    if let Some(inner) = t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
        return format!("{} | undefined", map_rust_type(inner));
    }
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        return format!("{}[]", map_rust_type(inner));
    }
    if let Some(inner) = t.strip_prefix("Result<").and_then(|s| s.strip_suffix('>')) {
        let ok = inner.split(',').next().unwrap_or("unknown");
        return map_rust_type(ok);
    }
    "unknown".to_string()
}

/// Extract top-level `pub fn` exports from `.rs` source text into normalized `ExportedFn` records.
pub fn exports(file: &str, text: &str) -> (Vec<ExportedFn>, Vec<ExportedClass>) {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("pub fn ") else {
            continue;
        };
        let Some((name_part, after_paren)) = rest.split_once('(') else {
            continue;
        };
        let name = name_part.split('<').next().unwrap_or("").trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let Some((params_raw, tail)) = after_paren.rsplit_once(')') else {
            continue;
        };
        if params_raw.contains("self") {
            continue;
        }
        let mut params = Vec::new();
        for p in params_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((pname, pty)) = p.split_once(':') {
                let pname = pname.trim().trim_start_matches("mut ").trim();
                if !pname.is_empty() {
                    params.push(Param {
                        name: pname.to_string(),
                        ts_type: map_rust_type(pty),
                        optional: false,
                        rest: false,
                        default: None,
                        keyword_only: false,
                        native_type: Some(pty.trim().to_string()),
                    });
                }
            }
        }
        let ret_part = tail
            .trim()
            .split('{')
            .next()
            .unwrap_or("")
            .trim()
            .strip_prefix("->")
            .map_or("()", |r| r.split("where").next().unwrap_or(r).trim());
        out.push(ExportedFn {
            name: name.to_string(),
            params,
            returns: map_rust_type(ret_part),
            is_async: false,
            is_generator: false,
            type_params: Vec::new(),
            uses_instanceof: false,
            blocker: None,
            file: file.to_string(),
            line: (idx + 1) as u32,
            native_return: Some(ret_part.to_string()),
            prototype: None,
        });
    }
    (out, Vec::new())
}

/// Resolve a `use <root>::...` specifier from `.rs` sources into file, external crate, or stdlib.
pub fn resolve(
    spec: &str,
    index: &std::collections::HashMap<&str, usize>,
    ws: &Workspace,
) -> super::Resolution {
    let clean = spec.split("::").next().unwrap_or(spec).trim();
    if matches!(clean, "std" | "core" | "alloc" | "crate" | "self" | "super") {
        return super::Resolution::Stdlib;
    }
    for pkg in &ws.packages {
        let norm_pkg = pkg.name.replace('-', "_");
        if norm_pkg == clean {
            let candidate = if pkg.src_root.is_empty() {
                "lib.rs".to_string()
            } else {
                format!("{}/lib.rs", pkg.src_root)
            };
            if let Some(&idx) = index.get(candidate.as_str()) {
                return super::Resolution::File(idx);
            }
            return super::Resolution::Stdlib;
        }
    }
    super::Resolution::External(clean.to_string())
}
