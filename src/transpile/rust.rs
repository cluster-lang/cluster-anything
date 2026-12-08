//! Rust -> Shared High-Level `CIR` Lowerer (Part 11).

use std::collections::BTreeSet;

use crate::cir::{
    CirContract, CirExpr, CirFn, CirImpl, CirMatchArm, CirModule, CirOwnership, CirParam, CirStmt,
    CirType, map_source_type,
};
use crate::lang::Lang;

use super::{emit_var_assign, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let t = lines[i].trim();
        let line_no = u32::try_from(i + 1).unwrap_or(u32::MAX);

        if let Some(rest) = t
            .strip_prefix("pub trait ")
            .or_else(|| t.strip_prefix("trait "))
        {
            let cname = rest
                .split([' ', '{', ':'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let (block_lines, next_i) = collect_brace_block(&lines, i);
            let mut methods = Vec::new();
            for bl in &block_lines {
                let btrimmed = bl.trim();
                if btrimmed.starts_with("fn ")
                    && let Some(sig) = parse_rust_fn_sig(btrimmed.trim_end_matches(';'), line_no)
                {
                    methods.push(sig);
                }
            }
            if !cname.is_empty() {
                m.contracts.push(CirContract {
                    name: cname,
                    methods,
                });
            }
            i = next_i;
            continue;
        }

        if let Some(rest) = t.strip_prefix("impl ") {
            let head = rest.split('{').next().unwrap_or(rest).trim();
            let (contract_name, struct_name) = if let Some((tr, ty)) = head.split_once(" for ") {
                (Some(tr.trim().to_string()), ty.trim().to_string())
            } else {
                (None, head.to_string())
            };
            let (block_lines, next_i) = collect_brace_block(&lines, i);
            let mut methods = Vec::new();
            let mut j = 0usize;
            while j < block_lines.len() {
                let lt = block_lines[j].trim();
                if lt.starts_with("pub fn ") || lt.starts_with("fn ") {
                    let (fn_body, nj) = collect_brace_block_owned(&block_lines, j);
                    if let Some(mut sig) = parse_rust_fn_sig(lt, line_no) {
                        let mut defs: BTreeSet<String> =
                            sig.params.iter().map(|p| p.name.clone()).collect();
                        sig.stmts = lower_rust_stmts(&fn_body, &mut defs, sig.return_type != CirType::Void);
                        methods.push(sig);
                    }
                    j = nj;
                    continue;
                }
                j += 1;
            }
            if !struct_name.is_empty() && !methods.is_empty() {
                m.impls.push(CirImpl {
                    struct_name,
                    contract_name,
                    type_params: vec![],
                    methods,
                });
            }
            i = next_i;
            continue;
        }

        if t.starts_with("pub fn ")
            || t.starts_with("fn ")
            || t.starts_with("pub async fn ")
            || t.starts_with("async fn ")
        {
            let (body_lines, next_i) = collect_brace_block(&lines, i);
            if let Some(mut cf) = parse_rust_fn_sig(t, line_no) {
                let mut defs: BTreeSet<String> =
                    cf.params.iter().map(|p| p.name.clone()).collect();
                let mut stmts = lower_rust_stmts(&body_lines, &mut defs, cf.return_type != CirType::Void);
                if cf.name == "main" {
                    cf.return_type = CirType::Int;
                    stmts.push(CirStmt::Return(Some(CirExpr::IntLit(0))));
                }
                cf.stmts = stmts;
                upsert_fn(m, cf);
            }
            i = next_i;
            continue;
        }
        i += 1;
    }
}

fn collect_brace_block(lines: &[&str], start: usize) -> (Vec<String>, usize) {
    let mut depth = 0i32;
    let mut body = Vec::new();
    let mut i = start;
    let mut entered = false;
    while i < lines.len() {
        let ln = lines[i];
        let opens = ln.matches('{').count() as i32;
        let closes = ln.matches('}').count() as i32;
        if entered && depth > 0 {
            let trimmed = ln.trim();
            if !(depth == 1 && trimmed == "}") {
                body.push(trimmed.to_string());
            }
        }
        if opens > 0 {
            entered = true;
        }
        depth += opens - closes;
        i += 1;
        if entered && depth <= 0 {
            break;
        }
        if !entered && ln.trim().ends_with(';') {
            break;
        }
    }
    (body, i)
}

fn collect_brace_block_owned(lines: &[String], start: usize) -> (Vec<String>, usize) {
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    collect_brace_block(&refs, start)
}

fn parse_rust_fn_sig(header: &str, line: u32) -> Option<CirFn> {
    let mut s = header.trim();
    s = s.strip_prefix("pub ").unwrap_or(s).trim();
    let is_async = s.starts_with("async ");
    if is_async {
        s = s.strip_prefix("async ").unwrap_or(s).trim();
    }
    s = s.strip_prefix("fn ")?.trim();
    let (name_tp, rest) = s.split_once('(')?;
    let name = name_tp.split('<').next().unwrap_or(name_tp).trim().to_string();
    let (params_str, tail) = rest.split_once(')')?;

    let mut params = Vec::new();
    for p in params_str.split(',') {
        let pt = p.trim();
        if pt.is_empty() {
            continue;
        }
        if pt == "&self" || pt == "self" {
            params.push(CirParam {
                name: "self".into(),
                ty: CirType::Int,
                ownership: CirOwnership::Ref,
                default_expr: None,
            });
            continue;
        }
        if pt == "&mut self" || pt == "mut self" {
            params.push(CirParam {
                name: "self".into(),
                ty: CirType::Int,
                ownership: CirOwnership::MutRef,
                default_expr: None,
            });
            continue;
        }
        if let Some((nm, ty_raw)) = pt.split_once(':') {
            let clean_nm = nm.trim().strip_prefix("mut ").unwrap_or(nm.trim());
            let own = if ty_raw.trim().starts_with("&mut ") {
                CirOwnership::MutRef
            } else if ty_raw.trim().starts_with('&') && !ty_raw.trim().starts_with("&str") {
                CirOwnership::Ref
            } else {
                CirOwnership::Owned
            };
            params.push(CirParam {
                name: clean_nm.to_string(),
                ty: map_source_type(Lang::Rust, ty_raw),
                ownership: own,
                default_expr: None,
            });
        }
    }

    let ret_part = tail.split('{').next().unwrap_or("").trim();
    let return_type = if let Some(r) = ret_part.strip_prefix("->") {
        map_source_type(Lang::Rust, r)
    } else {
        CirType::Void
    };

    Some(CirFn {
        name,
        source_file: String::new(),
        line,
        params,
        return_type,
        is_async,
        ..Default::default()
    })
}

fn lower_rust_stmts(
    lines: &[String],
    defined: &mut BTreeSet<String>,
    has_return: bool,
) -> Vec<CirStmt> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let total = lines.len();

    while i < total {
        let t = lines[i].trim();
        if t.is_empty() || t.starts_with("//") {
            i += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix("let ") {
            let r = rest.strip_prefix("mut ").unwrap_or(rest).trim();
            if let Some((lhs, rhs)) = r.split_once('=') {
                let (name, ty) = if let Some((n, ty_s)) = lhs.split_once(':') {
                    (n.trim().to_string(), Some(map_source_type(Lang::Rust, ty_s)))
                } else {
                    (lhs.trim().to_string(), None)
                };
                let expr = parse_simple_rs_expr(rhs.trim().trim_end_matches(';'));
                out.push(emit_var_assign(defined, name, ty, expr));
            }
            i += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix("return ") {
            let expr = parse_simple_rs_expr(rest.trim_end_matches(';').trim());
            out.push(CirStmt::Return(Some(expr)));
            i += 1;
            continue;
        }
        if t.starts_with("println!(") || t.starts_with("eprintln!(") {
            if let Some(arg) = t
                .split_once('(')
                .and_then(|(_, b)| b.rsplit_once(')').map(|(inner, _)| inner))
            {
                let clean = arg.trim();
                if let Some((_fmt, val)) = clean.split_once(',') {
                    out.push(CirStmt::ExprStmt(CirExpr::Raw(format!(
                        "put {}",
                        val.trim()
                    ))));
                } else {
                    out.push(CirStmt::ExprStmt(CirExpr::Raw(format!("print({clean})"))));
                }
            }
            i += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix("if ")
            && t.contains('{')
        {
            let cond_s = rest.split('{').next().unwrap_or("").trim();
            let (then_lines, mut next_i) = collect_brace_block_owned(lines, i);
            let then_body = lower_rust_stmts(&then_lines, defined, false);
            let mut else_body = Vec::new();
            if next_i < lines.len() && lines[next_i].trim().starts_with("else") {
                let (elines, after_else) = collect_brace_block_owned(lines, next_i);
                else_body = lower_rust_stmts(&elines, defined, false);
                next_i = after_else;
            }
            out.push(CirStmt::If {
                cond: parse_simple_rs_expr(cond_s),
                then_body,
                else_body,
            });
            i = next_i;
            continue;
        }
        if let Some(rest) = t.strip_prefix("for ")
            && let Some((var_s, iter_rest)) = rest.split_once(" in ")
            && t.contains('{')
        {
            let var = var_s.trim().to_string();
            let iter_s = iter_rest.split('{').next().unwrap_or("").trim();
            let (flines, next_i) = collect_brace_block_owned(lines, i);
            let mut fdefs = defined.clone();
            fdefs.insert(var.clone());
            let mut body = lower_rust_stmts(&flines, &mut fdefs, false);
            if let Some((lo_s, hi_s)) = iter_s.split_once("..") {
                let lo = parse_simple_rs_expr(lo_s.trim());
                let hi = parse_simple_rs_expr(hi_s.trim().trim_start_matches('='));
                out.push(emit_var_assign(defined, var.clone(), Some(CirType::Int), lo));
                body.push(CirStmt::Assign {
                    target: var.clone(),
                    value: CirExpr::Binary {
                        left: Box::new(CirExpr::Ident(var.clone())),
                        op: "+".into(),
                        right: Box::new(CirExpr::IntLit(1)),
                    },
                });
                let cmp_op = if iter_s.contains("..=") { "<=" } else { "<" };
                out.push(CirStmt::While {
                    cond: CirExpr::Binary {
                        left: Box::new(CirExpr::Ident(var)),
                        op: cmp_op.into(),
                        right: Box::new(hi),
                    },
                    body,
                });
            } else {
                out.push(CirStmt::ForIn {
                    var,
                    iter: parse_simple_rs_expr(iter_s),
                    body,
                });
            }
            i = next_i;
            continue;
        }
        if let Some(rest) = t.strip_prefix("match ")
            && t.contains('{')
        {
            let expr_s = rest.split('{').next().unwrap_or("").trim();
            let (mlines, next_i) = collect_brace_block_owned(lines, i);
            let mut arms = Vec::new();
            for ml in &mlines {
                let mt = ml.trim().trim_end_matches(',');
                if let Some((pat, arm_body)) = mt.split_once("=>") {
                    let body_t = arm_body.trim().trim_matches(['{', '}']).trim();
                    arms.push(CirMatchArm {
                        pattern: pat.trim().to_string(),
                        body: vec![if has_return {
                            CirStmt::Return(Some(parse_simple_rs_expr(body_t)))
                        } else {
                            CirStmt::ExprStmt(parse_simple_rs_expr(body_t))
                        }],
                    });
                }
            }
            if !arms.is_empty() {
                out.push(CirStmt::Match {
                    expr: parse_simple_rs_expr(expr_s),
                    arms,
                });
            }
            i = next_i;
            continue;
        }
        if let Some(rest) = t.strip_prefix("while ")
            && t.contains('{')
        {
            let cond_s = rest.split('{').next().unwrap_or("").trim();
            let (wlines, next_i) = collect_brace_block_owned(lines, i);
            let body = lower_rust_stmts(&wlines, defined, false);
            out.push(CirStmt::While {
                cond: parse_simple_rs_expr(cond_s),
                body,
            });
            i = next_i;
            continue;
        }
        if t == "break;" {
            out.push(CirStmt::Break);
            i += 1;
            continue;
        }
        if t == "continue;" {
            out.push(CirStmt::Continue);
            i += 1;
            continue;
        }
        if !t.ends_with(';') && !t.contains('=') && i + 1 == total && has_return {
            out.push(CirStmt::Return(Some(parse_simple_rs_expr(t))));
            i += 1;
            continue;
        }
        if let Some((lhs, rhs)) = t.split_once('=')
            && !lhs.ends_with(['!', '<', '>', '='])
            && !rhs.starts_with('=')
        {
            let rhs_clean = rhs.trim().trim_end_matches(';').trim();
            if let Some((target, op)) = lhs.trim().strip_suffix('+').map(|x| (x, "+"))
                .or_else(|| lhs.trim().strip_suffix('-').map(|x| (x, "-")))
                .or_else(|| lhs.trim().strip_suffix('*').map(|x| (x, "*")))
                .or_else(|| lhs.trim().strip_suffix('/').map(|x| (x, "/")))
                .or_else(|| lhs.trim().strip_suffix('%').map(|x| (x, "%")))
                .or_else(|| lhs.trim().strip_suffix('&').map(|x| (x, "&")))
                .or_else(|| lhs.trim().strip_suffix('|').map(|x| (x, "|")))
                .or_else(|| lhs.trim().strip_suffix('^').map(|x| (x, "^")))
            {
                let nm = target.trim().to_string();
                out.push(CirStmt::Assign {
                    target: nm.clone(),
                    value: CirExpr::Binary {
                        left: Box::new(CirExpr::Ident(nm)),
                        op: op.into(),
                        right: Box::new(parse_simple_rs_expr(rhs_clean)),
                    },
                });
            } else {
                out.push(emit_var_assign(
                    defined,
                    lhs.trim().to_string(),
                    None,
                    parse_simple_rs_expr(rhs_clean),
                ));
            }
            i += 1;
            continue;
        }
        let stmt_clean = t.trim_end_matches(';').trim();
        out.push(CirStmt::ExprStmt(parse_simple_rs_expr(stmt_clean)));
        i += 1;
    }
    out
}

fn parse_simple_rs_expr(raw: &str) -> CirExpr {
    let t = raw.trim();
    if let Ok(i) = t.parse::<i64>() {
        return CirExpr::IntLit(i);
    }
    if t == "true" {
        return CirExpr::BoolLit(true);
    }
    if t == "false" {
        return CirExpr::BoolLit(false);
    }
    if t.starts_with("vec![") && t.ends_with(']') {
        let inner = &t[5..t.len() - 1];
        return CirExpr::Raw(format!("[{inner}]"));
    }
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        return CirExpr::StrLit(t[1..t.len() - 1].to_string());
    }
    CirExpr::Raw(t.to_string())
}
