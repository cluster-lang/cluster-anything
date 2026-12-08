//! C -> Shared High-Level `CIR` Lowerer (Part 9).

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::cir::{
    CirExpr, CirFn, CirMatchArm, CirModule, CirOwnership, CirParam, CirStmt, CirType,
    map_source_type,
};
use crate::lang::{Lang, syntax};

use super::{emit_var_assign, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    let Some(tree) = syntax::parse(&tree_sitter_c::LANGUAGE.into(), source) else {
        return;
    };
    for child in syntax::named_children(tree.root_node()) {
        if child.kind() == "function_definition"
            && let Some(cf) = lower_c_function(child, source)
        {
            upsert_fn(m, cf);
        }
    }
}

fn lower_c_function(node: Node, source: &str) -> Option<CirFn> {
    let ret_ty = node
        .child_by_field_name("type")
        .map_or(CirType::Int, |t| map_source_type(Lang::C, syntax::text(t, source)));
    let decl = node.child_by_field_name("declarator")?;
    let fn_decl = find_fn_declarator(decl)?;
    let name = fn_decl
        .child_by_field_name("declarator")
        .map(|d| syntax::text(d, source).trim_start_matches('*').trim().to_string())?;
    let mut defined = BTreeSet::new();
    let mut params = Vec::new();
    let mut needs_unsafe = false;

    if let Some(plist) = fn_decl.child_by_field_name("parameters") {
        for ch in syntax::named_children(plist) {
            if ch.kind() == "parameter_declaration" {
                let raw_t = ch
                    .child_by_field_name("type")
                    .map_or("int", |t| syntax::text(t, source).trim());
                if raw_t == "void" && ch.child_by_field_name("declarator").is_none() {
                    continue;
                }
                let raw_dec = ch
                    .child_by_field_name("declarator")
                    .map_or("", |d| syntax::text(d, source).trim());
                let is_ptr = raw_dec.starts_with('*') || raw_t.contains('*');
                let full_raw_ty = if raw_dec.starts_with('*') {
                    format!("{raw_t} *")
                } else {
                    raw_t.to_string()
                };
                let pname = raw_dec
                    .trim_start_matches('*')
                    .split('[')
                    .next()
                    .unwrap_or("arg")
                    .trim()
                    .to_string();
                if pname.is_empty() {
                    continue;
                }
                let mapped_ty = map_source_type(Lang::C, &full_raw_ty);
                if matches!(mapped_ty, CirType::Ptr(_)) {
                    needs_unsafe = true;
                }
                let own = if is_ptr && mapped_ty != CirType::Str {
                    CirOwnership::MutRef
                } else {
                    CirOwnership::Owned
                };
                defined.insert(pname.clone());
                params.push(CirParam {
                    name: pname,
                    ty: mapped_ty,
                    ownership: own,
                    default_expr: None,
                });
            }
        }
    }

    let body = node.child_by_field_name("body")?;
    let mut stmts = lower_c_block(body, source, &mut defined, &mut needs_unsafe);
    if name == "main" && stmts.last().is_none_or(|s| !matches!(s, CirStmt::Return(_))) {
        stmts.push(CirStmt::Return(Some(CirExpr::IntLit(0))));
    }

    Some(CirFn {
        name,
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type: if ret_ty == CirType::Void && syntax::text(node, source).contains("main(") {
            CirType::Int
        } else {
            ret_ty
        },
        needs_unsafe,
        stmts,
        ..Default::default()
    })
}

fn find_fn_declarator(node: Node) -> Option<Node> {
    if node.kind() == "function_declarator" {
        return Some(node);
    }
    for ch in syntax::named_children(node) {
        if let Some(found) = find_fn_declarator(ch) {
            return Some(found);
        }
    }
    None
}

fn lower_c_block(
    block: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    needs_unsafe: &mut bool,
) -> Vec<CirStmt> {
    let mut out = Vec::new();
    for ch in syntax::named_children(block) {
        lower_c_stmt(ch, source, defined, needs_unsafe, &mut out);
    }
    out
}

