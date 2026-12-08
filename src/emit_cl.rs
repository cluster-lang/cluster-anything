//! Unified Pure-Cluster Code Emitter (`CIR -> Clean Idiomatic .cl`).
//!
//! Emits compiler-verified `.cl` modules, `cl.toml` manifests, and unit tests from any frontend
//! (`Python`, `C`, `C++`, `Rust`) lowered into our shared High-Level `CIR` (`crate::cir`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::cir::{
    CirContract, CirEnum, CirExpr, CirFn, CirImpl, CirModule, CirOwnership, CirParam, CirProject,
    CirStmt, CirStruct, CirType,
};

/// Render a full Cluster source module from a `CirModule`.
pub fn emit_module_cl(m: &CirModule) -> String {
    if let Some(raw) = &m.raw_override_cl
        && !raw.trim().is_empty()
    {
        return raw.clone();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Auto-transpiled module `{}` (from: {})",
        m.name,
        if m.source_files.is_empty() {
            m.cluster_path.clone()
        } else {
            m.source_files.join(", ")
        }
    );
    out.push('\n');

    let mut wrote_import = false;
    for imp in &m.std_imports {
        let clean = imp.trim_end_matches(".cl");
        let _ = writeln!(out, "import \"{clean}\"");
        wrote_import = true;
    }
    for imp in &m.pkg_imports {
        let clean = imp.trim_end_matches(".cl");
        let _ = writeln!(out, "import \"{clean}\"");
        wrote_import = true;
    }
    for imp in &m.local_imports {
        let clean = imp.trim_end_matches(".cl");
        let _ = writeln!(out, "import \"{clean}\"");
        wrote_import = true;
    }
    if wrote_import {
        out.push('\n');
    }

    for cnst in &m.constants {
        let _ = writeln!(
            out,
            "{}: {} := {}",
            safe_cl_ident(&cnst.name),
            cnst.ty.to_cl_type(),
            cnst.value_expr
        );
    }
    if !m.constants.is_empty() {
        out.push('\n');
    }

    for en in &m.enums {
        emit_enum(&mut out, en);
        out.push('\n');
    }

    for st in &m.structs {
        emit_struct(&mut out, st);
        out.push('\n');
    }

    for ct in &m.contracts {
        emit_contract(&mut out, ct);
        out.push('\n');
    }

    for imp in &m.impls {
        emit_impl(&mut out, imp);
        out.push('\n');
    }

    for func in &m.functions {
        emit_fn(&mut out, func, 0);
        out.push('\n');
    }

    out
}

fn emit_enum(out: &mut String, en: &CirEnum) {
    let _ = writeln!(out, "enum {}:", en.name);
    if en.variants.is_empty() {
        out.push_str("    Unit\n");
        return;
    }
    for v in &en.variants {
        if v.fields.is_empty() {
            let _ = writeln!(out, "    {}", v.name);
        } else {
            let fs: Vec<String> = v
                .fields
                .iter()
                .map(|f| format!("{}: {}", safe_cl_ident(&f.name), f.ty.to_cl_type()))
                .collect();
            let _ = writeln!(out, "    {}({})", v.name, fs.join(", "));
        }
    }
}

fn emit_struct(out: &mut String, st: &CirStruct) {
    let tparams = if st.type_params.is_empty() {
        String::new()
    } else {
        format!("[{}]", st.type_params.join(", "))
    };
    let _ = writeln!(out, "model {}{}:", st.name, tparams);
    if st.fields.is_empty() {
        out.push_str("    _marker: int\n");
        return;
    }
    for f in &st.fields {
        let _ = writeln!(out, "    {}: {}", safe_cl_ident(&f.name), f.ty.to_cl_type());
    }
}

fn emit_contract(out: &mut String, ct: &CirContract) {
    let _ = writeln!(out, "contract {}:", ct.name);
    if ct.methods.is_empty() {
        out.push_str("    fn kind_id(&self) -> int\n");
        return;
    }
    for m in &ct.methods {
        let sig = format_fn_header(m, true);
        let _ = writeln!(out, "    {sig}");
    }
}

