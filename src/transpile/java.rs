//! Java -> Shared High-Level `CIR` Lowerer.
//!
//! Uses `tree-sitter-java` to lower Java classes, enums, interfaces, static/instance methods,
//! constructors, control flow (`if`, `while`, `for`, enhanced `for`, `switch`, `return`), and
//! expressions into canonical Shared `CIR` (`crate::cir`).

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::cir::{
    CirContract, CirEnum, CirEnumVariant, CirExpr, CirField, CirFn, CirImpl, CirMatchArm,
    CirModule, CirOwnership, CirParam, CirStmt, CirStruct, CirType, map_source_type,
};
use crate::lang::{Lang, syntax};

use super::{emit_var_assign, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    let Some(tree) = syntax::parse(&tree_sitter_java::LANGUAGE.into(), source) else {
        return;
    };
    let root = tree.root_node();
    for child in syntax::named_children(root) {
        match child.kind() {
            "class_declaration" => lower_java_class(m, child, source),
            "enum_declaration" => lower_java_enum(m, child, source),
            "interface_declaration" => lower_java_interface(m, child, source),
            _ => {}
        }
    }
}

fn lower_java_enum(m: &mut CirModule, node: Node, source: &str) {
    let Some(name_n) = node.child_by_field_name("name") else {
        return;
    };
    let name = syntax::text(name_n, source).trim().to_string();
    if m.enums.iter().any(|e| e.name == name) {
        return;
    }
    let mut variants = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        for ch in syntax::named_children(body) {
            if ch.kind() == "enum_constant"
                && let Some(vn) = ch.child_by_field_name("name")
            {
                variants.push(CirEnumVariant {
                    name: syntax::text(vn, source).trim().to_string(),
                    fields: Vec::new(),
                });
            }
        }
    }
    m.enums.push(CirEnum { name, variants });
}

fn lower_java_interface(m: &mut CirModule, node: Node, source: &str) {
    let Some(name_n) = node.child_by_field_name("name") else {
        return;
    };
    let cname = syntax::text(name_n, source).trim().to_string();
    let mut methods = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        for ch in syntax::named_children(body) {
            if ch.kind() == "method_declaration"
                && let Some(sig) = parse_java_method_sig(ch, source, false, &cname)
            {
                methods.push(sig);
            }
        }
    }
    if !cname.is_empty() && !m.contracts.iter().any(|c| c.name == cname) {
        m.contracts.push(CirContract {
            name: cname,
            methods,
        });
    }
}

fn lower_java_class(m: &mut CirModule, node: Node, source: &str) {
    let Some(name_n) = node.child_by_field_name("name") else {
        return;
    };
    let cname = syntax::text(name_n, source).trim().to_string();
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };

    let mut fields = Vec::new();
    let mut instance_methods = Vec::new();

    for ch in syntax::named_children(body) {
        match ch.kind() {
            "field_declaration" => {
                let fty = ch
                    .child_by_field_name("type")
                    .map_or("int", |t| syntax::text(t, source).trim());
                let mods = syntax::named_children(ch)
                    .into_iter()
                    .find(|n| n.kind() == "modifiers")
                    .map_or("", |n| syntax::text(n, source));
                if mods.contains("static") && mods.contains("final") {
                    continue;
                }
                for d in syntax::named_children(ch) {
                    if d.kind() == "variable_declarator"
                        && let Some(fnm) = d.child_by_field_name("name")
                    {
                        let nm = syntax::text(fnm, source).trim().to_string();
                        if !fields.iter().any(|f: &CirField| f.name == nm) {
                            fields.push(CirField {
                                name: nm,
                                ty: map_source_type(Lang::Java, fty),
                            });
                        }
                    }
                }
            }
            "method_declaration" => {
                let mods = syntax::named_children(ch)
                    .into_iter()
                    .find(|n| n.kind() == "modifiers")
                    .map_or("", |n| syntax::text(n, source));
                let is_static = mods.contains("static");
                if let Some(mut cf) = parse_java_method_sig(ch, source, !is_static, &cname) {
                    let mut defs: BTreeSet<String> =
                        cf.params.iter().map(|p| p.name.clone()).collect();
                    if let Some(mbody) = ch.child_by_field_name("body") {
                        cf.stmts = lower_java_block(mbody, source, &mut defs);
                    }
                    if cf.name == "main" && is_static {
                        cf.params.clear();
                        cf.return_type = CirType::Int;
                        if cf
                            .stmts
                            .last()
                            .is_none_or(|s| !matches!(s, CirStmt::Return(_)))
                        {
                            cf.stmts.push(CirStmt::Return(Some(CirExpr::IntLit(0))));
                        }
                    }
                    if is_static || cf.name == "main" {
                        upsert_fn(m, cf);
                    } else {
                        instance_methods.push(cf);
                    }
                }
            }
            "constructor_declaration" => {
                if let Some(mut cf) = parse_java_ctor(ch, source, &cname) {
                    let mut defs: BTreeSet<String> =
                        cf.params.iter().map(|p| p.name.clone()).collect();
                    if let Some(cbody) = ch.child_by_field_name("body") {
                        cf.stmts = lower_java_block(cbody, source, &mut defs);
                    }
                    instance_methods.push(cf);
                }
            }
            _ => {}
        }
    }

    if !cname.is_empty() && !fields.is_empty() && !m.structs.iter().any(|s| s.name == cname) {
        m.structs.push(CirStruct {
            name: cname.clone(),
            type_params: Vec::new(),
            bases: Vec::new(),
            fields,
            has_drop: false,
        });
    }
    if !cname.is_empty() && !instance_methods.is_empty() {
        m.impls.push(CirImpl {
            struct_name: cname,
            contract_name: None,
            type_params: Vec::new(),
            methods: instance_methods,
        });
    }
}

