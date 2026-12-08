//! C++ -> Shared High-Level `CIR` Lowerer (Part 10).
//!
//! Lowers C++ classes (`model` + `impl`), constructors, RAII destructors (`impl Drop`), templates
//! (`[T]`), `std::vector` / `std::string` / `std::cout`, and free functions into Shared `CIR`.

use crate::cir::{CirFn, CirImpl, CirModule, CirOwnership, CirParam, CirStmt, CirType, map_source_type};
use crate::lang::Lang;

use super::{c as c_lower, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    // Strip template<...> lines and `std::cout << ...;` cleanly before C AST pass for free functions,
    // while mapping C++ classes, methods, and `Drop` destructors cleanly into `m.impls`.
    let sanitized = preprocess_cpp_for_c_ast(source);
    c_lower::lower_into_module(m, &sanitized);

    // Lower simple C++ class methods + constructors + destructors from syntax blocks.
    lower_cpp_methods_and_drop(m, source);
}

fn preprocess_cpp_for_c_ast(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut skip_class_depth: i32 = 0;
    for line in source.lines() {
        let t = line.trim();
        if t.starts_with("template") || t.starts_with("using namespace") || t.starts_with("namespace ")
        {
            out.push('\n');
            continue;
        }
        if (t.starts_with("class ") || t.starts_with("struct ")) && t.contains('{') && skip_class_depth == 0 {
            skip_class_depth = 1;
            out.push('\n');
            continue;
        }
        if skip_class_depth > 0 {
            skip_class_depth += t.matches('{').count() as i32;
            skip_class_depth -= t.matches('}').count() as i32;
            out.push('\n');
            continue;
        }
        if t.contains("std::cout") {
            let printed = t
                .split("<<")
                .skip(1)
                .take_while(|part| !part.trim().starts_with("std::endl"))
                .collect::<Vec<_>>()
                .join(" + ");
            let clean = printed.trim().trim_end_matches(';').trim();
            if !clean.is_empty() {
                out.push_str(&format!("printf(\"%d\\n\", {clean});\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn lower_cpp_methods_and_drop(m: &mut CirModule, source: &str) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let t = lines[i].trim();
        let class_hdr = t
            .strip_prefix("class ")
            .or_else(|| t.strip_prefix("struct "));
        if let Some(rest) = class_hdr
            && t.contains('{')
        {
            let cname = rest
                .split([' ', ':', '{', '<'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let mut depth = t.matches('{').count() as i32 - t.matches('}').count() as i32;
            let mut methods = Vec::new();
            let mut drop_methods = Vec::new();
            i += 1;
            while i < lines.len() && depth > 0 {
                let ln = lines[i].trim();
                let open = ln.matches('{').count() as i32;
                let close = ln.matches('}').count() as i32;

                if depth == 1 && ln.contains('(') && ln.contains('{') && !ln.starts_with("//") {
                    let sig_head = ln.split('{').next().unwrap_or(ln).trim();
                    let body_inline = ln
                        .split_once('{')
                        .and_then(|(_, b)| b.rsplit_once('}').map(|(inner, _)| inner.trim()))
                        .unwrap_or("");
                    if sig_head.starts_with(&format!("~{cname}(")) {
                        drop_methods.push(CirFn {
                            name: "drop".into(),
                            params: vec![CirParam {
                                name: "self".into(),
                                ty: CirType::Named(cname.clone()),
                                ownership: CirOwnership::Ref,
                                default_expr: None,
                            }],
                            return_type: CirType::Void,
                            body_lines: if body_inline.is_empty() {
                                vec!["_ := 0".into()]
                            } else {
                                vec![format!("// {body_inline}"), "_ := 0".into()]
                            },
                            ..Default::default()
                        });
                    } else if let Some((before_paren, after_paren)) = sig_head.split_once('(') {
                        let mut parts: Vec<&str> = before_paren.split_whitespace().collect();
                        if let Some(mname) = parts.pop() {
                            let rty_raw = parts.join(" ");
                            let params_raw = after_paren.split(')').next().unwrap_or("").trim();
                            let mut params = vec![CirParam {
                                name: "self".into(),
                                ty: CirType::Named(cname.clone()),
                                ownership: CirOwnership::Ref,
                                default_expr: None,
                            }];
                            for p in params_raw.split(',') {
                                let pt = p.trim();
                                if pt.is_empty() {
                                    continue;
                                }
                                if let Some((tpart, npart)) = pt.rsplit_once(' ') {
                                    params.push(CirParam {
                                        name: npart.trim_start_matches(['*', '&']).into(),
                                        ty: map_source_type(Lang::Cpp, tpart),
                                        ownership: CirOwnership::Owned,
                                        default_expr: None,
                                    });
                                }
                            }
                            let ret_expr = body_inline
                                .strip_prefix("return ")
                                .map(|s| s.trim_end_matches(';').trim().to_string());
                            let body_lines = if let Some(re) = ret_expr {
                                vec![format!("return self.{re}")]
                            } else {
                                vec!["return 0".into()]
                            };
                            if mname != cname {
                                methods.push(CirFn {
                                    name: mname.into(),
                                    params,
                                    return_type: map_source_type(Lang::Cpp, &rty_raw),
                                    body_lines,
                                    ..Default::default()
                                });
                            } else {
                                upsert_fn(
                                    m,
                                    CirFn {
                                        name: format!("new_{cname}"),
                                        params: params.into_iter().skip(1).collect(),
                                        return_type: CirType::Named(cname.clone()),
                                        stmts: vec![CirStmt::Return(Some(
                                            crate::cir::CirExpr::StructInit {
                                                name: cname.clone(),
                                                fields: vec![],
                                            },
                                        ))],
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                    }
                }
                depth += open - close;
                i += 1;
            }
            if !methods.is_empty() {
                m.impls.push(CirImpl {
                    struct_name: cname.clone(),
                    contract_name: None,
                    type_params: vec![],
                    methods,
                });
            }
            if !drop_methods.is_empty() {
                m.impls.push(CirImpl {
                    struct_name: cname,
                    contract_name: Some("Drop".into()),
                    type_params: vec![],
                    methods: drop_methods,
                });
            }
            continue;
        }
        i += 1;
    }
}