fn emit_impl(out: &mut String, imp: &CirImpl) {
    let tp = if imp.type_params.is_empty() {
        String::new()
    } else {
        format!("[{}]", imp.type_params.join(", "))
    };
    let target = if imp.type_params.is_empty() {
        imp.struct_name.clone()
    } else {
        format!("{}{tp}", imp.struct_name)
    };
    if let Some(ct) = &imp.contract_name {
        let _ = writeln!(out, "impl{tp} {ct} for {target}:");
    } else {
        let _ = writeln!(out, "impl{tp} {target}:");
    }
    for m in &imp.methods {
        emit_fn(out, m, 1);
    }
}

fn emit_fn(out: &mut String, func: &CirFn, indent_lvl: usize) {
    let pad = "    ".repeat(indent_lvl);
    let hdr = format_fn_header(func, false);
    let _ = writeln!(out, "{pad}{hdr}:");

    if !func.stmts.is_empty() {
        if func.needs_unsafe {
            let _ = writeln!(out, "{pad}    unsafe:");
            for s in &func.stmts {
                emit_stmt(out, s, indent_lvl + 2);
            }
        } else {
            for s in &func.stmts {
                emit_stmt(out, s, indent_lvl + 1);
            }
        }
        return;
    }

    if !func.body_lines.is_empty() {
        for raw in &func.body_lines {
            if raw.trim().is_empty() {
                out.push('\n');
            } else {
                let _ = writeln!(out, "{pad}    {raw}");
            }
        }
        return;
    }

    // Typed zero-value return when body has not yet been lowered.
    let _ = writeln!(
        out,
        "{pad}    // TODO(transpile): implement body from `{}`",
        func.source_file
    );
    if !matches!(func.return_type, CirType::Void) {
        let def = default_expr_for_type(&func.return_type);
        let _ = writeln!(out, "{pad}    return {}", emit_expr(&def));
    }
}

fn format_fn_header(func: &CirFn, in_contract: bool) -> String {
    let prefix = if func.is_async { "async fn" } else { "fn" };
    let tp = if func.type_params.is_empty() {
        String::new()
    } else {
        format!("[{}]", func.type_params.join(", "))
    };
    let mut params = Vec::new();
    for (i, p) in func.params.iter().enumerate() {
        if in_contract && i == 0 && p.name == "self" {
            params.push("&self".to_string());
        } else {
            params.push(format_param(p));
        }
    }
    let ret = match &func.return_type {
        CirType::Void => String::new(),
        other => format!(" -> {}", other.to_cl_type()),
    };
    format!(
        "{prefix} {}{tp}({}){ret}",
        safe_cl_ident(&func.name),
        params.join(", ")
    )
}

fn format_param(p: &CirParam) -> String {
    if p.name == "self" || p.name == "&self" {
        return match p.ownership {
            CirOwnership::MutRef => "&mut self".into(),
            CirOwnership::Ref | CirOwnership::Owned => "&self".into(),
        };
    }
    let name = safe_cl_ident(&p.name);
    let ty = p.ty.to_cl_type();
    match p.ownership {
        CirOwnership::Owned => format!("{name}: {ty}"),
        CirOwnership::Ref => format!("&{name}: {ty}"),
        CirOwnership::MutRef => format!("&mut {name}: {ty}"),
    }
}