fn lower_c_stmt(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    needs_unsafe: &mut bool,
    out: &mut Vec<CirStmt>,
) {
    match node.kind() {
        "declaration" => {
            let raw_t = node
                .child_by_field_name("type")
                .map_or("int", |t| syntax::text(t, source).trim());
            for ch in syntax::named_children(node) {
                if ch.kind() == "init_declarator" {
                    let raw_dec = ch
                        .child_by_field_name("declarator")
                        .map_or("x", |d| syntax::text(d, source).trim());
                    let is_ptr = raw_dec.starts_with('*');
                    let name = raw_dec.trim_start_matches('*').trim().to_string();
                    let full_t = if is_ptr {
                        format!("{raw_t} *")
                    } else {
                        raw_t.to_string()
                    };
                    let ty = map_source_type(Lang::C, &full_t);
                    if matches!(ty, CirType::Ptr(_)) {
                        *needs_unsafe = true;
                    }
                    let val_node = ch.child_by_field_name("value");
                    if let Some(vn) = val_node
                        && vn.kind() == "conditional_expression"
                        && let (Some(cnd), Some(t_e), Some(f_e)) = (
                            vn.child_by_field_name("condition"),
                            vn.child_by_field_name("consequence"),
                            vn.child_by_field_name("alternative"),
                        )
                    {
                        let def_v = if matches!(ty, CirType::Float) {
                            CirExpr::FloatLit("0.0".into())
                        } else {
                            CirExpr::IntLit(0)
                        };
                        out.push(emit_var_assign(defined, name.clone(), Some(ty), def_v));
                        out.push(CirStmt::If {
                            cond: lower_c_expr(cnd, source, needs_unsafe),
                            then_body: vec![CirStmt::Assign {
                                target: name.clone(),
                                value: lower_c_expr(t_e, source, needs_unsafe),
                            }],
                            else_body: vec![CirStmt::Assign {
                                target: name,
                                value: lower_c_expr(f_e, source, needs_unsafe),
                            }],
                        });
                    } else {
                        let val = val_node
                            .map_or(CirExpr::IntLit(0), |v| lower_c_expr(v, source, needs_unsafe));
                        out.push(emit_var_assign(defined, name, Some(ty), val));
                    }
                }
            }
        }
        "expression_statement" => {
            for ch in syntax::named_children(node) {
                if ch.kind() == "assignment_expression" {
                    if let (Some(left), Some(right)) = (
                        ch.child_by_field_name("left"),
                        ch.child_by_field_name("right"),
                    ) {
                        let op_raw = ch
                            .child_by_field_name("operator")
                            .map_or("=", |o| syntax::text(o, source).trim());
                        let mut rhs = lower_c_expr(right, source, needs_unsafe);
                        if op_raw != "=" && op_raw.ends_with('=') {
                            let bin_op = op_raw.trim_end_matches('=').trim().to_string();
                            rhs = CirExpr::Binary {
                                left: Box::new(lower_c_expr(left, source, needs_unsafe)),
                                op: bin_op,
                                right: Box::new(rhs),
                            };
                        }
                        if left.kind() == "identifier" {
                            let target = syntax::text(left, source).trim().to_string();
                            if op_raw == "="
                                && right.kind() == "conditional_expression"
                                && let (Some(cnd), Some(t_e), Some(f_e)) = (
                                    right.child_by_field_name("condition"),
                                    right.child_by_field_name("consequence"),
                                    right.child_by_field_name("alternative"),
                                )
                            {
                                out.push(CirStmt::If {
                                    cond: lower_c_expr(cnd, source, needs_unsafe),
                                    then_body: vec![CirStmt::Assign {
                                        target: target.clone(),
                                        value: lower_c_expr(t_e, source, needs_unsafe),
                                    }],
                                    else_body: vec![CirStmt::Assign {
                                        target,
                                        value: lower_c_expr(f_e, source, needs_unsafe),
                                    }],
                                });
                            } else {
                                out.push(emit_var_assign(defined, target, None, rhs));
                            }
                        } else if left.kind() == "field_expression" {
                            if let (Some(arg), Some(fld)) = (
                                left.child_by_field_name("argument"),
                                left.child_by_field_name("field"),
                            ) {
                                out.push(CirStmt::FieldAssign {
                                    object: lower_c_expr(arg, source, needs_unsafe),
                                    field: syntax::text(fld, source).trim().into(),
                                    value: rhs,
                                });
                            }
                        } else if left.kind() == "subscript_expression" {
                            if let (Some(arg), Some(idx)) = (
                                left.child_by_field_name("argument"),
                                left.child_by_field_name("index"),
                            ) {
                                out.push(CirStmt::IndexAssign {
                                    object: lower_c_expr(arg, source, needs_unsafe),
                                    index: lower_c_expr(idx, source, needs_unsafe),
                                    value: rhs,
                                });
                            }
                        }
                    }
                } else if ch.kind() == "update_expression" {
                    lower_c_update(ch, source, out);
                } else {
                    out.push(CirStmt::ExprStmt(lower_c_expr(ch, source, needs_unsafe)));
                }
            }
        }
        "if_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_c_expr(c, source, needs_unsafe));
            let then_body = node
                .child_by_field_name("consequence")
                .map(|b| lower_c_stmt_or_block(b, source, defined, needs_unsafe))
                .unwrap_or_default();
            let else_body = node
                .child_by_field_name("alternative")
                .and_then(|a| syntax::named_children(a).into_iter().next())
                .map(|b| lower_c_stmt_or_block(b, source, defined, needs_unsafe))
                .unwrap_or_default();
            out.push(CirStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        "while_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_c_expr(c, source, needs_unsafe));
            let body = node
                .child_by_field_name("body")
                .map(|b| lower_c_stmt_or_block(b, source, defined, needs_unsafe))
                .unwrap_or_default();
            out.push(CirStmt::While { cond, body });
        }
        "for_statement" => {
            if let Some(init) = node.child_by_field_name("initializer") {
                lower_c_stmt(init, source, defined, needs_unsafe, out);
            }
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_c_expr(c, source, needs_unsafe));
            let mut body = node
                .child_by_field_name("body")
                .map(|b| lower_c_stmt_or_block(b, source, defined, needs_unsafe))
                .unwrap_or_default();
            if let Some(upd) = node.child_by_field_name("update") {
                lower_c_update(upd, source, &mut body);
            }
            out.push(CirStmt::While { cond, body });
        }
        "do_statement" => {
            let mut body = node
                .child_by_field_name("body")
                .map(|b| lower_c_stmt_or_block(b, source, defined, needs_unsafe))
                .unwrap_or_default();
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(false), |c| lower_c_expr(c, source, needs_unsafe));
            body.push(CirStmt::If {
                cond: CirExpr::Unary {
                    op: "not".into(),
                    expr: Box::new(cond),
                },
                then_body: vec![CirStmt::Break],
                else_body: vec![],
            });
            out.push(CirStmt::While {
                cond: CirExpr::BoolLit(true),
                body,
            });
        }
        "switch_statement" => {
            let expr = node
                .child_by_field_name("condition")
                .map_or(CirExpr::IntLit(0), |c| lower_c_expr(c, source, needs_unsafe));
            let mut arms = Vec::new();
            if let Some(body) = node.child_by_field_name("body") {
                for ch in syntax::named_children(body) {
                    if ch.kind() == "case_statement" {
                        let raw = syntax::text(ch, source).trim();
                        let pattern = if raw.starts_with("default") {
                            "_".to_string()
                        } else {
                            ch.child_by_field_name("value")
                                .map_or_else(|| "_".into(), |v| syntax::text(v, source).trim().into())
                        };
                        let mut arm_stmts = Vec::new();
                        let val_child = ch.child_by_field_name("value");
                        for inner in syntax::named_children(ch) {
                            if Some(inner) != val_child && inner.kind() != "break_statement" {
                                lower_c_stmt(inner, source, defined, needs_unsafe, &mut arm_stmts);
                            }
                        }
                        arms.push(CirMatchArm {
                            pattern,
                            body: arm_stmts,
                        });
                    }
                }
            }
            if !arms.is_empty() {
                out.push(CirStmt::Match { expr, arms });
            }
        }
        "return_statement" => {
            if let Some(vn) = syntax::named_children(node).into_iter().next() {
                if vn.kind() == "conditional_expression"
                    && let (Some(cnd), Some(t_e), Some(f_e)) = (
                        vn.child_by_field_name("condition"),
                        vn.child_by_field_name("consequence"),
                        vn.child_by_field_name("alternative"),
                    )
                {
                    out.push(CirStmt::If {
                        cond: lower_c_expr(cnd, source, needs_unsafe),
                        then_body: vec![CirStmt::Return(Some(lower_c_expr(
                            t_e,
                            source,
                            needs_unsafe,
                        )))],
                        else_body: vec![CirStmt::Return(Some(lower_c_expr(
                            f_e,
                            source,
                            needs_unsafe,
                        )))],
                    });
                } else {
                    out.push(CirStmt::Return(Some(lower_c_expr(vn, source, needs_unsafe))));
                }
            } else {
                out.push(CirStmt::Return(None));
            }
        }
        "break_statement" => out.push(CirStmt::Break),
        "continue_statement" => out.push(CirStmt::Continue),
        "compound_statement" => {
            out.extend(lower_c_block(node, source, defined, needs_unsafe));
        }
        "comment" => {}
        _ => {
            let txt = syntax::text(node, source).lines().next().unwrap_or("").trim();
            if !txt.is_empty() {
                out.push(CirStmt::Comment(format!("[c:{}] {txt}", node.kind())));
            }
        }
    }
}