fn parse_java_params(node: Node, source: &str, self_struct: Option<&str>) -> Vec<CirParam> {
    let mut params = Vec::new();
    if let Some(sname) = self_struct {
        params.push(CirParam {
            name: "self".into(),
            ty: CirType::Named(sname.to_string()),
            ownership: CirOwnership::MutRef,
            default_expr: None,
        });
    }
    if let Some(plist) = node.child_by_field_name("parameters") {
        for ch in syntax::named_children(plist) {
            if ch.kind() == "formal_parameter" {
                let pty = ch
                    .child_by_field_name("type")
                    .map_or("int", |t| syntax::text(t, source).trim());
                let pname = ch
                    .child_by_field_name("name")
                    .map_or("arg", |n| syntax::text(n, source).trim())
                    .to_string();
                params.push(CirParam {
                    name: pname,
                    ty: map_source_type(Lang::Java, pty),
                    ownership: CirOwnership::Owned,
                    default_expr: None,
                });
            }
        }
    }
    params
}

fn parse_java_method_sig(
    node: Node,
    source: &str,
    include_self: bool,
    class_name: &str,
) -> Option<CirFn> {
    let name = node
        .child_by_field_name("name")
        .map(|n| syntax::text(n, source).trim().to_string())?;
    let ret = node
        .child_by_field_name("type")
        .map_or("void", |t| syntax::text(t, source).trim());
    let params = parse_java_params(node, source, include_self.then_some(class_name));
    Some(CirFn {
        name,
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type: map_source_type(Lang::Java, ret),
        ..Default::default()
    })
}

fn parse_java_ctor(node: Node, source: &str, class_name: &str) -> Option<CirFn> {
    let params = parse_java_params(node, source, None);
    Some(CirFn {
        name: "new".into(),
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type: CirType::Named(class_name.to_string()),
        ..Default::default()
    })
}

fn lower_java_block(node: Node, source: &str, defined: &mut BTreeSet<String>) -> Vec<CirStmt> {
    let mut out = Vec::new();
    for ch in syntax::named_children(node) {
        lower_java_stmt(ch, source, defined, &mut out);
    }
    out
}