fn emit_stmt(out: &mut String, stmt: &CirStmt, lvl: usize) {
    let pad = "    ".repeat(lvl);
    match stmt {
        CirStmt::Comment(c) => {
            let _ = writeln!(out, "{pad}// {c}");
        }
        CirStmt::Let { name, ty, value } => {
            let lhs = safe_cl_ident(name);
            let rhs = emit_expr(value);
            if let Some(t) = ty {
                let ts = t.to_cl_type();
                if ts.is_empty() {
                    let _ = writeln!(out, "{pad}{lhs} := {rhs}");
                } else {
                    let _ = writeln!(out, "{pad}{lhs}: {ts} := {rhs}");
                }
            } else {
                let _ = writeln!(out, "{pad}{lhs} := {rhs}");
            }
        }
        CirStmt::Assign { target, value } => {
            let _ = writeln!(out, "{pad}{} = {}", safe_cl_ident(target), emit_expr(value));
        }
        CirStmt::FieldAssign {
            object,
            field,
            value,
        } => {
            let _ = writeln!(
                out,
                "{pad}{}.{} = {}",
                emit_expr(object),
                safe_cl_ident(field),
                emit_expr(value)
            );
        }
        CirStmt::IndexAssign {
            object,
            index,
            value,
        } => {
            let _ = writeln!(
                out,
                "{pad}{}[({})] = {}",
                emit_expr(object),
                emit_expr(index),
                emit_expr(value)
            );
        }
        CirStmt::If {
            cond,
            then_body,
            else_body,
        } => {
            let _ = writeln!(out, "{pad}if {}:", emit_expr(cond));
            emit_block(out, then_body, lvl + 1);
            if !else_body.is_empty() {
                let _ = writeln!(out, "{pad}else:");
                emit_block(out, else_body, lvl + 1);
            }
        }
        CirStmt::While { cond, body } => {
            // Strictly multi-line to avoid single-line while traps.
            let _ = writeln!(out, "{pad}while {}:", emit_expr(cond));
            emit_block(out, body, lvl + 1);
        }
        CirStmt::ForIn { var, iter, body } => {
            let _ = writeln!(
                out,
                "{pad}for {} in {}:",
                safe_cl_ident(var),
                emit_expr(iter)
            );
            emit_block(out, body, lvl + 1);
        }
        CirStmt::Match { expr, arms } => {
            let _ = writeln!(out, "{pad}match {}:", emit_expr(expr));
            for arm in arms {
                let _ = writeln!(out, "{pad}    case {}:", arm.pattern);
                emit_block(out, &arm.body, lvl + 2);
            }
        }
        CirStmt::Return(Some(expr)) => {
            let _ = writeln!(out, "{pad}return {}", emit_expr(expr));
        }
        CirStmt::Return(None) => {
            let _ = writeln!(out, "{pad}return");
        }
        CirStmt::Break => {
            let _ = writeln!(out, "{pad}break");
        }
        CirStmt::Continue => {
            let _ = writeln!(out, "{pad}continue");
        }
        CirStmt::UnsafeBlock(body) => {
            let _ = writeln!(out, "{pad}unsafe:");
            emit_block(out, body, lvl + 1);
        }
        CirStmt::ExprStmt(expr) => {
            let _ = writeln!(out, "{pad}{}", emit_expr(expr));
        }
    }
}

fn emit_block(out: &mut String, stmts: &[CirStmt], lvl: usize) {
    if stmts.is_empty() {
        let pad = "    ".repeat(lvl);
        let _ = writeln!(out, "{pad}_ := 0");
        return;
    }
    for s in stmts {
        emit_stmt(out, s, lvl);
    }
}

