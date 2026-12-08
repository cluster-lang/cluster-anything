//! Deep AST & call-site usage extraction for Python, C, C++, and Rust repositories.
//!
//! Captures not only which external dependencies a repo imports, but also the exact symbols,
//! receiver types, arguments, structs, enums, constants, and functions used across all files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

use super::{Lang, c, cpp, go, java, python, rust, syntax};
use crate::modules::{infer_domain, normalize_mod_ident, normalize_pkg_slug};
use crate::ts::discover::FileKind;
use crate::ts::exports::{ExportedClass, ExportedFn};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiCallSite {
    pub symbol: String,
    pub qualifier: String,
    pub args_preview: Vec<String>,
    pub file: String,
    pub line: u32,
    pub snippet: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalDepUsage {
    pub raw_dep: String,
    pub pkg_slug: String,
    pub mod_ident: String,
    pub domain: String,
    pub imported_symbols: Vec<String>,
    pub called_apis: Vec<ApiCallSite>,
    pub used_types: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedField {
    pub name: String,
    pub ty: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedStructSummary {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub fields: Vec<ParsedField>,
    pub bases: Vec<String>,
    pub type_params: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedEnumSummary {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub variants: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedConstantSummary {
    pub name: String,
    pub ty_hint: String,
    pub value_expr: String,
    pub file: String,
    pub line: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RepoUsageProfile {
    pub lang: Lang,
    pub source_files: Vec<String>,
    pub deps: Vec<ExternalDepUsage>,
    pub local_imports: BTreeMap<String, Vec<String>>,
    pub structs: Vec<ParsedStructSummary>,
    pub enums: Vec<ParsedEnumSummary>,
    pub constants: Vec<ParsedConstantSummary>,
    pub functions: Vec<ExportedFn>,
    pub classes: Vec<ExportedClass>,
    pub total_call_sites: usize,
}

/// Extract full dependency call sites and structural facts from a repository.
pub fn extract_repo_usage(root: &Path, lang: Option<Lang>) -> Result<RepoUsageProfile> {
    let lang = lang.unwrap_or_else(|| Lang::detect(root));
    let ws = crate::lang::discover(lang, root)?;

    let mut profile = RepoUsageProfile {
        lang,
        ..Default::default()
    };
    let mut dep_map: BTreeMap<String, DepAcc> = BTreeMap::new();

    if lang == Lang::Rust {
        for pkg in &ws.packages {
            for dep in &pkg.deps {
                ensure_dep(&mut dep_map, dep);
            }
        }
    } else if lang == Lang::Cpp {
        for pkg in &ws.packages {
            for dep in &pkg.deps {
                ensure_dep(&mut dep_map, dep);
            }
        }
    }

    if lang == Lang::C || lang == Lang::Cpp {
        c::use_typedefs(root);
    }

    for sf in &ws.files {
        if sf.kind == FileKind::Test {
            continue;
        }
        profile.source_files.push(sf.path.clone());
        let full = root.join(&sf.path);
        let Ok(src) = std::fs::read_to_string(&full) else {
            continue;
        };

        // Include paired header declarations for C / C++ units.
        if lang == Lang::C || lang == Lang::Cpp {
            for hdr_ext in ["hpp", "hh", "hxx", "h"] {
                if let Some(stem) = sf.path.rsplit_once('.').map(|(s, _)| s) {
                    let hdr_rel = format!("{stem}.{hdr_ext}");
                    if let Ok(hdr_src) = std::fs::read_to_string(root.join(&hdr_rel)) {
                        extract_file_usage(
                            lang,
                            root,
                            &hdr_rel,
                            &hdr_src,
                            &mut dep_map,
                            &mut profile,
                        );
                    }
                }
            }
        }

        extract_file_usage(lang, root, &sf.path, &src, &mut dep_map, &mut profile);
    }

    for (raw_dep, acc) in dep_map {
        let mut called_apis = acc.calls;
        called_apis.sort_by(|a, b| {
            a.symbol
                .cmp(&b.symbol)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });
        profile.total_call_sites += called_apis.len();
        profile.deps.push(ExternalDepUsage {
            pkg_slug: normalize_pkg_slug(&raw_dep),
            mod_ident: normalize_mod_ident(&raw_dep),
            domain: infer_domain(&raw_dep).to_string(),
            raw_dep,
            imported_symbols: acc.symbols.into_iter().collect(),
            called_apis,
            used_types: acc.used_types.into_iter().collect(),
            files: acc.files.into_iter().collect(),
        });
    }

    Ok(profile)
}

#[derive(Default)]
struct DepAcc {
    symbols: BTreeSet<String>,
    calls: Vec<ApiCallSite>,
    used_types: BTreeSet<String>,
    files: BTreeSet<String>,
}

fn ensure_dep<'a>(map: &'a mut BTreeMap<String, DepAcc>, raw_dep: &str) -> &'a mut DepAcc {
    map.entry(raw_dep.to_string()).or_default()
}

fn extract_file_usage(
    lang: Lang,
    root: &Path,
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let (fns, classes) = crate::lang::exports(lang, file, src);
    profile.functions.extend(fns);
    profile.classes.extend(classes);

    match lang {
        Lang::Python => extract_python_file(root, file, src, dep_map, profile),
        Lang::C => extract_c_file(root, file, src, dep_map, profile),
        Lang::Cpp => extract_cpp_file(root, file, src, dep_map, profile),
        Lang::Rust => extract_rust_file(file, src, dep_map, profile),
        Lang::Java => extract_java_file(file, src, dep_map, profile),
        Lang::Go => extract_go_file(file, src, dep_map, profile),
        _ => {}
    }
}

fn extract_python_file(
    root: &Path,
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let mut alias_to_dep: BTreeMap<String, String> = BTreeMap::new();
    let mut symbol_to_dep: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut locals = BTreeSet::new();

    if let Some(tree) = syntax::parse(&tree_sitter_python::LANGUAGE.into(), src) {
        let root_node = tree.root_node();
        syntax::walk(root_node, |node| match node.kind() {
            "import_statement" => {
                for name_node in syntax::named_children(node) {
                    let text = syntax::text(name_node, src).trim();
                    if text.is_empty() {
                        continue;
                    }
                    let (mod_path, alias) = parse_py_alias(text);
                    let top = mod_path.split('.').next().unwrap_or(mod_path).trim();
                    if is_py_local_module(root, file, top) {
                        locals.insert(mod_path.to_string());
                    } else if !top.is_empty() {
                        let acc = ensure_dep(dep_map, top);
                        acc.files.insert(file.to_string());
                        alias_to_dep.insert(alias.to_string(), top.to_string());
                    }
                }
            }
            "import_from_statement" => {
                let raw = syntax::text(node, src).trim();
                if let Some((from_mod, names)) = parse_py_from_import(raw) {
                    if from_mod.starts_with('.') {
                        locals.insert(from_mod.to_string());
                    } else {
                        let top = from_mod.split('.').next().unwrap_or(&from_mod);
                        if is_py_local_module(root, file, top) {
                            locals.insert(from_mod);
                        } else if !top.is_empty() {
                            let acc = ensure_dep(dep_map, top);
                            acc.files.insert(file.to_string());
                            for (sym, alias) in names {
                                if sym == "*" {
                                    continue;
                                }
                                acc.symbols.insert(sym.clone());
                                symbol_to_dep.insert(alias, (top.to_string(), sym));
                            }
                        }
                    }
                }
            }
            "class_definition" => {
                if let Some(summary) = extract_py_class(node, file, src) {
                    profile.structs.push(summary);
                }
            }
            "call" => {
                if let Some(func_node) = node.child_by_field_name("function") {
                    let fn_text = syntax::text(func_node, src).trim();
                    let args = extract_py_args(node.child_by_field_name("arguments"), src);
                    let ln = syntax::line(node);
                    let snippet = syntax::text(node, src).lines().next().unwrap_or("").trim();
                    if let Some((recv, member)) = fn_text.split_once('.') {
                        let head = recv.trim();
                        let sym = member.trim();
                        if let Some(dep) = alias_to_dep.get(head) {
                            let acc = ensure_dep(dep_map, dep);
                            acc.files.insert(file.to_string());
                            acc.symbols.insert(sym.to_string());
                            acc.calls.push(ApiCallSite {
                                symbol: sym.to_string(),
                                qualifier: head.to_string(),
                                args_preview: args,
                                file: file.to_string(),
                                line: ln,
                                snippet: truncate_snippet(snippet),
                            });
                        } else if let Some((dep, orig)) = symbol_to_dep.get(head) {
                            let acc = ensure_dep(dep_map, dep);
                            acc.used_types.insert(orig.clone());
                            acc.calls.push(ApiCallSite {
                                symbol: format!("{orig}.{sym}"),
                                qualifier: head.to_string(),
                                args_preview: args,
                                file: file.to_string(),
                                line: ln,
                                snippet: truncate_snippet(snippet),
                            });
                        }
                    } else if let Some((dep, orig)) = symbol_to_dep.get(fn_text) {
                        let acc = ensure_dep(dep_map, dep);
                        acc.calls.push(ApiCallSite {
                            symbol: orig.clone(),
                            qualifier: dep.clone(),
                            args_preview: args,
                            file: file.to_string(),
                            line: ln,
                            snippet: truncate_snippet(snippet),
                        });
                    }
                }
            }
            "assignment" if is_py_module_level(node) => {
                if let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) {
                    let name = syntax::text(left, src).trim();
                    let val = syntax::text(right, src).trim();
                    if is_upper_const(name) && !val.is_empty() {
                        profile.constants.push(ParsedConstantSummary {
                            name: name.to_string(),
                            ty_hint: infer_py_const_type(val),
                            value_expr: truncate_snippet(val),
                            file: file.to_string(),
                            line: syntax::line(node),
                        });
                    }
                }
            }
            _ => {}
        });
    } else {
        let facts = python::scan(src);
        for imp in facts.imports {
            let top = imp.specifier.split('.').next().unwrap_or(&imp.specifier);
            if !top.is_empty() && !imp.specifier.starts_with('.') {
                ensure_dep(dep_map, top).files.insert(file.to_string());
            }
        }
    }

    if !locals.is_empty() {
        profile
            .local_imports
            .entry(file.to_string())
            .or_default()
            .extend(locals);
    }
}

fn is_py_module_level(node: Node) -> bool {
    let Some(p) = node.parent() else {
        return false;
    };
    if p.kind() == "module" {
        return true;
    }
    p.kind() == "expression_statement" && p.parent().is_some_and(|gp| gp.kind() == "module")
}

fn parse_py_alias(raw: &str) -> (&str, &str) {
    if let Some((a, b)) = raw.split_once(" as ") {
        (a.trim(), b.trim())
    } else {
        let mod_name = raw.trim();
        let top = mod_name.split('.').next().unwrap_or(mod_name);
        (mod_name, top)
    }
}

fn parse_py_from_import(raw: &str) -> Option<(String, Vec<(String, String)>)> {
    let rest = raw.strip_prefix("from ")?.trim();
    let (module, imported) = rest.split_once(" import ")?;
    let clean_mod = module.trim().to_string();
    let mut items = Vec::new();
    let cleaned = imported
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')');
    for part in cleaned.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let (orig, alias) = if let Some((a, b)) = p.split_once(" as ") {
            (a.trim().to_string(), b.trim().to_string())
        } else {
            (p.to_string(), p.to_string())
        };
        items.push((orig, alias));
    }
    Some((clean_mod, items))
}

fn is_py_local_module(root: &Path, current_file: &str, top: &str) -> bool {
    if top.is_empty() {
        return false;
    }
    if root.join(format!("{top}.py")).exists() || root.join(top).join("__init__.py").exists() {
        return true;
    }
    if let Some(parent) = Path::new(current_file).parent() {
        let rel_dir = root.join(parent);
        if rel_dir.join(format!("{top}.py")).exists() || rel_dir.join(top).exists() {
            return true;
        }
    }
    false
}

fn extract_py_class(node: Node, file: &str, src: &str) -> Option<ParsedStructSummary> {
    let name_node = node.child_by_field_name("name")?;
    let name = syntax::text(name_node, src).trim().to_string();
    let mut fields = Vec::new();
    let mut bases = Vec::new();
    if let Some(sup) = node.child_by_field_name("superclasses") {
        let sup_txt = syntax::text(sup, src)
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')');
        for b in sup_txt.split(',') {
            let clean = b.trim();
            if !clean.is_empty() {
                bases.push(clean.to_string());
            }
        }
    }
    if let Some(body) = node.child_by_field_name("body") {
        syntax::walk(body, |n| {
            if n.kind() == "assignment" {
                if let Some(left) = n.child_by_field_name("left") {
                    let raw_left = syntax::text(left, src).trim();
                    let fname = raw_left.strip_prefix("self.").unwrap_or(raw_left);
                    if !fname.contains('.') && !fname.contains('[') {
                        let ty = n
                            .child_by_field_name("type")
                            .map_or_else(|| "unknown".into(), |t| syntax::text(t, src).trim().into());
                        if !fields.iter().any(|f: &ParsedField| f.name == fname) {
                            fields.push(ParsedField {
                                name: fname.to_string(),
                                ty,
                            });
                        }
                    }
                }
            }
        });
    }
    Some(ParsedStructSummary {
        name,
        file: file.to_string(),
        line: syntax::line(node),
        fields,
        bases,
        type_params: Vec::new(),
    })
}

