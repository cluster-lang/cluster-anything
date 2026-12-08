//! Go -> Shared High-Level `CIR` Lowerer.
//!
//! Uses `tree-sitter-go` to lower Go structs (`model`), interfaces (`contract`), receiver methods
//! (`impl`), free functions, short var declarations (`:=`), `for` / `range` loops, `switch`, and
//! builtin intrinsics (`fmt.Println`, `len`, `append`) into canonical Shared `CIR`.

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::cir::{
    CirContract, CirExpr, CirField, CirFn, CirImpl, CirMatchArm, CirModule, CirOwnership,
    CirParam, CirStmt, CirStruct, CirType, map_source_type,
};
use crate::lang::{Lang, syntax};

use super::{emit_var_assign, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    let Some(tree) = syntax::parse(&tree_sitter_go::LANGUAGE.into(), source) else {
        return;
    };
    let root = tree.root_node();
    for child in syntax::named_children(root) {
        match child.kind() {
            "type_declaration" => lower_go_type_decl(m, child, source),
            "function_declaration" => {
                if let Some(cf) = lower_go_function(child, source) {
                    upsert_fn(m, cf);
                }
            }
            "method_declaration" => lower_go_method(m, child, source),
            _ => {}
        }
    }
}

fn lower_go_type_decl(m: &mut CirModule, node: Node, source: &str) {
    for spec in syntax::named_children(node) {
        if spec.kind() != "type_spec" {
            continue;
        }
        let Some(name_n) = spec.child_by_field_name("name") else {
            continue;
        };
        let Some(ty_n) = spec.child_by_field_name("type") else {
            continue;
        };
        let tname = syntax::text(name_n, source).trim().to_string();
        if ty_n.kind() == "struct_type" {
            let mut fields = Vec::new();
            if let Some(fl) = syntax::named_children(ty_n)
                .into_iter()
                .find(|c| c.kind() == "field_declaration_list")
            {
                for fd in syntax::named_children(fl) {
                    if fd.kind() == "field_declaration" {
                        let fty = fd
                            .child_by_field_name("type")
                            .map_or("int", |t| syntax::text(t, source).trim());
                        let mut cur = fd.walk();
                        for fnm in fd.children_by_field_name("name", &mut cur) {
                            fields.push(CirField {
                                name: syntax::text(fnm, source).trim().to_string(),
                                ty: map_source_type(Lang::Go, fty),
                            });
                        }
                    }
                }
            }
            if !tname.is_empty() && !m.structs.iter().any(|s| s.name == tname) {
                m.structs.push(CirStruct {
                    name: tname,
                    type_params: Vec::new(),
                    bases: Vec::new(),
                    fields,
                    has_drop: false,
                });
            }
        } else if ty_n.kind() == "interface_type" && !tname.is_empty() {
            let mut methods = Vec::new();
            for ch in syntax::named_children(ty_n) {
                if ch.kind() == "method_elem" {
                    let mname = ch
                        .child_by_field_name("name")
                        .map_or("", |n| syntax::text(n, source).trim())
                        .to_string();
                    let params = ch
                        .child_by_field_name("parameters")
                        .map_or_else(Vec::new, |pl| parse_go_params(pl, source));
                    let ret = ch
                        .child_by_field_name("result")
                        .map_or(CirType::Void, |r| parse_go_result(r, source));
                    if !mname.is_empty() {
                        methods.push(CirFn {
                            name: mname,
                            params,
                            return_type: ret,
                            ..Default::default()
                        });
                    }
                }
            }
            if !m.contracts.iter().any(|c| c.name == tname) {
                m.contracts.push(CirContract {
                    name: tname,
                    methods,
                });
            }
        }
    }
}