fn lower_java_stmt(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    out: &mut Vec<CirStmt>,
) {
    match node.kind() {
        "block" => {
            for ch in syntax::named_children(node) {
                lower_java_stmt(ch, source, defined, out);
            }
        }
        "local_variable_declaration" => {
            let ty = node
                .child_by_field_name("type")
                .map(|t| map_source_type(Lang::Java, syntax::text(t, source).trim()));
            for ch in syntax::named_children(node) {
                if ch.kind() == "variable_declarator" {
                    let vname = ch
                        .child_by_field_name("name")
                        .map_or("", |n| syntax::text(n, source).trim())
                        .to_string();
                    if vname.is_empty() {
                        continue;
                    }
                    let val = ch
                        .child_by_field_name("value")
                        .map_or(CirExpr::IntLit(0), |v| lower_java_expr(v, source));
                    out.push(emit_var_assign(defined, vname, ty.clone(), val));
                }
            }
        }
        "expression_statement" => {
            if let Some(expr) = syntax::named_children(node).into_iter().next() {
                lower_java_expr_stmt(expr, source, defined, out);
            }
        }
        "return_statement" => {
            let val = syntax::named_children(node)
                .into_iter()
                .next()
                .map(|v| lower_java_expr(v, source));
            out.push(CirStmt::Return(val));
        }
        "break_statement" => out.push(CirStmt::Break),
        "continue_statement" => out.push(CirStmt::Continue),
        "if_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_java_expr(c, source));
            let then_body = node
                .child_by_field_name("consequence")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            let else_body = node
                .child_by_field_name("alternative")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            out.push(CirStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        "while_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_java_expr(c, source));
            let body = node
                .child_by_field_name("body")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            out.push(CirStmt::While { cond, body });
        }
        "do_statement" => {
            let mut body = node
                .child_by_field_name("body")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(false), |c| lower_java_expr(c, source));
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
        "for_statement" => {
            if let Some(init) = node.child_by_field_name("init") {
                if init.kind() == "local_variable_declaration" {
                    lower_java_stmt(init, source, defined, out);
                } else {
                    lower_java_expr_stmt(init, source, defined, out);
                }
            }
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_java_expr(c, source));
            let mut body = node
                .child_by_field_name("body")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            if let Some(upd) = node.child_by_field_name("update") {
                lower_java_expr_stmt(upd, source, defined, &mut body);
            }
            out.push(CirStmt::While { cond, body });
        }
        "enhanced_for_statement" => {
            let var = node
                .child_by_field_name("name")
                .map_or_else(|| "item".into(), |n| syntax::text(n, source).trim().to_string());
            let iter = node
                .child_by_field_name("value")
                .map_or_else(|| CirExpr::ListLit(vec![]), |v| lower_java_expr(v, source));
            let body = node
                .child_by_field_name("body")
                .map_or_else(Vec::new, |b| lower_java_stmt_as_block(b, source, defined));
            out.push(CirStmt::ForIn { var, iter, body });
        }
        "switch_expression" => {
            lower_java_switch(node, source, defined, out);
        }
        _ => {}
    }
}

fn lower_java_switch(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    out: &mut Vec<CirStmt>,
) {
    let expr = node
        .child_by_field_name("condition")
        .map_or(CirExpr::IntLit(0), |c| lower_java_expr(c, source));
    let mut arms = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        for grp in syntax::named_children(body) {
            if grp.kind() == "switch_block_statement_group" || grp.kind() == "switch_rule" {
                let mut pattern = "_".to_string();
                let mut arm_stmts = Vec::new();
                for ch in syntax::named_children(grp) {
                    if ch.kind() == "switch_label" {
                        let lbl = syntax::text(ch, source).trim();
                        if lbl.starts_with("default") {
                            pattern = "_".into();
                        } else if let Some(rest) = lbl.strip_prefix("case") {
                            pattern = rest.trim_end_matches(':').trim().to_string();
                        }
                    } else if ch.kind() != "break_statement" {
                        lower_java_stmt(ch, source, defined, &mut arm_stmts);
                    }
                }
                arms.push(CirMatchArm {
                    pattern,
                    body: arm_stmts,
                });
            }
        }
    }
    if arms.is_empty() {
        arms.push(CirMatchArm {
            pattern: "_".into(),
            body: vec![],
        });
    }
    out.push(CirStmt::Match { expr, arms });
}

fn lower_java_stmt_as_block(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
) -> Vec<CirStmt> {
    let mut out = Vec::new();
    lower_java_stmt(node, source, defined, &mut out);
    out
}

