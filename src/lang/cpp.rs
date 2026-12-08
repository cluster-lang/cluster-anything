//! C++ source discovery, `#include`/build-system inspection, and export/dependency lookup.
//!
//! Part 1 establishes first-class `Lang::Cpp` routing across the analyzer and CLI; Part 2 expands
//! this module with `clang++ -Xclang -ast-dump=json` / `tree-sitter-cpp` deep AST & call-site parsing.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};

use super::c;
use super::syntax;
use crate::ts::deps::CrateMatch;
use crate::ts::discover::{FileKind, Package, SourceFile, Workspace};
use crate::ts::exports::{ExportedClass, ExportedFn};
use crate::ts::scan::FileFacts;

pub const CPP_EXTS: &[&str] = &["cpp", "cc", "cxx", "hpp", "hh", "hxx", "ipp", "c", "h"];

/// Discover C++ translation units, headers, and CMake/Meson package metadata under `root`.
pub fn discover(root: &Path) -> Result<Workspace> {
    let mut manifests = Vec::new();
    let mut raw_files: Vec<(String, FileKind)> = Vec::new();

    let walker = crate::walk::filtered(root, |e| {
        if !e.file_type().is_some_and(|t| t.is_dir()) {
            return true;
        }
        let name = e.file_name().to_string_lossy();
        !matches!(
            name.as_ref(),
            "build" | "dist" | "target" | "vendor" | "third_party" | "docs" | ".git"
        ) && !name.starts_with("cmake-build-")
    })
    .hidden(true)
    .require_git(false)
    .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|k| k.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if c::in_arch_dir(&rel) {
            continue;
        }
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        if matches!(name, "Makefile" | "CMakeLists.txt" | "meson.build") {
            let dir = rel
                .rsplit_once('/')
                .map_or(String::new(), |(d, _)| d.to_string());
            if !manifests.contains(&dir) {
                manifests.push(dir);
            }
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !CPP_EXTS.contains(&ext.as_str()) {
            continue;
        }
        let is_test = name.starts_with("test_")
            || rel.contains("/tests/")
            || rel.starts_with("tests/")
            || rel.contains("/test/")
            || rel.ends_with("_test.cpp")
            || rel.ends_with("_test.cc")
            || rel.ends_with("_test.cxx")
            || rel.ends_with("_test.c");
        raw_files.push((
            rel,
            if is_test {
                FileKind::Test
            } else {
                FileKind::Source
            },
        ));
    }

    let root_deps = detect_cmake_deps(root).unwrap_or_default();
    let mut packages: Vec<Package> = manifests
        .iter()
        .map(|dir| Package {
            name: if dir.is_empty() {
                root.file_name()
                    .map_or_else(|| "root".into(), |n| n.to_string_lossy().into_owned())
            } else {
                dir.clone()
            },
            src_root: if root.join(dir).join("src").is_dir() {
                join_rel(dir, "src")
            } else {
                dir.clone()
            },
            dir: dir.clone(),
            deps: if dir.is_empty() {
                root_deps.clone()
            } else {
                detect_cmake_deps(&root.join(dir)).unwrap_or_default()
            },
            dev_deps: Vec::new(),
            namespaces: Vec::new(),
        })
        .collect();

    if !packages.iter().any(|p| p.dir.is_empty()) {
        packages.push(Package {
            name: root
                .file_name()
                .map_or_else(|| "root".into(), |n| n.to_string_lossy().into_owned()),
            src_root: if root.join("src").is_dir() {
                "src".into()
            } else {
                String::new()
            },
            dir: String::new(),
            deps: root_deps,
            dev_deps: Vec::new(),
            namespaces: Vec::new(),
        });
    }
    packages.sort_by(|a, b| a.dir.cmp(&b.dir));

    // A header paired with an implementation unit of the same stem belongs to one logical unit.
    let impl_stems: HashSet<String> = raw_files
        .iter()
        .filter_map(|(f, _)| {
            ["cpp", "cc", "cxx", "c"]
                .iter()
                .find_map(|ext| f.strip_suffix(&format!(".{ext}")))
                .map(|stem| stem.rsplit('/').next().unwrap_or(stem).to_string())
        })
        .collect();
    raw_files.retain(|(f, _)| {
        let header_stem = ["hpp", "hh", "hxx", "h"]
            .iter()
            .find_map(|ext| f.strip_suffix(&format!(".{ext}")));
        header_stem.is_none_or(|h| !impl_stems.contains(h.rsplit('/').next().unwrap_or(h)))
    });
    raw_files.sort_by(|a, b| a.0.cmp(&b.0));

    let files = raw_files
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
                package,
                kind,
            }
        })
        .collect();

    Ok(Workspace { packages, files })
}