fn parse_go_params(list: Node, source: &str) -> Vec<CirParam> {
    let mut out = Vec::new();
    for ch in syntax::named_children(list) {
        if ch.kind() == "parameter_declaration" {
            let pty = ch
                .child_by_field_name("type")
                .map_or("int", |t| syntax::text(t, source).trim());
            let mut cur = ch.walk();
            let names: Vec<String> = ch
                .children_by_field_name("name", &mut cur)
                .map(|n| syntax::text(n, source).trim().to_string())
                .collect();
            let mapped = map_source_type(Lang::Go, pty);
            if names.is_empty() {
                out.push(CirParam {
                    name: format!("arg_{}", out.len()),
                    ty: mapped,
                    ownership: CirOwnership::Owned,
                    default_expr: None,
                });
            } else {
                for nm in names {
                    out.push(CirParam {
                        name: nm,
                        ty: mapped.clone(),
                        ownership: CirOwnership::Owned,
                        default_expr: None,
                    });
                }
            }
        }
    }
    out
}

fn parse_go_result(res: Node, source: &str) -> CirType {
    if res.kind() == "parameter_list" {
        if let Some(first) = syntax::named_children(res).into_iter().next() {
            let raw = first
                .child_by_field_name("type")
                .map_or("", |t| syntax::text(t, source).trim());
            return map_source_type(Lang::Go, raw);
        }
        return CirType::Void;
    }
    map_source_type(Lang::Go, syntax::text(res, source).trim())
}

fn lower_go_function(node: Node, source: &str) -> Option<CirFn> {
    let name = node
        .child_by_field_name("name")
        .map(|n| syntax::text(n, source).trim().to_string())?;
    let mut params = node
        .child_by_field_name("parameters")
        .map_or_else(Vec::new, |p| parse_go_params(p, source));
    let mut ret_ty = node
        .child_by_field_name("result")
        .map_or(CirType::Void, |r| parse_go_result(r, source));

    let mut defined: BTreeSet<String> = params.iter().map(|p| p.name.clone()).collect();
    let mut stmts = node
        .child_by_field_name("body")
        .map_or_else(Vec::new, |b| lower_go_block(b, source, &mut defined, None));
    if name == "main" {
        params.clear();
        ret_ty = CirType::Int;
        if stmts
            .last()
            .is_none_or(|s| !matches!(s, CirStmt::Return(_)))
        {
            stmts.push(CirStmt::Return(Some(CirExpr::IntLit(0))));
        }
    }
    Some(CirFn {
        name,
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type: ret_ty,
        stmts,
        ..Default::default()
    })
}

fn lower_go_method(m: &mut CirModule, node: Node, source: &str) {
    let Some(name_n) = node.child_by_field_name("name") else {
        return;
    };
    let mname = syntax::text(name_n, source).trim().to_string();
    let mut struct_name = String::new();
    let mut recv_var: Option<String> = None;
    let mut recv_is_ptr = false;

    if let Some(recv) = node.child_by_field_name("receiver")
        && let Some(pd) = syntax::named_children(recv).into_iter().next()
    {
        if let Some(nm) = pd.child_by_field_name("name") {
            recv_var = Some(syntax::text(nm, source).trim().to_string());
        }
        if let Some(ty) = pd.child_by_field_name("type") {
            let raw_t = syntax::text(ty, source).trim();
            recv_is_ptr = raw_t.starts_with('*');
            struct_name = raw_t.trim_start_matches('*').trim().to_string();
        }
    }
    if struct_name.is_empty() {
        return;
    }

    let mut params = vec![CirParam {
        name: "self".into(),
        ty: CirType::Named(struct_name.clone()),
        ownership: if recv_is_ptr {
            CirOwnership::MutRef
        } else {
            CirOwnership::Ref
        },
        default_expr: None,
    }];
    if let Some(pl) = node.child_by_field_name("parameters") {
        params.extend(parse_go_params(pl, source));
    }
    let ret_ty = node
        .child_by_field_name("result")
        .map_or(CirType::Void, |r| parse_go_result(r, source));
    let mut defined: BTreeSet<String> = params.iter().map(|p| p.name.clone()).collect();
    let stmts = node
        .child_by_field_name("body")
        .map_or_else(Vec::new, |b| lower_go_block(b, source, &mut defined, recv_var.as_deref()));

    let cf = CirFn {
        name: mname,
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type: ret_ty,
        stmts,
        ..Default::default()
    };

    if let Some(imp) = m.impls.iter_mut().find(|im| im.struct_name == struct_name) {
        imp.methods.push(cf);
    } else {
        m.impls.push(CirImpl {
            struct_name,
            contract_name: None,
            type_params: Vec::new(),
            methods: vec![cf],
        });
    }
}