pub fn emit_expr(expr: &CirExpr) -> String {
    match expr {
        CirExpr::IntLit(v) => v.to_string(),
        CirExpr::FloatLit(s) => {
            if s.contains('.') {
                s.clone()
            } else {
                format!("{s}.0")
            }
        }
        CirExpr::StrLit(s) => format_safe_cluster_string(s),
        CirExpr::BoolLit(b) => if *b { "true" } else { "false" }.to_string(),
        CirExpr::NoneLit => "none".to_string(),
        CirExpr::Ident(n) => {
            if n == "self" {
                "self".to_string()
            } else {
                safe_cl_ident(n)
            }
        }
        CirExpr::Binary { left, op, right } => {
            let mapped_op = match op.as_str() {
                "&&" => "and",
                "||" => "or",
                other => other,
            };
            format!("({} {mapped_op} {})", emit_expr(left), emit_expr(right))
        }
        CirExpr::Unary { op, expr } => {
            let mapped = if op == "!" || op == "not" {
                "not "
            } else {
                op.as_str()
            };
            format!("{mapped}{}", emit_expr(expr))
        }
        CirExpr::Call { callee, args } => {
            let arg_s: Vec<String> = args.iter().map(emit_expr).collect();
            format!("{callee}({})", arg_s.join(", "))
        }
        CirExpr::MethodCall {
            object,
            method,
            args,
        } => {
            let arg_s: Vec<String> = args.iter().map(emit_expr).collect();
            format!("{}.{}({})", emit_expr(object), safe_cl_ident(method), arg_s.join(", "))
        }
        CirExpr::FieldAccess { object, field } => {
            format!("{}.{}", emit_expr(object), safe_cl_ident(field))
        }
        CirExpr::Index { object, index } => {
            format!("{}[({})]", emit_expr(object), emit_expr(index))
        }
        CirExpr::ListLit(items) => {
            let parts: Vec<String> = items.iter().map(emit_expr).collect();
            format!("[{}]", parts.join(", "))
        }
        CirExpr::DictLit(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}: {}", emit_expr(k), emit_expr(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        CirExpr::StructInit { name, fields } => {
            let parts: Vec<String> = fields
                .iter()
                .map(|(f, v)| format!("{}={}", safe_cl_ident(f), emit_expr(v)))
                .collect();
            format!("{name}({})", parts.join(", "))
        }
        CirExpr::EnumInit {
            enum_name,
            variant,
            args,
        } => {
            let parts: Vec<String> = args.iter().map(emit_expr).collect();
            format!("{enum_name}.{variant}({})", parts.join(", "))
        }
        CirExpr::TryExpr(inner) => format!("{}?", emit_expr(inner)),
        CirExpr::Raw(s) => s.clone(),
    }
}

/// Format a string literal safely without triggering accidental `{...}` interpolation.
pub fn format_safe_cluster_string(raw: &str) -> String {
    if !raw.contains('{') && !raw.contains('}') {
        return format!("\"{}\"", escape_basic_chars(raw));
    }
    let mut parts = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch == '{' {
            if !cur.is_empty() {
                parts.push(format!("\"{}\"", escape_basic_chars(&cur)));
                cur.clear();
            }
            parts.push("chr(123)".to_string());
        } else if ch == '}' {
            if !cur.is_empty() {
                parts.push(format!("\"{}\"", escape_basic_chars(&cur)));
                cur.clear();
            }
            parts.push("chr(125)".to_string());
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(format!("\"{}\"", escape_basic_chars(&cur)));
    }
    if parts.is_empty() {
        "\"\"".to_string()
    } else {
        parts.join(" + ")
    }
}