fn join_rel(dir: &str, rest: &str) -> String {
    if dir.is_empty() {
        rest.to_string()
    } else {
        format!("{dir}/{rest}")
    }
}

fn detect_cmake_deps(dir: &Path) -> Result<Vec<String>> {
    let cmake = dir.join("CMakeLists.txt");
    if !cmake.exists() {
        return Ok(Vec::new());
    }
    let text =
        std::fs::read_to_string(&cmake).with_context(|| format!("reading {}", cmake.display()))?;
    let mut deps = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("find_package(") {
            if let Some(pkg) = rest.split([' ', ')', '\t']).next() {
                let clean = pkg.trim();
                if !clean.is_empty() {
                    deps.insert(clean.to_string());
                }
            }
        }
    }
    Ok(deps.into_iter().collect())
}

pub fn scan(source: &str) -> FileFacts {
    let mut facts = c::scan(source);
    facts.loc = syntax::loc(source, crate::lang::Lang::Cpp);
    facts
}

pub fn is_cpp_stdlib_header(inner: &str) -> bool {
    matches!(
        inner,
        "iostream"
            | "vector"
            | "string"
            | "string_view"
            | "map"
            | "unordered_map"
            | "set"
            | "unordered_set"
            | "optional"
            | "variant"
            | "memory"
            | "algorithm"
            | "functional"
            | "thread"
            | "mutex"
            | "fstream"
            | "sstream"
            | "filesystem"
            | "chrono"
            | "cstdint"
            | "cstdlib"
            | "cstring"
            | "cstdio"
            | "cmath"
            | "cassert"
            | "regex"
            | "stdexcept"
            | "deque"
            | "list"
            | "queue"
            | "stack"
            | "tuple"
            | "array"
            | "span"
            | "numeric"
            | "atomic"
            | "condition_variable"
    )
}

pub fn resolve(from: &str, spec: &str, index: &HashMap<&str, usize>) -> super::Resolution {
    if spec.starts_with('<') && spec.ends_with('>') {
        let inner = &spec[1..spec.len() - 1];
        if is_cpp_stdlib_header(inner) {
            return super::Resolution::Stdlib;
        }
    }
    c::resolve(from, spec, index)
}

pub fn extract_cpp_classes(file: &str, source: &str) -> Vec<crate::lang::usage::ParsedStructSummary> {
    let mut out = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut pending_template: Vec<String> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("template") {
            let clean = rest
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>');
            pending_template = clean
                .split(',')
                .filter_map(|p| p.split_whitespace().last().map(|s| s.to_string()))
                .collect();
            continue;
        }
        let kind_rest = t
            .strip_prefix("class ")
            .or_else(|| t.strip_prefix("struct "));
        if let Some(rest) = kind_rest {
            let header = rest.split('{').next().unwrap_or(rest).trim();
            if header.ends_with(';') {
                pending_template.clear();
                continue;
            }
            let (name_part, bases) = if let Some((n, b)) = header.split_once(':') {
                let bs = b
                    .split(',')
                    .filter_map(|part| part.split_whitespace().last().map(|s| s.to_string()))
                    .collect();
                (n.trim(), bs)
            } else {
                (header, Vec::new())
            };
            let name = name_part
                .split([' ', '<'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !name.is_empty() && t.contains('{') {
                let mut fields = Vec::new();
                let mut j = idx + 1;
                let mut depth = 1i32;
                while j < lines.len() && depth > 0 {
                    let fl = lines[j].trim();
                    depth += fl.matches('{').count() as i32;
                    depth -= fl.matches('}').count() as i32;
                    if depth == 1
                        && !fl.is_empty()
                        && !fl.starts_with("//")
                        && !fl.ends_with(':')
                        && !fl.contains('(')
                        && fl.ends_with(';')
                    {
                        let body = fl.trim_end_matches(';').trim();
                        if let Some((ty, nm)) = body.rsplit_once([' ', '*']) {
                            let fname = nm.trim().trim_start_matches('*');
                            if !fname.is_empty() {
                                fields.push(crate::lang::usage::ParsedField {
                                    name: fname.to_string(),
                                    ty: ty.trim().to_string(),
                                });
                            }
                        }
                    }
                    j += 1;
                }
                out.push(crate::lang::usage::ParsedStructSummary {
                    name,
                    file: file.to_string(),
                    line: u32::try_from(idx + 1).unwrap_or(u32::MAX),
                    fields,
                    bases,
                    type_params: std::mem::take(&mut pending_template),
                });
            }
        } else if !t.is_empty() {
            pending_template.clear();
        }
    }
    out
}

pub fn exports(path: &str, source: &str) -> (Vec<ExportedFn>, Vec<ExportedClass>) {
    (c::exports(path, source), Vec::new())
}

pub fn lookup(header: &str) -> Option<CrateMatch> {
    c::lookup(header)
}