fn extract_py_args(args_node: Option<Node>, src: &str) -> Vec<String> {
    let Some(node) = args_node else {
        return Vec::new();
    };
    syntax::named_children(node)
        .into_iter()
        .take(6)
        .map(|n| truncate_snippet(syntax::text(n, src).trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

fn extract_c_file(
    _root: &Path,
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let facts = c::scan(src);
    let mut external_headers = Vec::new();
    let mut locals = Vec::new();
    for imp in &facts.imports {
        if imp.specifier.starts_with('<') && imp.specifier.ends_with('>') {
            let hdr = &imp.specifier[1..imp.specifier.len() - 1];
            if !is_c_standard_header(hdr) {
                external_headers.push(hdr.to_string());
                ensure_dep(dep_map, hdr).files.insert(file.to_string());
            }
        } else {
            locals.push(imp.specifier.trim_matches('"').to_string());
        }
    }
    if !locals.is_empty() {
        profile
            .local_imports
            .entry(file.to_string())
            .or_default()
            .extend(locals);
    }

    if let Some(tree) = syntax::parse(&tree_sitter_c::LANGUAGE.into(), src) {
        syntax::walk(tree.root_node(), |node| match node.kind() {
            "struct_specifier" => {
                if let (Some(name_n), Some(body_n)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("body"),
                ) {
                    let name = syntax::text(name_n, src).trim().to_string();
                    let fields = extract_c_struct_fields(body_n, src);
                    if !name.is_empty() {
                        profile.structs.push(ParsedStructSummary {
                            name,
                            file: file.to_string(),
                            line: syntax::line(node),
                            fields,
                            bases: Vec::new(),
                            type_params: Vec::new(),
                        });
                    }
                }
            }
            "enum_specifier" => {
                if let Some(body_n) = node.child_by_field_name("body") {
                    let name = node
                        .child_by_field_name("name")
                        .map_or_else(|| "AnonEnum".into(), |n| syntax::text(n, src).trim().into());
                    let mut variants = Vec::new();
                    for child in syntax::named_children(body_n) {
                        if child.kind() == "enumerator" {
                            if let Some(vn) = child.child_by_field_name("name") {
                                variants.push(syntax::text(vn, src).trim().to_string());
                            }
                        }
                    }
                    if !variants.is_empty() {
                        profile.enums.push(ParsedEnumSummary {
                            name,
                            file: file.to_string(),
                            line: syntax::line(node),
                            variants,
                        });
                    }
                }
            }
            "preproc_def" => {
                if let (Some(name_n), Some(val_n)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    let name = syntax::text(name_n, src).trim().to_string();
                    let val = syntax::text(val_n, src).trim().to_string();
                    if !name.is_empty() && !val.is_empty() {
                        profile.constants.push(ParsedConstantSummary {
                            name,
                            ty_hint: infer_c_const_type(&val),
                            value_expr: truncate_snippet(&val),
                            file: file.to_string(),
                            line: syntax::line(node),
                        });
                    }
                }
            }
            "call_expression" => {
                if let Some(fn_n) = node.child_by_field_name("function") {
                    let sym = syntax::text(fn_n, src).trim();
                    if let Some(hdr) = infer_c_header_from_symbol(sym, &external_headers) {
                        let args = extract_py_args(node.child_by_field_name("arguments"), src);
                        let acc = ensure_dep(dep_map, &hdr);
                        acc.symbols.insert(sym.to_string());
                        acc.calls.push(ApiCallSite {
                            symbol: sym.to_string(),
                            qualifier: hdr,
                            args_preview: args,
                            file: file.to_string(),
                            line: syntax::line(node),
                            snippet: truncate_snippet(syntax::text(node, src).trim()),
                        });
                    }
                }
            }
            _ => {}
        });
    }
}

fn extract_c_struct_fields(body: Node, src: &str) -> Vec<ParsedField> {
    let mut fields = Vec::new();
    for ch in syntax::named_children(body) {
        if ch.kind() == "field_declaration" {
            let ty: String = ch
                .child_by_field_name("type")
                .map_or_else(|| "unknown".into(), |t| syntax::text(t, src).trim().to_string());
            for dec in syntax::named_children(ch) {
                if dec.kind().contains("identifier") || dec.kind() == "pointer_declarator" {
                    let raw = syntax::text(dec, src).trim();
                    let name = raw
                        .trim_start_matches('*')
                        .split('[')
                        .next()
                        .unwrap_or(raw)
                        .trim();
                    if !name.is_empty() && name != ty {
                        fields.push(ParsedField {
                            name: name.to_string(),
                            ty: if raw.contains('*') {
                                format!("{ty}*")
                            } else {
                                ty.clone()
                            },
                        });
                    }
                }
            }
        }
    }
    fields
}

fn extract_cpp_file(
    root: &Path,
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    // Reuse C extraction for `#include`, constants, structs, enums, and calls.
    extract_c_file(root, file, src, dep_map, profile);
    // Prune C++ STL headers that extract_c_file wouldn't know unless checked.
    dep_map.retain(|hdr, _| !cpp::is_cpp_stdlib_header(hdr));

    // Also try Clang JSON AST on the file when clang++ is available, plus syntax fallback for classes/templates.
    if let Some(clang_items) = probe_clang_cpp_ast(root, file) {
        for item in clang_items {
            if !profile
                .structs
                .iter()
                .any(|s| s.name == item.name && s.file == file)
            {
                profile.structs.push(item);
            }
        }
    } else {
        for class_sum in cpp::extract_cpp_classes(file, src) {
            if !profile
                .structs
                .iter()
                .any(|s| s.name == class_sum.name && s.file == file)
            {
                profile.structs.push(class_sum);
            }
        }
    }
}

/// Optional deep AST probe via `clang++ -Xclang -ast-dump=json -fsyntax-only`.
fn probe_clang_cpp_ast(root: &Path, rel_file: &str) -> Option<Vec<ParsedStructSummary>> {
    let full = root.join(rel_file);
    let out = Command::new("clang++")
        .args(["-std=c++20", "-fsyntax-only", "-Xclang", "-ast-dump=json"])
        .arg(&full)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let inner = json.get("inner")?.as_array()?;
    let mut out_structs = Vec::new();
    for node in inner {
        let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind != "CXXRecordDecl" && kind != "ClassTemplateDecl" {
            continue;
        }
        let is_from_target = node
            .get("loc")
            .and_then(|l| l.get("file"))
            .and_then(|f| f.as_str())
            .is_none_or(|f| f.ends_with(rel_file));
        if !is_from_target {
            continue;
        }
        let Some(name) = node.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let mut fields = Vec::new();
        if let Some(children) = node.get("inner").and_then(|v| v.as_array()) {
            for ch in children {
                if ch.get("kind").and_then(|v| v.as_str()) == Some("FieldDecl") {
                    if let Some(fname) = ch.get("name").and_then(|v| v.as_str()) {
                        let fty = ch
                            .get("type")
                            .and_then(|t| t.get("qualType"))
                            .and_then(|q| q.as_str())
                            .unwrap_or("unknown");
                        fields.push(ParsedField {
                            name: fname.to_string(),
                            ty: fty.to_string(),
                        });
                    }
                }
            }
        }
        let line = node
            .get("loc")
            .and_then(|l| l.get("line"))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(1);
        out_structs.push(ParsedStructSummary {
            name: name.to_string(),
            file: rel_file.to_string(),
            line,
            fields,
            bases: Vec::new(),
            type_params: if kind == "ClassTemplateDecl" {
                vec!["T".into()]
            } else {
                Vec::new()
            },
        });
    }
    Some(out_structs)
}

fn extract_rust_file(
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let facts = rust::scan(file, src);
    let mut locals = Vec::new();
    let mut known_crates: BTreeSet<String> = dep_map.keys().cloned().collect();

    for imp in &facts.imports {
        let head = imp
            .specifier
            .split("::")
            .next()
            .unwrap_or(&imp.specifier)
            .trim();
        if matches!(head, "std" | "core" | "alloc") {
            continue;
        }
        if matches!(head, "crate" | "self" | "super") {
            locals.push(imp.specifier.clone());
            continue;
        }
        if !head.is_empty() {
            let acc = ensure_dep(dep_map, head);
            acc.files.insert(file.to_string());
            if let Some(rest) = imp.specifier.strip_prefix(&format!("{head}::")) {
                acc.symbols.insert(rest.to_string());
            }
            known_crates.insert(head.to_string());
        }
    }
    if !locals.is_empty() {
        profile
            .local_imports
            .entry(file.to_string())
            .or_default()
            .extend(locals);
    }

    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let line_no = u32::try_from(i + 1).unwrap_or(u32::MAX);

        if let Some(rest) = trimmed
            .strip_prefix("pub struct ")
            .or_else(|| trimmed.strip_prefix("struct "))
        {
            let name = rest
                .split([' ', '{', '(', '<', ';'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let mut fields = Vec::new();
            if trimmed.contains('{') {
                let mut j = i + 1;
                while j < lines.len() && !lines[j].trim().starts_with('}') {
                    let fl = lines[j].trim().trim_end_matches(',');
                    if !fl.is_empty() && !fl.starts_with("//") && !fl.starts_with("#[") {
                        let clean = fl.strip_prefix("pub ").unwrap_or(fl);
                        if let Some((fnm, fty)) = clean.split_once(':') {
                            fields.push(ParsedField {
                                name: fnm.trim().to_string(),
                                ty: fty.trim().to_string(),
                            });
                        }
                    }
                    j += 1;
                }
            }
            if !name.is_empty() {
                profile.structs.push(ParsedStructSummary {
                    name,
                    file: file.to_string(),
                    line: line_no,
                    fields,
                    bases: Vec::new(),
                    type_params: Vec::new(),
                });
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("pub enum ")
            .or_else(|| trimmed.strip_prefix("enum "))
        {
            let name = rest
                .split([' ', '{', '<'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let mut variants = Vec::new();
            if trimmed.contains('{') {
                let mut j = i + 1;
                while j < lines.len() && !lines[j].trim().starts_with('}') {
                    let vl = lines[j].trim().trim_end_matches(',');
                    if !vl.is_empty() && !vl.starts_with("//") && !vl.starts_with("#[") {
                        if let Some(vname) = vl.split(['(', '{', '=']).next() {
                            let vn = vname.trim();
                            if !vn.is_empty() {
                                variants.push(vn.to_string());
                            }
                        }
                    }
                    j += 1;
                }
            }
            if !name.is_empty() {
                profile.enums.push(ParsedEnumSummary {
                    name,
                    file: file.to_string(),
                    line: line_no,
                    variants,
                });
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("pub const ")
            .or_else(|| trimmed.strip_prefix("const "))
        {
            if let Some((lhs, rhs)) = rest.split_once('=') {
                if let Some((nm, ty)) = lhs.split_once(':') {
                    profile.constants.push(ParsedConstantSummary {
                        name: nm.trim().to_string(),
                        ty_hint: ty.trim().to_string(),
                        value_expr: truncate_snippet(rhs.trim().trim_end_matches(';')),
                        file: file.to_string(),
                        line: line_no,
                    });
                }
            }
        }

        // Track `crate_name::fn_or_Type(...)` calls on this line.
        for cr in &known_crates {
            let pat = format!("{cr}::");
            if let Some(pos) = trimmed.find(&pat) {
                let after = &trimmed[pos + pat.len()..];
                let sym = after
                    .split(['(', ';', ' ', ',', ')'])
                    .next()
                    .unwrap_or("")
                    .trim();
                if !sym.is_empty() && trimmed.contains('(') {
                    let acc = ensure_dep(dep_map, cr);
                    acc.symbols.insert(sym.to_string());
                    acc.calls.push(ApiCallSite {
                        symbol: sym.to_string(),
                        qualifier: cr.clone(),
                        args_preview: Vec::new(),
                        file: file.to_string(),
                        line: line_no,
                        snippet: truncate_snippet(trimmed),
                    });
                }
            }
        }
        i += 1;
    }
}

fn extract_java_file(
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let facts = java::scan(src);
    let mut pkg_map: BTreeMap<String, String> = BTreeMap::new();
    for imp in &facts.imports {
        let spec = imp.specifier.trim();
        let top = spec.split('.').next().unwrap_or("");
        if matches!(top, "java" | "javax" | "jdk" | "sun") {
            let mod_key = spec.split('.').take(2).collect::<Vec<_>>().join(".");
            ensure_dep(dep_map, &mod_key).files.insert(file.to_string());
            if let Some(cls) = spec.rsplit('.').next()
                && !cls.is_empty()
                && cls != "*"
            {
                pkg_map.insert(cls.to_string(), mod_key);
            }
            continue;
        }
        let dep_key = spec.split('.').take(2).collect::<Vec<_>>().join(".");
        if !dep_key.is_empty() {
            let acc = ensure_dep(dep_map, &dep_key);
            acc.files.insert(file.to_string());
            if let Some(cls) = spec.rsplit('.').next()
                && !cls.is_empty()
                && cls != "*"
            {
                acc.symbols.insert(cls.to_string());
                pkg_map.insert(cls.to_string(), dep_key);
            }
        }
    }

    if let Some(tree) = syntax::parse(&tree_sitter_java::LANGUAGE.into(), src) {
        syntax::walk(tree.root_node(), |node| match node.kind() {
            "class_declaration" => {
                let name = node
                    .child_by_field_name("name")
                    .map_or("", |n| syntax::text(n, src).trim())
                    .to_string();
                let mut fields = Vec::new();
                if let Some(body) = node.child_by_field_name("body") {
                    for ch in syntax::named_children(body) {
                        if ch.kind() == "field_declaration" {
                            let fty = ch
                                .child_by_field_name("type")
                                .map_or("int", |t| syntax::text(t, src).trim())
                                .to_string();
                            let mods = syntax::named_children(ch)
                                .into_iter()
                                .find(|n| n.kind() == "modifiers")
                                .map_or("", |n| syntax::text(n, src));
                            for d in syntax::named_children(ch) {
                                if d.kind() == "variable_declarator" {
                                    let fname = d
                                        .child_by_field_name("name")
                                        .map_or("", |n| syntax::text(n, src).trim())
                                        .to_string();
                                    if !fname.is_empty() {
                                        if mods.contains("static") && mods.contains("final") {
                                            if let Some(val) = d.child_by_field_name("value") {
                                                profile.constants.push(ParsedConstantSummary {
                                                    name: fname.clone(),
                                                    ty_hint: fty.clone(),
                                                    value_expr: truncate_snippet(syntax::text(val, src).trim()),
                                                    file: file.to_string(),
                                                    line: syntax::line(ch),
                                                });
                                            }
                                        } else {
                                            fields.push(ParsedField {
                                                name: fname,
                                                ty: fty.clone(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !name.is_empty() {
                    profile.structs.push(ParsedStructSummary {
                        name,
                        file: file.to_string(),
                        line: syntax::line(node),
                        fields,
                        bases: Vec::new(),
                        type_params: Vec::new(),
                    });
                }
            }
            "enum_declaration" => {
                let name = node
                    .child_by_field_name("name")
                    .map_or("", |n| syntax::text(n, src).trim())
                    .to_string();
                let mut variants = Vec::new();
                if let Some(body) = node.child_by_field_name("body") {
                    for ch in syntax::named_children(body) {
                        if ch.kind() == "enum_constant"
                            && let Some(vn) = ch.child_by_field_name("name")
                        {
                            variants.push(syntax::text(vn, src).trim().to_string());
                        }
                    }
                }
                if !name.is_empty() {
                    profile.enums.push(ParsedEnumSummary {
                        name,
                        file: file.to_string(),
                        line: syntax::line(node),
                        variants,
                    });
                }
            }
            "method_invocation" => {
                let name = node
                    .child_by_field_name("name")
                    .map_or("", |n| syntax::text(n, src).trim());
                let obj = node
                    .child_by_field_name("object")
                    .map_or("", |n| syntax::text(n, src).trim());
                if let Some(dep_key) = pkg_map.get(obj).cloned() {
                    let acc = ensure_dep(dep_map, &dep_key);
                    acc.symbols.insert(name.to_string());
                    acc.calls.push(ApiCallSite {
                        symbol: name.to_string(),
                        qualifier: obj.to_string(),
                        args_preview: Vec::new(),
                        file: file.to_string(),
                        line: syntax::line(node),
                        snippet: truncate_snippet(syntax::text(node, src)),
                    });
                }
            }
            _ => {}
        });
    }
}

fn extract_go_file(
    file: &str,
    src: &str,
    dep_map: &mut BTreeMap<String, DepAcc>,
    profile: &mut RepoUsageProfile,
) {
    let facts = go::scan(src);
    let mut alias_to_pkg: BTreeMap<String, String> = BTreeMap::new();
    for imp in &facts.imports {
        let spec = imp.specifier.trim();
        if spec.is_empty() {
            continue;
        }
        let acc = ensure_dep(dep_map, spec);
        acc.files.insert(file.to_string());
        let short = spec.rsplit('/').next().unwrap_or(spec).to_string();
        if !short.is_empty() {
            alias_to_pkg.insert(short, spec.to_string());
        }
    }

    if let Some(tree) = syntax::parse(&tree_sitter_go::LANGUAGE.into(), src) {
        syntax::walk(tree.root_node(), |node| match node.kind() {
            "type_spec" => {
                let name = node
                    .child_by_field_name("name")
                    .map_or("", |n| syntax::text(n, src).trim())
                    .to_string();
                if let Some(ty) = node.child_by_field_name("type")
                    && ty.kind() == "struct_type"
                    && !name.is_empty()
                {
                    let mut fields = Vec::new();
                    if let Some(fl) = syntax::named_children(ty)
                        .into_iter()
                        .find(|n| n.kind() == "field_declaration_list")
                    {
                        for fd in syntax::named_children(fl) {
                            if fd.kind() == "field_declaration" {
                                let fty = fd
                                    .child_by_field_name("type")
                                    .map_or("int", |t| syntax::text(t, src).trim())
                                    .to_string();
                                let mut cur = fd.walk();
                                for nm in fd.children_by_field_name("name", &mut cur) {
                                    let fnm = syntax::text(nm, src).trim().to_string();
                                    if !fnm.is_empty() {
                                        fields.push(ParsedField {
                                            name: fnm,
                                            ty: fty.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    profile.structs.push(ParsedStructSummary {
                        name,
                        file: file.to_string(),
                        line: syntax::line(node),
                        fields,
                        bases: Vec::new(),
                        type_params: Vec::new(),
                    });
                }
            }
            "const_spec" => {
                let ctype = node
                    .child_by_field_name("type")
                    .map(|t| syntax::text(t, src).trim().to_string());
                let name = node
                    .child_by_field_name("name")
                    .map_or("", |n| syntax::text(n, src).trim())
                    .to_string();
                if let Some(val) = node.child_by_field_name("value")
                    && !name.is_empty()
                {
                    let vtxt = syntax::text(val, src).trim();
                    profile.constants.push(ParsedConstantSummary {
                        name,
                        ty_hint: ctype.unwrap_or_else(|| infer_c_const_type(vtxt)),
                        value_expr: truncate_snippet(vtxt),
                        file: file.to_string(),
                        line: syntax::line(node),
                    });
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function")
                    && func.kind() == "selector_expression"
                {
                    let operand = func
                        .child_by_field_name("operand")
                        .map_or("", |o| syntax::text(o, src).trim());
                    let field = func
                        .child_by_field_name("field")
                        .map_or("", |f| syntax::text(f, src).trim());
                    if let Some(pkg) = alias_to_pkg.get(operand).cloned() {
                        let acc = ensure_dep(dep_map, &pkg);
                        acc.symbols.insert(field.to_string());
                        acc.calls.push(ApiCallSite {
                            symbol: field.to_string(),
                            qualifier: operand.to_string(),
                            args_preview: Vec::new(),
                            file: file.to_string(),
                            line: syntax::line(node),
                            snippet: truncate_snippet(syntax::text(node, src)),
                        });
                    }
                }
            }
            _ => {}
        });
    }
}

fn is_c_standard_header(hdr: &str) -> bool {
    // Ignore macro-expanded `#include MACRO` tokens (all-uppercase identifiers with no `.h`).
    if !hdr.contains('.') && hdr.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        return true;
    }
    // Ignore non-Linux platform headers guarded by `#ifdef _WIN32` / `__APPLE__` / etc.
    if hdr.starts_with("CoreFoundation/")
        || hdr.starts_with("CoreServices/")
        || hdr.starts_with("Security/")
        || hdr.starts_with("mach-o/")
        || hdr.starts_with("dispatch/")
        || hdr.starts_with("floss.h")
    {
        return true;
    }
    matches!(
        hdr,
        "stdio.h"
            | "stdlib.h"
            | "string.h"
            | "strings.h"
            | "stdint.h"
            | "stdbool.h"
            | "stddef.h"
            | "stdarg.h"
            | "math.h"
            | "ctype.h"
            | "errno.h"
            | "time.h"
            | "limits.h"
            | "float.h"
            | "inttypes.h"
            | "assert.h"
            | "signal.h"
            | "unistd.h"
            | "fcntl.h"
            | "dirent.h"
            | "termios.h"
            | "poll.h"
            | "pwd.h"
            | "grp.h"
            | "locale.h"
            | "libgen.h"
            | "alloca.h"
            | "malloc.h"
            | "memory.h"
            | "setjmp.h"
            | "wchar.h"
            | "wctype.h"
            | "paths.h"
            | "syslog.h"
            | "sys/types.h"
            | "sys/stat.h"
            | "sys/time.h"
            | "sys/wait.h"
            | "sys/ioctl.h"
            | "sys/param.h"
            | "sys/select.h"
            | "sys/sendfile.h"
            | "sys/uio.h"
            | "sys/un.h"
            | "sys/utsname.h"
            | "sys/mman.h"
            | "sys/statvfs.h"
            | "sys/resource.h"
            | "pthread.h"
            | "sys/socket.h"
            | "netinet/in.h"
            | "netinet/tcp.h"
            | "arpa/inet.h"
            | "netdb.h"
            | "windows.h"
            | "winsock2.h"
            | "ws2tcpip.h"
            | "wincred.h"
            | "winnt.h"
            | "winioctl.h"
            | "winreg.h"
            | "winternl.h"
            | "afunix.h"
            | "aclapi.h"
            | "direct.h"
            | "io.h"
            | "process.h"
            | "psapi.h"
            | "sddl.h"
            | "sspi.h"
            | "tlhelp32.h"
            | "wingdi.h"
            | "ntsecapi.h"
            | "ntstatus.h"
            | "crtdbg.h"
            | "conio.h"
            | "copyfile.h"
            | "AvailabilityMacros.h"
            | "Begin.h"
            | "End.h"
    )
}

fn infer_c_header_from_symbol(sym: &str, headers: &[String]) -> Option<String> {
    if headers.is_empty() {
        return None;
    }
    let clean = sym.trim();
    if matches!(
        clean,
        "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "printf"
            | "fprintf"
            | "snprintf"
            | "strlen"
            | "strcmp"
            | "strncmp"
            | "memcpy"
            | "memset"
            | "memmove"
            | "memcmp"
            | "open"
            | "close"
            | "read"
            | "write"
            | "stat"
            | "exit"
            | "abort"
    ) {
        return None;
    }
    if clean.starts_with("deflate")
        || clean.starts_with("inflate")
        || clean.starts_with("crc32")
        || clean.starts_with("compress")
        || clean.starts_with("uncompress")
    {
        if let Some(h) = headers.iter().find(|h| h.contains("zlib")) {
            return Some(h.clone());
        }
    }
    if clean.starts_with("sqlite3_") {
        if let Some(h) = headers.iter().find(|h| h.contains("sqlite")) {
            return Some(h.clone());
        }
    }
    if clean.starts_with("EVP_") || clean.starts_with("SHA") || clean.starts_with("SSL_") {
        if let Some(h) = headers.iter().find(|h| h.contains("openssl")) {
            return Some(h.clone());
        }
    }
    if clean.starts_with("curl_") {
        if let Some(h) = headers.iter().find(|h| h.contains("curl")) {
            return Some(h.clone());
        }
    }
    if headers.len() == 1 {
        return Some(headers[0].clone());
    }
    None
}

fn is_upper_const(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn infer_py_const_type(val: &str) -> String {
    if val.starts_with('"') || val.starts_with('\'') {
        "string".into()
    } else if val == "True" || val == "False" {
        "bool".into()
    } else if val.parse::<i64>().is_ok() {
        "int".into()
    } else if val.parse::<f64>().is_ok() {
        "float".into()
    } else {
        "unknown".into()
    }
}

fn infer_c_const_type(val: &str) -> String {
    let t = val.trim();
    if t.starts_with('"') {
        "string".into()
    } else if t.starts_with("0x") || t.parse::<i64>().is_ok() {
        "int".into()
    } else if t.parse::<f64>().is_ok() {
        "float".into()
    } else {
        "unknown".into()
    }
}

fn truncate_snippet(s: &str) -> String {
    const MAX: usize = 120;
    if s.chars().count() <= MAX {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(MAX).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cluster-anything-usage-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for (rel, body) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        dir
    }

    #[test]
    fn extracts_python_aliases_call_sites_classes_and_constants() {
        let dir = temp_repo(
            "py",
            &[(
                "app.py",
                r#"
import httpx as hx
from custom_toml import parse_str

MAX_RETRIES = 3

class Config:
    host: str = "localhost"
    port: int = 8080

def run(url: str) -> str:
    data = parse_str("[pkg]\nname='x'\n")
    resp = hx.get(url, timeout=5)
    return str(resp)
"#,
            )],
        );
        let prof = extract_repo_usage(&dir, Some(Lang::Python)).unwrap();
        assert_eq!(prof.lang, Lang::Python);
        assert!(prof.constants.iter().any(|c| c.name == "MAX_RETRIES"));
        assert!(prof.structs.iter().any(|s| s.name == "Config" && s.fields.len() >= 2));
        let hx_dep = prof.deps.iter().find(|d| d.raw_dep == "httpx").unwrap();
        assert!(hx_dep.called_apis.iter().any(|c| c.symbol == "get"));
        let toml_dep = prof
            .deps
            .iter()
            .find(|d| d.raw_dep == "custom_toml")
            .unwrap();
        assert!(toml_dep.called_apis.iter().any(|c| c.symbol == "parse_str"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_c_structs_enums_defines_and_external_calls() {
        let dir = temp_repo(
            "c",
            &[(
                "store.c",
                r#"
#include <stdio.h>
#include <zlib.h>

#define MAGIC_HDR 0x7A4B

enum ObjKind { OBJ_BLOB = 1, OBJ_TREE = 2 };

struct GitEntry {
    const char *path;
    unsigned long size;
};

int compress_blob(const unsigned char *buf, int len) {
    unsigned long out_len = 0;
    return compress2(0, &out_len, buf, len, 6);
}
"#,
            )],
        );
        let prof = extract_repo_usage(&dir, Some(Lang::C)).unwrap();
        assert!(prof.constants.iter().any(|c| c.name == "MAGIC_HDR"));
        assert!(prof.enums.iter().any(|e| e.name == "ObjKind" && e.variants.len() == 2));
        assert!(prof.structs.iter().any(|s| s.name == "GitEntry"));
        let zdep = prof.deps.iter().find(|d| d.raw_dep == "zlib.h").unwrap();
        assert!(zdep.called_apis.iter().any(|c| c.symbol == "compress2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_cpp_classes_templates_and_rust_crates() {
        let cpp_dir = temp_repo(
            "cpp",
            &[(
                "engine.cpp",
                r#"
#include <vector>
#include <string>

template <typename T>
class RingBuffer {
public:
    int capacity;
    int size() const { return capacity; }
};
"#,
            )],
        );
        let cpp_prof = extract_repo_usage(&cpp_dir, Some(Lang::Cpp)).unwrap();
        assert!(cpp_prof.structs.iter().any(|s| s.name == "RingBuffer"));
        let _ = std::fs::remove_dir_all(&cpp_dir);

        let rs_dir = temp_repo(
            "rust",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"mini\"\nversion = \"0.1.0\"\n[dependencies]\nserde_json = \"1\"\n",
                ),
                (
                    "src/lib.rs",
                    r#"
use serde_json::Value;

pub enum Status { Ok, Err(String) }

pub struct Page {
    pub id: i64,
}

pub fn decode(s: &str) -> i64 {
    let _v = serde_json::from_str(s);
    1
}
"#,
                ),
            ],
        );
        let rs_prof = extract_repo_usage(&rs_dir, Some(Lang::Rust)).unwrap();
        assert!(rs_prof.structs.iter().any(|s| s.name == "Page"));
        assert!(rs_prof.enums.iter().any(|e| e.name == "Status"));
        let sj = rs_prof
            .deps
            .iter()
            .find(|d| d.raw_dep == "serde_json")
            .unwrap();
        assert!(sj.called_apis.iter().any(|c| c.symbol == "from_str"));
        let _ = std::fs::remove_dir_all(&rs_dir);
    }

    #[test]
    fn extracts_java_and_go_structs_imports_and_calls() {
        let java_dir = temp_repo(
            "java",
            &[(
                "App.java",
                r#"
import com.acme.http.Client;

public class App {
    private static final int PORT = 8080;
    private int count;

    public int run(String url) {
        return Client.fetch(url);
    }
}
"#,
            )],
        );
        let jprof = extract_repo_usage(&java_dir, Some(Lang::Java)).unwrap();
        assert!(jprof.structs.iter().any(|s| s.name == "App" && s.fields.iter().any(|f| f.name == "count")));
        assert!(jprof.constants.iter().any(|c| c.name == "PORT"));
        let jdep = jprof.deps.iter().find(|d| d.raw_dep == "com.acme").unwrap();
        assert!(jdep.called_apis.iter().any(|c| c.symbol == "fetch"));
        let _ = std::fs::remove_dir_all(&java_dir);

        let go_dir = temp_repo(
            "go",
            &[(
                "main.go",
                r#"
package main

import "github.com/acme/kv"

const MaxItems int = 64

type Store struct {
    Name string
    Size int
}

func main() {
    kv.Put("k", 1)
}
"#,
            )],
        );
        let gprof = extract_repo_usage(&go_dir, Some(Lang::Go)).unwrap();
        assert!(gprof.structs.iter().any(|s| s.name == "Store" && s.fields.len() == 2));
        assert!(gprof.constants.iter().any(|c| c.name == "MaxItems"));
        let gdep = gprof.deps.iter().find(|d| d.raw_dep == "github.com/acme/kv").unwrap();
        assert!(gdep.called_apis.iter().any(|c| c.symbol == "Put"));
        let _ = std::fs::remove_dir_all(&go_dir);
    }
}