fn lower_c_stmt_or_block(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    needs_unsafe: &mut bool,
) -> Vec<CirStmt> {
    if node.kind() == "compound_statement" {
        lower_c_block(node, source, defined, needs_unsafe)
    } else {
        let mut v = Vec::new();
        lower_c_stmt(node, source, defined, needs_unsafe, &mut v);
        v
    }
}

fn lower_c_update(node: Node, source: &str, body: &mut Vec<CirStmt>) {
    let raw = syntax::text(node, source).trim();
    if let Some(var) = raw.strip_suffix("++").or_else(|| raw.strip_prefix("++")) {
        let target = var.trim().to_string();
        body.push(CirStmt::Assign {
            target: target.clone(),
            value: CirExpr::Binary {
                left: Box::new(CirExpr::Ident(target)),
                op: "+".into(),
                right: Box::new(CirExpr::IntLit(1)),
            },
        });
    } else if let Some(var) = raw.strip_suffix("--").or_else(|| raw.strip_prefix("--")) {
        let target = var.trim().to_string();
        body.push(CirStmt::Assign {
            target: target.clone(),
            value: CirExpr::Binary {
                left: Box::new(CirExpr::Ident(target)),
                op: "-".into(),
                right: Box::new(CirExpr::IntLit(1)),
            },
        });
    } else {
        body.push(CirStmt::Comment(format!("[c:update] {raw}")));
    }
}