fn lower_java_expr_stmt(
    expr: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    out: &mut Vec<CirStmt>,
) {
    match expr.kind() {
        "assignment_expression" => {
            let Some(left) = expr.child_by_field_name("left") else {
                return;
            };
            let Some(right) = expr.child_by_field_name("right") else {
                return;
            };
            let op = expr
                .child_by_field_name("operator")
                .map_or("=", |o| syntax::text(o, source).trim());
            let mut rhs = lower_java_expr(right, source);
            if op != "=" && op.ends_with('=') {
                let bin_op = op.trim_end_matches('=').to_string();
                rhs = CirExpr::Binary {
                    left: Box::new(lower_java_expr(left, source)),
                    op: bin_op,
                    right: Box::new(rhs),
                };
            }
            if left.kind() == "field_access" {
                let obj = left
                    .child_by_field_name("object")
                    .map_or_else(|| CirExpr::Ident("self".into()), |o| lower_java_expr(o, source));
                let fld = left
                    .child_by_field_name("field")
                    .map_or("field".into(), |f| syntax::text(f, source).trim().to_string());
                out.push(CirStmt::FieldAssign {
                    object: obj,
                    field: fld,
                    value: rhs,
                });
            } else if left.kind() == "array_access" {
                let obj = left
                    .child_by_field_name("array")
                    .map_or_else(|| CirExpr::Ident("arr".into()), |o| lower_java_expr(o, source));
                let idx = left
                    .child_by_field_name("index")
                    .map_or(CirExpr::IntLit(0), |i| lower_java_expr(i, source));
                out.push(CirStmt::IndexAssign {
                    object: obj,
                    index: idx,
                    value: rhs,
                });
            } else {
                let target = syntax::text(left, source).trim().to_string();
                out.push(emit_var_assign(defined, target, None, rhs));
            }
        }
        "update_expression" => {
            let raw = syntax::text(expr, source);
            let is_dec = raw.contains("--");
            let target = syntax::named_children(expr)
                .into_iter()
                .next()
                .map_or_else(|| raw.replace("++", "").replace("--", "").trim().to_string(), |n| syntax::text(n, source).trim().to_string());
            let rhs = CirExpr::Binary {
                left: Box::new(CirExpr::Ident(target.clone())),
                op: if is_dec { "-" } else { "+" }.into(),
                right: Box::new(CirExpr::IntLit(1)),
            };
            out.push(CirStmt::Assign { target, value: rhs });
        }
        "ternary_expression" => {
            let cond = expr
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_java_expr(c, source));
            let mut then_body = Vec::new();
            let mut else_body = Vec::new();
            if let Some(t) = expr.child_by_field_name("consequence") {
                lower_java_expr_stmt(t, source, defined, &mut then_body);
            }
            if let Some(f) = expr.child_by_field_name("alternative") {
                lower_java_expr_stmt(f, source, defined, &mut else_body);
            }
            out.push(CirStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        _ => out.push(CirStmt::ExprStmt(lower_java_expr(expr, source))),
    }
}

fn lower_java_expr(node: Node, source: &str) -> CirExpr {
    match node.kind() {
        "parenthesized_expression" => syntax::named_children(node)
            .into_iter()
            .next()
            .map_or(CirExpr::IntLit(0), |n| lower_java_expr(n, source)),
        "decimal_integer_literal" | "hex_integer_literal" | "octal_integer_literal" => {
            let raw = syntax::text(node, source).trim().trim_end_matches(['L', 'l']).replace('_', "");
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
        "decimal_floating_point_literal" => {
            CirExpr::FloatLit(syntax::text(node, source).trim().trim_end_matches(['f', 'F', 'd', 'D']).to_string())
        }
        "string_literal" => {
            let raw = syntax::text(node, source).trim();
            CirExpr::StrLit(raw.trim_matches('"').to_string())
        }
        "true" => CirExpr::BoolLit(true),
        "false" => CirExpr::BoolLit(false),
        "null_literal" => CirExpr::NoneLit,
        "this" => CirExpr::Ident("self".into()),
        "identifier" => CirExpr::Ident(syntax::text(node, source).trim().to_string()),
        "binary_expression" => {
            let left = node
                .child_by_field_name("left")
                .map_or(CirExpr::IntLit(0), |l| lower_java_expr(l, source));
            let right = node
                .child_by_field_name("right")
                .map_or(CirExpr::IntLit(0), |r| lower_java_expr(r, source));
            let op_raw = node
                .child_by_field_name("operator")
                .map_or("+", |o| syntax::text(o, source).trim());
            let op = match op_raw {
                "&&" => "and",
                "||" => "or",
                ">>>" => ">>",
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
                .map_or(CirExpr::IntLit(0), |o| lower_java_expr(o, source));
            let op = if op_raw == "!" { "not" } else { op_raw }.to_string();
            CirExpr::Unary {
                op,
                expr: Box::new(operand),
            }
        }
        "cast_expression" => node
            .child_by_field_name("value")
            .map_or(CirExpr::IntLit(0), |v| lower_java_expr(v, source)),
        "field_access" => {
            let obj = node
                .child_by_field_name("object")
                .map_or_else(|| CirExpr::Ident("self".into()), |o| lower_java_expr(o, source));
            let fld = node
                .child_by_field_name("field")
                .map_or("field".into(), |f| syntax::text(f, source).trim().to_string());
            CirExpr::FieldAccess {
                object: Box::new(obj),
                field: fld,
            }
        }
        "array_access" => {
            let arr = node
                .child_by_field_name("array")
                .map_or_else(|| CirExpr::Ident("arr".into()), |o| lower_java_expr(o, source));
            let idx = node
                .child_by_field_name("index")
                .map_or(CirExpr::IntLit(0), |i| lower_java_expr(i, source));
            CirExpr::Index {
                object: Box::new(arr),
                index: Box::new(idx),
            }
        }
        "array_initializer" => {
            let items = syntax::named_children(node)
                .into_iter()
                .map(|c| lower_java_expr(c, source))
                .collect();
            CirExpr::ListLit(items)
        }
        "array_creation_expression" => {
            if let Some(init) = syntax::named_children(node)
                .into_iter()
                .find(|c| c.kind() == "array_initializer")
            {
                lower_java_expr(init, source)
            } else {
                CirExpr::ListLit(vec![])
            }
        }
        "object_creation_expression" => {
            let tname = node
                .child_by_field_name("type")
                .map_or("Model".into(), |t| syntax::text(t, source).trim().to_string());
            let mut args = Vec::new();
            if let Some(al) = node.child_by_field_name("arguments") {
                for a in syntax::named_children(al) {
                    args.push(lower_java_expr(a, source));
                }
            }
            if tname == "ArrayList" || tname == "LinkedList" {
                return CirExpr::ListLit(args);
            }
            CirExpr::Call {
                callee: format!("{tname}.new"),
                args,
            }
        }
        "method_invocation" => {
            let mname = node
                .child_by_field_name("name")
                .map_or("call", |n| syntax::text(n, source).trim());
            let obj_txt = node
                .child_by_field_name("object")
                .map_or("", |o| syntax::text(o, source).trim());
            let mut args = Vec::new();
            if let Some(al) = node.child_by_field_name("arguments") {
                for a in syntax::named_children(al) {
                    args.push(lower_java_expr(a, source));
                }
            }
            if (obj_txt == "System.out" || obj_txt == "System.err")
                && (mname == "println" || mname == "print")
            {
                if args.len() == 1 {
                    return CirExpr::Raw(format!("put {}", crate::emit_cl::emit_expr(&args[0])));
                }
                return CirExpr::Call {
                    callee: "print".into(),
                    args,
                };
            }
            if obj_txt == "Math" {
                return CirExpr::Call {
                    callee: mname.to_string(),
                    args,
                };
            }
            if obj_txt.is_empty() {
                if mname == "println" {
                    if args.len() == 1 {
                        return CirExpr::Raw(format!("put {}", crate::emit_cl::emit_expr(&args[0])));
                    }
                    return CirExpr::Call {
                        callee: "print".into(),
                        args,
                    };
                }
                CirExpr::Call {
                    callee: mname.to_string(),
                    args,
                }
            } else {
                let obj = node
                    .child_by_field_name("object")
                    .map_or_else(|| CirExpr::Ident(obj_txt.into()), |o| lower_java_expr(o, source));
                let cl_method = match mname {
                    "size" => "len",
                    "add" => "push",
                    "equals" => {
                        return CirExpr::Binary {
                            left: Box::new(obj),
                            op: "==".into(),
                            right: Box::new(args.into_iter().next().unwrap_or(CirExpr::NoneLit)),
                        };
                    }
                    other => other,
                };
                if cl_method == "len" && args.is_empty() {
                    return CirExpr::Call {
                        callee: "len".into(),
                        args: vec![obj],
                    };
                }
                CirExpr::MethodCall {
                    object: Box::new(obj),
                    method: cl_method.to_string(),
                    args,
                }
            }
        }
        _ => CirExpr::Raw(syntax::text(node, source).trim().to_string()),
    }
}