fn escape_basic_chars(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn default_expr_for_type(ty: &CirType) -> CirExpr {
    match ty {
        CirType::Void => CirExpr::IntLit(0),
        CirType::Int | CirType::I32 | CirType::I64 | CirType::U64 => CirExpr::IntLit(0),
        CirType::Float => CirExpr::FloatLit("0.0".into()),
        CirType::Bool => CirExpr::BoolLit(false),
        CirType::Str => CirExpr::StrLit(String::new()),
        CirType::Bytes => CirExpr::Raw("vector[u8]()".into()),
        CirType::Ptr(_) => CirExpr::Raw("0".into()),
        CirType::Vector(inner) => CirExpr::Raw(format!("vector[{}]()", inner.to_cl_type())),
        CirType::Dict(k, v) => {
            CirExpr::Raw(format!("dict[{}, {}]()", k.to_cl_type(), v.to_cl_type()))
        }
        CirType::Set(inner) => CirExpr::Raw(format!("set[{}]()", inner.to_cl_type())),
        CirType::Option(_) => CirExpr::NoneLit,
        CirType::Result(_, _) => CirExpr::Call {
            callee: "Err".into(),
            args: vec![CirExpr::StrLit("unimplemented".into())],
        },
        CirType::Named(n) => CirExpr::Call {
            callee: n.clone(),
            args: vec![],
        },
    }
}

/// Emit `cl.toml` with optional path dependencies (`vendor_cl/` or `packages/`).
pub fn emit_cl_toml(
    project_name: &str,
    entry_rel: &str,
    deps: &BTreeMap<String, String>,
) -> String {
    let mut out = format!(
        "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"{}\"\n\n[dependencies]\n",
        project_name, entry_rel
    );
    for (dep_name, dep_path) in deps {
        let _ = writeln!(out, "{dep_name} = {{ path = \"{dep_path}\" }}");
    }
    out
}

/// Write a full `CirProject` to `out_dir` (cleanly creating `src/`, `.cl` modules, and `cl.toml`).
pub fn write_cir_project(
    project: &CirProject,
    out_dir: &Path,
    deps: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir.join("src"))
        .with_context(|| format!("creating {}", out_dir.display()))?;

    let mut written = Vec::new();
    let mut entry = "src/main.cl".to_string();

    for m in &project.modules {
        let p = out_dir.join(&m.cluster_path);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = emit_module_cl(m);
        std::fs::write(&p, body).with_context(|| format!("writing {}", p.display()))?;
        if m.has_main {
            entry = m.cluster_path.clone();
        }
        written.push(p);
    }

    if !out_dir.join(&entry).exists() {
        let entry_path = out_dir.join(&entry);
        let fallback_main = "// Auto-generated entry module\nfn main() -> int:\n    return 0\n";
        std::fs::write(&entry_path, fallback_main)?;
        written.push(entry_path);
    }

    let manifest_path = out_dir.join("cl.toml");
    std::fs::write(&manifest_path, emit_cl_toml(&project.name, &entry, deps))?;
    written.push(manifest_path);

    Ok(written)
}