fn lower_c_expr(node: Node, source: &str, needs_unsafe: &mut bool) -> CirExpr {
    match node.kind() {
        "number_literal" => {
            let s = syntax::text(node, source).trim();
            let clean = s.trim_end_matches(['u', 'U', 'l', 'L']);
            if let Ok(i) = if clean.starts_with("0x") || clean.starts_with("0X") {
                i64::from_str_radix(&clean[2..], 16)
            } else {
                clean.parse::<i64>()
            } {
                CirExpr::IntLit(i)
            } else if s.contains('.') {
                CirExpr::FloatLit(s.trim_end_matches(['f', 'F']).into())
            } else {
                CirExpr::Raw(clean.into())
            }
        }
        "cast_expression" => node
            .child_by_field_name("value")
            .map_or(CirExpr::IntLit(0), |v| lower_c_expr(v, source, needs_unsafe)),
        "sizeof_expression" => CirExpr::IntLit(8),
        "string_literal" => {
            let s = syntax::text(node, source).trim();
            let clean = s.trim_start_matches('"').trim_end_matches('"');
            CirExpr::StrLit(clean.replace("\\n", ""))
        }
        "true" => CirExpr::BoolLit(true),
        "false" => CirExpr::BoolLit(false),
        "null" => CirExpr::IntLit(0),
        "identifier" => CirExpr::Ident(syntax::text(node, source).trim().into()),
        "parenthesized_expression" => syntax::named_children(node)
            .into_iter()
            .next()
            .map_or(CirExpr::IntLit(0), |c| lower_c_expr(c, source, needs_unsafe)),
        "binary_expression" => {
            if let (Some(l), Some(r)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ) {
                let op_raw = node
                    .child_by_field_name("operator")
                    .map_or("+", |o| syntax::text(o, source).trim());
                let op = match op_raw {
                    "&&" => "and",
                    "||" => "or",
                    other => other,
                };
                CirExpr::Binary {
                    left: Box::new(lower_c_expr(l, source, needs_unsafe)),
                    op: op.into(),
                    right: Box::new(lower_c_expr(r, source, needs_unsafe)),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "unary_expression" => {
            let op_raw = node
                .child_by_field_name("operator")
                .map_or("-", |o| syntax::text(o, source).trim());
            if op_raw == "*" {
                *needs_unsafe = true;
            }
            let op = if op_raw == "!" { "not" } else { op_raw };
            let arg = node
                .child_by_field_name("argument")
                .map_or(CirExpr::IntLit(0), |a| lower_c_expr(a, source, needs_unsafe));
            CirExpr::Unary {
                op: op.into(),
                expr: Box::new(arg),
            }
        }
        "field_expression" => {
            if let (Some(arg), Some(fld)) = (
                node.child_by_field_name("argument"),
                node.child_by_field_name("field"),
            ) {
                CirExpr::FieldAccess {
                    object: Box::new(lower_c_expr(arg, source, needs_unsafe)),
                    field: syntax::text(fld, source).trim().into(),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "subscript_expression" => {
            if let (Some(arg), Some(idx)) = (
                node.child_by_field_name("argument"),
                node.child_by_field_name("index"),
            ) {
                CirExpr::Index {
                    object: Box::new(lower_c_expr(arg, source, needs_unsafe)),
                    index: Box::new(lower_c_expr(idx, source, needs_unsafe)),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "call_expression" => {
            let callee = node
                .child_by_field_name("function")
                .map_or("", |f| syntax::text(f, source).trim());
            let args: Vec<CirExpr> = node
                .child_by_field_name("arguments")
                .map(|a| {
                    syntax::named_children(a)
                        .into_iter()
                        .map(|c| lower_c_expr(c, source, needs_unsafe))
                        .collect()
                })
                .unwrap_or_default();
            if callee == "printf" && args.len() == 2 {
                // `printf("%d\n", val)` -> `put val` cleanly!
                return CirExpr::Raw(format!("put {}", crate::emit_cl::emit_expr(&args[1])));
            }
            if callee == "printf" && args.len() == 1 {
                return CirExpr::Call {
                    callee: "print".into(),
                    args,
                };
            }
            CirExpr::Call {
                callee: callee.into(),
                args,
            }
        }
        _ => CirExpr::Raw(syntax::text(node, source).trim().into()),
    }
}