fn lower_go_block(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    recv_var: Option<&str>,
) -> Vec<CirStmt> {
    let mut out = Vec::new();
    for ch in syntax::named_children(node) {
        lower_go_stmt(ch, source, defined, recv_var, &mut out);
    }
    out
}

fn lower_go_stmt(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    recv_var: Option<&str>,
    out: &mut Vec<CirStmt>,
) {
    match node.kind() {
        "block" | "statement_list" => {
            for ch in syntax::named_children(node) {
                lower_go_stmt(ch, source, defined, recv_var, out);
            }
        }
        "short_var_declaration" => {
            let lhs = node.child_by_field_name("left");
            let rhs = node.child_by_field_name("right");
            if let (Some(l), Some(r)) = (lhs, rhs) {
                let lnames: Vec<String> = syntax::named_children(l)
                    .into_iter()
                    .map(|n| syntax::text(n, source).trim().to_string())
                    .collect();
                let rvals: Vec<CirExpr> = syntax::named_children(r)
                    .into_iter()
                    .map(|n| lower_go_expr(n, source, recv_var))
                    .collect();
                for (i, nm) in lnames.into_iter().enumerate() {
                    if nm == "_" || nm.is_empty() {
                        continue;
                    }
                    let val = rvals.get(i).cloned().unwrap_or(CirExpr::IntLit(0));
                    out.push(emit_var_assign(defined, nm, None, val));
                }
            }
        }
        "var_declaration" => {
            for spec in syntax::named_children(node) {
                if spec.kind() == "var_spec" {
                    let ty = spec
                        .child_by_field_name("type")
                        .map(|t| map_source_type(Lang::Go, syntax::text(t, source).trim()));
                    let vname = spec
                        .child_by_field_name("name")
                        .map_or("", |n| syntax::text(n, source).trim())
                        .to_string();
                    if vname.is_empty() {
                        continue;
                    }
                    let val = spec
                        .child_by_field_name("value")
                        .and_then(|v| syntax::named_children(v).into_iter().next())
                        .map_or_else(
                            || default_go_val(ty.as_ref()),
                            |e| lower_go_expr(e, source, recv_var),
                        );
                    out.push(emit_var_assign(defined, vname, ty, val));
                }
            }
        }
        "assignment_statement" => {
            let Some(l) = node.child_by_field_name("left") else {
                return;
            };
            let Some(r) = node.child_by_field_name("right") else {
                return;
            };
            let op = node
                .child_by_field_name("operator")
                .map_or("=", |o| syntax::text(o, source).trim());
            let lnodes = syntax::named_children(l);
            let rnodes = syntax::named_children(r);
            for (i, ln) in lnodes.into_iter().enumerate() {
                let Some(rn) = rnodes.get(i).copied() else {
                    continue;
                };
                let mut val = lower_go_expr(rn, source, recv_var);
                if op != "=" && op.ends_with('=') {
                    val = CirExpr::Binary {
                        left: Box::new(lower_go_expr(ln, source, recv_var)),
                        op: op.trim_end_matches('=').to_string(),
                        right: Box::new(val),
                    };
                }
                if ln.kind() == "selector_expression" {
                    let obj = ln
                        .child_by_field_name("operand")
                        .map_or_else(|| CirExpr::Ident("self".into()), |o| lower_go_expr(o, source, recv_var));
                    let fld = ln
                        .child_by_field_name("field")
                        .map_or("field".into(), |f| syntax::text(f, source).trim().to_string());
                    out.push(CirStmt::FieldAssign {
                        object: obj,
                        field: fld,
                        value: val,
                    });
                } else if ln.kind() == "index_expression" {
                    let obj = ln
                        .child_by_field_name("operand")
                        .map_or_else(|| CirExpr::Ident("arr".into()), |o| lower_go_expr(o, source, recv_var));
                    let idx = ln
                        .child_by_field_name("index")
                        .map_or(CirExpr::IntLit(0), |ix| lower_go_expr(ix, source, recv_var));
                    out.push(CirStmt::IndexAssign {
                        object: obj,
                        index: idx,
                        value: val,
                    });
                } else {
                    let target = syntax::text(ln, source).trim().to_string();
                    out.push(emit_var_assign(defined, target, None, val));
                }
            }
        }
        "inc_statement" | "dec_statement" => {
            let is_dec = node.kind() == "dec_statement";
            if let Some(opn) = syntax::named_children(node).into_iter().next() {
                let target = syntax::text(opn, source).trim().to_string();
                let rhs = CirExpr::Binary {
                    left: Box::new(CirExpr::Ident(target.clone())),
                    op: if is_dec { "-" } else { "+" }.into(),
                    right: Box::new(CirExpr::IntLit(1)),
                };
                out.push(CirStmt::Assign { target, value: rhs });
            }
        }
        "expression_statement" => {
            if let Some(expr) = syntax::named_children(node).into_iter().next() {
                out.push(CirStmt::ExprStmt(lower_go_expr(expr, source, recv_var)));
            }
        }
        "return_statement" => {
            let val = syntax::named_children(node)
                .into_iter()
                .next()
                .and_then(|el| syntax::named_children(el).into_iter().next().or(Some(el)))
                .map(|e| lower_go_expr(e, source, recv_var));
            out.push(CirStmt::Return(val));
        }
        "break_statement" => out.push(CirStmt::Break),
        "continue_statement" => out.push(CirStmt::Continue),
        "if_statement" => {
            if let Some(init) = node.child_by_field_name("initializer") {
                lower_go_stmt(init, source, defined, recv_var, out);
            }
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_go_expr(c, source, recv_var));
            let then_body = node
                .child_by_field_name("consequence")
                .map_or_else(Vec::new, |b| lower_go_block(b, source, defined, recv_var));
            let else_body = node
                .child_by_field_name("alternative")
                .map_or_else(Vec::new, |b| {
                    let mut eb = Vec::new();
                    lower_go_stmt(b, source, defined, recv_var, &mut eb);
                    eb
                });
            out.push(CirStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        "for_statement" => {
            let mut body = node
                .child_by_field_name("body")
                .map_or_else(Vec::new, |b| lower_go_block(b, source, defined, recv_var));
            if let Some(clause) = syntax::named_children(node)
                .into_iter()
                .find(|c| c.kind() == "for_clause")
            {
                if let Some(init) = clause.child_by_field_name("initializer") {
                    lower_go_stmt(init, source, defined, recv_var, out);
                }
                let cond = clause
                    .child_by_field_name("condition")
                    .map_or(CirExpr::BoolLit(true), |c| lower_go_expr(c, source, recv_var));
                if let Some(upd) = clause.child_by_field_name("update") {
                    lower_go_stmt(upd, source, defined, recv_var, &mut body);
                }
                out.push(CirStmt::While { cond, body });
            } else if let Some(rc) = syntax::named_children(node)
                .into_iter()
                .find(|c| c.kind() == "range_clause")
            {
                let lhs_names: Vec<String> = rc
                    .child_by_field_name("left")
                    .map_or_else(Vec::new, |l| {
                        syntax::named_children(l)
                            .into_iter()
                            .map(|n| syntax::text(n, source).trim().to_string())
                            .collect()
                    });
                let var = lhs_names
                    .iter()
                    .rfind(|n| *n != "_")
                    .cloned()
                    .unwrap_or_else(|| "item".into());
                let iter = rc
                    .child_by_field_name("right")
                    .map_or_else(|| CirExpr::ListLit(vec![]), |r| lower_go_expr(r, source, recv_var));
                out.push(CirStmt::ForIn { var, iter, body });
            } else {
                let cond = syntax::named_children(node)
                    .into_iter()
                    .find(|c| c.kind() != "block")
                    .map_or(CirExpr::BoolLit(true), |c| lower_go_expr(c, source, recv_var));
                out.push(CirStmt::While { cond, body });
            }
        }
        "expression_switch_statement" => {
            let expr = node
                .child_by_field_name("value")
                .map_or(CirExpr::IntLit(0), |v| lower_go_expr(v, source, recv_var));
            let mut arms = Vec::new();
            for ch in syntax::named_children(node) {
                if ch.kind() == "expression_case" || ch.kind() == "default_case" {
                    let pattern = if ch.kind() == "default_case" {
                        "_".into()
                    } else {
                        ch.child_by_field_name("value")
                            .map_or_else(|| "_".into(), |v| syntax::text(v, source).trim().to_string())
                    };
                    let mut arm_stmts = Vec::new();
                    for inner in syntax::named_children(ch) {
                        if Some(inner) != ch.child_by_field_name("value")
                            && inner.kind() != "expression_list"
                        {
                            lower_go_stmt(inner, source, defined, recv_var, &mut arm_stmts);
                        }
                    }
                    arms.push(CirMatchArm {
                        pattern,
                        body: arm_stmts,
                    });
                }
            }
            if !arms.is_empty() {
                out.push(CirStmt::Match { expr, arms });
            }
        }
        _ => {}
    }
}

fn default_go_val(ty: Option<&CirType>) -> CirExpr {
    match ty {
        Some(CirType::Str) => CirExpr::StrLit(String::new()),
        Some(CirType::Bool) => CirExpr::BoolLit(false),
        Some(CirType::Float) => CirExpr::FloatLit("0.0".into()),
        Some(CirType::Vector(_)) => CirExpr::ListLit(vec![]),
        _ => CirExpr::IntLit(0),
    }
}

fn lower_go_expr(node: Node, source: &str, recv_var: Option<&str>) -> CirExpr {
    match node.kind() {
        "parenthesized_expression" => syntax::named_children(node)
            .into_iter()
            .next()
            .map_or(CirExpr::IntLit(0), |n| lower_go_expr(n, source, recv_var)),
        "int_literal" => {
            let raw = syntax::text(node, source).trim().replace('_', "");
            if let Ok(v) = if raw.starts_with("0x") || raw.starts_with("0X") {
                i64::from_str_radix(&raw[2..], 16)
            } else {
                raw.parse::<i64>()
            } {
                CirExpr::IntLit(v)
            } else {
                CirExpr::Raw(raw)
            }
        }
        "float_literal" => CirExpr::FloatLit(syntax::text(node, source).trim().to_string()),
        "interpreted_string_literal" | "raw_string_literal" => {
            let raw = syntax::text(node, source).trim();
            CirExpr::StrLit(raw.trim_matches(['"', '`']).to_string())
        }
        "true" => CirExpr::BoolLit(true),
        "false" => CirExpr::BoolLit(false),
        "nil" => CirExpr::NoneLit,
        "identifier" => {
            let name = syntax::text(node, source).trim();
            if recv_var == Some(name) {
                CirExpr::Ident("self".into())
            } else {
                CirExpr::Ident(name.to_string())
            }
        }
        "binary_expression" => {
            let left = node
                .child_by_field_name("left")
                .map_or(CirExpr::IntLit(0), |l| lower_go_expr(l, source, recv_var));
            let right = node
                .child_by_field_name("right")
                .map_or(CirExpr::IntLit(0), |r| lower_go_expr(r, source, recv_var));
            let op_raw = node
                .child_by_field_name("operator")
                .map_or("+", |o| syntax::text(o, source).trim());
            let op = match op_raw {
                "&&" => "and",
                "||" => "or",
                other => other,
            }
            .to_string();
            CirExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            }
        }
        "unary_expression" => {
            let op_raw = node
                .child_by_field_name("operator")
                .map_or("-", |o| syntax::text(o, source).trim());
            let operand = node
                .child_by_field_name("operand")
                .map_or(CirExpr::IntLit(0), |o| lower_go_expr(o, source, recv_var));
            if op_raw == "&" {
                return operand;
            }
            let op = if op_raw == "!" { "not" } else { op_raw }.to_string();
            CirExpr::Unary {
                op,
                expr: Box::new(operand),
            }
        }
        "selector_expression" => {
            let obj = node
                .child_by_field_name("operand")
                .map_or_else(|| CirExpr::Ident("self".into()), |o| lower_go_expr(o, source, recv_var));
            let fld = node
                .child_by_field_name("field")
                .map_or("field".into(), |f| syntax::text(f, source).trim().to_string());
            CirExpr::FieldAccess {
                object: Box::new(obj),
                field: fld,
            }
        }
        "index_expression" => {
            let obj = node
                .child_by_field_name("operand")
                .map_or_else(|| CirExpr::Ident("arr".into()), |o| lower_go_expr(o, source, recv_var));
            let idx = node
                .child_by_field_name("index")
                .map_or(CirExpr::IntLit(0), |i| lower_go_expr(i, source, recv_var));
            CirExpr::Index {
                object: Box::new(obj),
                index: Box::new(idx),
            }
        }
        "composite_literal" => {
            let ty_txt = node
                .child_by_field_name("type")
                .map_or("", |t| syntax::text(t, source).trim());
            if let Some(lit_val) = node.child_by_field_name("body") {
                if ty_txt.starts_with('[') {
                    let mut items = Vec::new();
                    for ch in syntax::named_children(lit_val) {
                        if let Some(v) = syntax::named_children(ch).into_iter().next() {
                            items.push(lower_go_expr(v, source, recv_var));
                        }
                    }
                    return CirExpr::ListLit(items);
                }
                let mut fields = Vec::new();
                for ch in syntax::named_children(lit_val) {
                    if ch.kind() == "keyed_element" {
                        let parts = syntax::named_children(ch);
                        if parts.len() >= 2 {
                            let k = syntax::text(parts[0], source).trim().to_string();
                            let v = lower_go_expr(parts[1], source, recv_var);
                            fields.push((k, v));
                        }
                    }
                }
                return CirExpr::StructInit {
                    name: ty_txt.to_string(),
                    fields,
                };
            }
            CirExpr::ListLit(vec![])
        }
        "call_expression" => {
            let fn_node = node.child_by_field_name("function");
            let mut args = Vec::new();
            if let Some(al) = node.child_by_field_name("arguments") {
                for a in syntax::named_children(al) {
                    args.push(lower_go_expr(a, source, recv_var));
                }
            }
            let fn_txt = fn_node.map_or("", |f| syntax::text(f, source).trim());
            if fn_txt == "fmt.Println" || fn_txt == "fmt.Print" || fn_txt == "println" {
                if args.len() == 1 {
                    return CirExpr::Raw(format!("put {}", crate::emit_cl::emit_expr(&args[0])));
                }
                return CirExpr::Call {
                    callee: "print".into(),
                    args,
                };
            }
            if fn_txt == "append" && args.len() >= 2 {
                let vec_expr = args.remove(0);
                return CirExpr::MethodCall {
                    object: Box::new(vec_expr),
                    method: "push".into(),
                    args,
                };
            }
            if let Some(fn_n) = fn_node
                && fn_n.kind() == "selector_expression"
            {
                let op = fn_n
                    .child_by_field_name("operand")
                    .map_or_else(|| CirExpr::Ident("self".into()), |o| lower_go_expr(o, source, recv_var));
                let fld = fn_n
                    .child_by_field_name("field")
                    .map_or("call", |f| syntax::text(f, source).trim());
                return CirExpr::MethodCall {
                    object: Box::new(op),
                    method: fld.to_string(),
                    args,
                };
            }
            CirExpr::Call {
                callee: fn_txt.to_string(),
                args,
            }
        }
        _ => CirExpr::Raw(syntax::text(node, source).trim().to_string()),
    }
}