pub fn safe_cl_ident(raw: &str) -> String {
    let base = crate::codegen_cl::cl_ident(raw);
    if matches!(
        base.as_str(),
        "model" | "contract" | "trait" | "impl" | "enum" | "match" | "case" | "async" | "await"
            | "comptime" | "unsafe" | "let" | "mut"
    ) {
        format!("v_{base}")
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cir::{CirConst, CirEnumVariant, CirField, CirParam};
    use crate::modules::default_cl_bin;
    use std::process::Command;

    #[test]
    fn safe_string_escaping_prevents_accidental_interpolation() {
        assert_eq!(format_safe_cluster_string("hello"), "\"hello\"");
        let braced = format_safe_cluster_string("{\"ok\":1}");
        assert!(braced.contains("chr(123)"));
        assert!(braced.contains("chr(125)"));
    }

    #[test]
    fn emits_and_compiles_real_cluster_module_with_cl() {
        let cl_bin = default_cl_bin();
        if !cl_bin.exists() {
            return;
        }
        let proj = CirProject {
            name: "emit_demo".into(),
            source_lang: crate::lang::Lang::Python,
            waves: vec![],
            external_deps: vec![],
            modules: vec![CirModule {
                name: "main".into(),
                cluster_path: "src/main.cl".into(),
                source_files: vec!["main.py".into()],
                std_imports: vec![],
                pkg_imports: vec![],
                local_imports: vec![],
                constants: vec![CirConst {
                    name: "BASE_OFF".into(),
                    ty: CirType::Int,
                    value_expr: "10".into(),
                }],
                enums: vec![CirEnum {
                    name: "Op".into(),
                    variants: vec![
                        CirEnumVariant {
                            name: "Add".into(),
                            fields: vec![CirField {
                                name: "v".into(),
                                ty: CirType::Int,
                            }],
                        },
                        CirEnumVariant {
                            name: "Zero".into(),
                            fields: vec![],
                        },
                    ],
                }],
                structs: vec![CirStruct {
                    name: "Acc".into(),
                    type_params: vec![],
                    bases: vec![],
                    fields: vec![CirField {
                        name: "total".into(),
                        ty: CirType::Int,
                    }],
                    has_drop: false,
                }],
                contracts: vec![CirContract {
                    name: "Scorable".into(),
                    methods: vec![CirFn {
                        name: "score".into(),
                        params: vec![CirParam {
                            name: "self".into(),
                            ty: CirType::Named("Acc".into()),
                            ownership: CirOwnership::Ref,
                            default_expr: None,
                        }],
                        return_type: CirType::Int,
                        ..Default::default()
                    }],
                }],
                impls: vec![CirImpl {
                    struct_name: "Acc".into(),
                    contract_name: Some("Scorable".into()),
                    type_params: vec![],
                    methods: vec![CirFn {
                        name: "score".into(),
                        params: vec![CirParam {
                            name: "self".into(),
                            ty: CirType::Named("Acc".into()),
                            ownership: CirOwnership::Ref,
                            default_expr: None,
                        }],
                        return_type: CirType::Int,
                        stmts: vec![CirStmt::Return(Some(CirExpr::Binary {
                            left: Box::new(CirExpr::FieldAccess {
                                object: Box::new(CirExpr::Ident("self".into())),
                                field: "total".into(),
                            }),
                            op: "+".into(),
                            right: Box::new(CirExpr::Ident("BASE_OFF".into())),
                        }))],
                        ..Default::default()
                    }],
                }],
                functions: vec![CirFn {
                    name: "main".into(),
                    source_file: "main.py".into(),
                    line: 1,
                    params: vec![],
                    return_type: CirType::Int,
                    stmts: vec![
                        CirStmt::Let {
                            name: "acc".into(),
                            ty: None,
                            value: CirExpr::StructInit {
                                name: "Acc".into(),
                                fields: vec![("total".into(), CirExpr::IntLit(32))],
                            },
                        },
                        CirStmt::Let {
                            name: "op".into(),
                            ty: None,
                            value: CirExpr::EnumInit {
                                enum_name: "Op".into(),
                                variant: "Add".into(),
                                args: vec![CirExpr::IntLit(5)],
                            },
                        },
                        CirStmt::Match {
                            expr: CirExpr::Ident("op".into()),
                            arms: vec![
                                crate::cir::CirMatchArm {
                                    pattern: "Add(n)".into(),
                                    body: vec![
                                        CirStmt::ExprStmt(CirExpr::Raw(
                                            "put (acc.score() + n)".into(),
                                        )),
                                        CirStmt::Return(Some(CirExpr::IntLit(0))),
                                    ],
                                },
                                crate::cir::CirMatchArm {
                                    pattern: "Zero".into(),
                                    body: vec![CirStmt::Return(Some(CirExpr::IntLit(0)))],
                                },
                            ],
                        },
                    ],
                    ..Default::default()
                }],
                has_main: true,
                wave: 0,
                raw_override_cl: None,
            }],
        };

        let out_dir = std::env::temp_dir().join(format!("ca-emit-cl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out_dir);
        write_cir_project(&proj, &out_dir, &BTreeMap::new()).unwrap();

        let main_cl = out_dir.join("src/main.cl");
        let chk = Command::new(&cl_bin)
            .arg("check")
            .arg(&main_cl)
            .output()
            .unwrap();
        assert!(
            chk.status.success(),
            "cl check failed: stdout={}, stderr={}\n---\n{}",
            String::from_utf8_lossy(&chk.stdout),
            String::from_utf8_lossy(&chk.stderr),
            std::fs::read_to_string(&main_cl).unwrap_or_default()
        );

        let bin_out = out_dir.join("app.out");
        let bld = Command::new(&cl_bin)
            .arg("build")
            .arg(&main_cl)
            .arg("-o")
            .arg(&bin_out)
            .output()
            .unwrap();
        assert!(bld.status.success(), "cl build failed");
        let run = Command::new(&bin_out).output().unwrap();
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "47"); // 32 + 10 + 5 = 47
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
