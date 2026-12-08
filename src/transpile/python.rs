//! Python -> Shared High-Level `CIR` Lowerer (Part 8).

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::cir::{
    CirExpr, CirField, CirFn, CirImpl, CirModule, CirOwnership, CirParam, CirStmt, CirStruct,
    CirType, map_source_type,
};
use crate::lang::{Lang, syntax};

use super::{emit_var_assign, upsert_fn};

pub fn lower_into_module(m: &mut CirModule, source: &str) {
    let Some(tree) = syntax::parse(&tree_sitter_python::LANGUAGE.into(), source) else {
        return;
    };
    let root = tree.root_node();
    for child in syntax::named_children(root) {
        match child.kind() {
            "function_definition" | "decorated_definition" => {
                let fn_node = if child.kind() == "decorated_definition" {
                    syntax::named_children(child)
                        .into_iter()
                        .find(|c| c.kind() == "function_definition")
                } else {
                    Some(child)
                };
                if let Some(fn_n) = fn_node
                    && let Some(cf) = lower_py_function(fn_n, source, false)
                {
                    upsert_fn(m, cf);
                }
            }
            "class_definition" => {
                lower_py_class(m, child, source);
            }
            "if_statement" => {
                // Lower `if __name__ == "__main__":` as `fn main() -> int:` entrypoint cleanly.
                let cond_txt = child
                    .child_by_field_name("condition")
                    .map(|c| syntax::text(c, source))
                    .unwrap_or("");
                if cond_txt.contains("__name__")
                    && cond_txt.contains("__main__")
                    && !m.functions.iter().any(|f| f.name == "main")
                {
                    if let Some(body) = child.child_by_field_name("consequence") {
                        let mut defs = BTreeSet::new();
                        let mut stmts = lower_py_block(body, source, &mut defs);
                        stmts.push(CirStmt::Return(Some(CirExpr::IntLit(0))));
                        upsert_fn(
                            m,
                            CirFn {
                                name: "main".into(),
                                source_file: m.source_files.first().cloned().unwrap_or_default(),
                                line: syntax::line(child),
                                params: vec![],
                                return_type: CirType::Int,
                                stmts,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn lower_py_class(m: &mut CirModule, node: Node, source: &str) {
    let Some(name_n) = node.child_by_field_name("name") else {
        return;
    };
    let name = syntax::text(name_n, source).trim().to_string();
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };

    let mut fields = Vec::new();
    let mut methods = Vec::new();
    for ch in syntax::named_children(body) {
        if ch.kind() == "expression_statement" {
            for inner in syntax::named_children(ch) {
                if inner.kind() == "assignment" {
                    collect_py_field(inner, source, &mut fields);
                }
            }
        } else if ch.kind() == "function_definition" {
            let fn_name = ch
                .child_by_field_name("name")
                .map(|n| syntax::text(n, source).trim())
                .unwrap_or("");
            if fn_name == "__init__" {
                if let Some(fbody) = ch.child_by_field_name("body") {
                    syntax::walk(fbody, |n| {
                        if n.kind() == "assignment" {
                            collect_py_field(n, source, &mut fields);
                        }
                    });
                }
            } else if let Some(mut cf) = lower_py_function(ch, source, true) {
                if let Some(first) = cf.params.first_mut()
                    && first.name == "self"
                {
                    first.ownership = CirOwnership::Ref;
                }
                methods.push(cf);
            }
        }
    }

    if !m.structs.iter().any(|s| s.name == name) {
        m.structs.push(CirStruct {
            name: name.clone(),
            type_params: vec![],
            bases: vec![],
            fields,
            has_drop: false,
        });
    } else if let Some(existing) = m.structs.iter_mut().find(|s| s.name == name)
        && existing.fields.is_empty()
    {
        existing.fields = fields;
    }

    if !methods.is_empty() {
        m.impls.push(CirImpl {
            struct_name: name,
            contract_name: None,
            type_params: vec![],
            methods,
        });
    }
}

fn collect_py_field(assign: Node, source: &str, fields: &mut Vec<CirField>) {
    let Some(left) = assign.child_by_field_name("left") else {
        return;
    };
    let lhs = syntax::text(left, source).trim();
    let fname = lhs.strip_prefix("self.").unwrap_or(lhs);
    if fname.contains('.') || fname.is_empty() {
        return;
    }
    let ty = assign
        .child_by_field_name("type")
        .map(|t| map_source_type(Lang::Python, syntax::text(t, source)))
        .unwrap_or_else(|| {
            assign
                .child_by_field_name("right")
                .map(|r| infer_expr_type(syntax::text(r, source)))
                .unwrap_or(CirType::Int)
        });
    if !fields.iter().any(|f| f.name == fname) {
        fields.push(CirField {
            name: fname.to_string(),
            ty,
        });
    }
}

fn lower_py_function(node: Node, source: &str, is_method: bool) -> Option<CirFn> {
    let name = syntax::text(node.child_by_field_name("name")?, source)
        .trim()
        .to_string();
    let is_async = syntax::text(node, source)
        .trim_start()
        .starts_with("async ");

    let mut params = Vec::new();
    let mut defined = BTreeSet::new();
    if let Some(pnode) = node.child_by_field_name("parameters") {
        for ch in syntax::named_children(pnode) {
            let ptxt = syntax::text(ch, source).trim();
            if ptxt.is_empty() || ptxt == "/" || ptxt == "*" {
                continue;
            }
            let (pname, ptype) = parse_py_param(ptxt);
            if is_method && params.is_empty() && pname == "self" {
                params.push(CirParam {
                    name: "self".into(),
                    ty: CirType::Int,
                    ownership: CirOwnership::Ref,
                    default_expr: None,
                });
                defined.insert("self".into());
                continue;
            }
            defined.insert(pname.clone());
            params.push(CirParam {
                name: pname,
                ty: ptype,
                ownership: CirOwnership::Owned,
                default_expr: None,
            });
        }
    }

    let return_type = node
        .child_by_field_name("return_type")
        .map(|rt| map_source_type(Lang::Python, syntax::text(rt, source)))
        .unwrap_or_else(|| {
            if name == "main" {
                CirType::Int
            } else {
                CirType::Void
            }
        });

    let body = node.child_by_field_name("body")?;
    let stmts = lower_py_block(body, source, &mut defined);
    Some(CirFn {
        name,
        source_file: String::new(),
        line: syntax::line(node),
        params,
        return_type,
        is_async,
        stmts,
        ..Default::default()
    })
}

fn parse_py_param(raw: &str) -> (String, CirType) {
    let no_def = raw.split('=').next().unwrap_or(raw).trim();
    if let Some((nm, ty)) = no_def.split_once(':') {
        (nm.trim().to_string(), map_source_type(Lang::Python, ty))
    } else {
        (
            no_def.trim_start_matches('*').trim().to_string(),
            CirType::Int,
        )
    }
}

fn lower_py_block(block: Node, source: &str, defined: &mut BTreeSet<String>) -> Vec<CirStmt> {
    let mut out = Vec::new();
    for ch in syntax::named_children(block) {
        lower_py_stmt(ch, source, defined, &mut out);
    }
    out
}

fn lower_py_stmt(node: Node, source: &str, defined: &mut BTreeSet<String>, out: &mut Vec<CirStmt>) {
    match node.kind() {
        "expression_statement" => {
            for ch in syntax::named_children(node) {
                match ch.kind() {
                    "assignment" | "augmented_assignment" => {
                        lower_py_assign(ch, source, defined, out);
                    }
                    "string" => {} // skip docstrings cleanly
                    _ => out.push(CirStmt::ExprStmt(lower_py_expr(ch, source))),
                }
            }
        }
        "return_statement" => {
            let val = syntax::named_children(node)
                .into_iter()
                .next()
                .map(|n| lower_py_expr(n, source));
            out.push(CirStmt::Return(val));
        }
        "if_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_py_expr(c, source));
            let then_body = node
                .child_by_field_name("consequence")
                .map(|b| lower_py_block(b, source, defined))
                .unwrap_or_default();
            let mut else_body = Vec::new();
            for alt in syntax::named_children(node) {
                if alt.kind() == "elif_clause" {
                    let econd = alt
                        .child_by_field_name("condition")
                        .map_or(CirExpr::BoolLit(true), |c| lower_py_expr(c, source));
                    let ethen = alt
                        .child_by_field_name("consequence")
                        .map(|b| lower_py_block(b, source, defined))
                        .unwrap_or_default();
                    else_body.push(CirStmt::If {
                        cond: econd,
                        then_body: ethen,
                        else_body: Vec::new(),
                    });
                } else if alt.kind() == "else_clause" {
                    if let Some(eb) = alt.child_by_field_name("body") {
                        else_body.extend(lower_py_block(eb, source, defined));
                    }
                }
            }
            out.push(CirStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        "while_statement" => {
            let cond = node
                .child_by_field_name("condition")
                .map_or(CirExpr::BoolLit(true), |c| lower_py_expr(c, source));
            let body = node
                .child_by_field_name("body")
                .map(|b| lower_py_block(b, source, defined))
                .unwrap_or_default();
            out.push(CirStmt::While { cond, body });
        }
        "for_statement" => {
            let var = node
                .child_by_field_name("left")
                .map_or_else(|| "i".into(), |l| syntax::text(l, source).trim().to_string());
            let right_node = node.child_by_field_name("right");
            let mut range_bounds: Option<(CirExpr, CirExpr)> = None;
            if let Some(rn) = right_node
                && rn.kind() == "call"
                && rn
                    .child_by_field_name("function")
                    .is_some_and(|f| syntax::text(f, source).trim() == "range")
                && let Some(args_n) = rn.child_by_field_name("arguments")
            {
                let args: Vec<Node> = syntax::named_children(args_n);
                if args.len() == 1 {
                    range_bounds = Some((CirExpr::IntLit(0), lower_py_expr(args[0], source)));
                } else if args.len() >= 2 {
                    range_bounds =
                        Some((lower_py_expr(args[0], source), lower_py_expr(args[1], source)));
                }
            }
            if let Some((start_e, end_e)) = range_bounds {
                out.push(emit_var_assign(defined, var.clone(), None, start_e));
                let mut body = node
                    .child_by_field_name("body")
                    .map(|b| lower_py_block(b, source, defined))
                    .unwrap_or_default();
                body.push(CirStmt::Assign {
                    target: var.clone(),
                    value: CirExpr::Binary {
                        left: Box::new(CirExpr::Ident(var.clone())),
                        op: "+".into(),
                        right: Box::new(CirExpr::IntLit(1)),
                    },
                });
                out.push(CirStmt::While {
                    cond: CirExpr::Binary {
                        left: Box::new(CirExpr::Ident(var)),
                        op: "<".into(),
                        right: Box::new(end_e),
                    },
                    body,
                });
            } else {
                defined.insert(var.clone());
                let iter_expr = right_node.map_or(CirExpr::ListLit(vec![]), |r| lower_py_expr(r, source));
                let body = node
                    .child_by_field_name("body")
                    .map(|b| lower_py_block(b, source, defined))
                    .unwrap_or_default();
                out.push(CirStmt::ForIn {
                    var,
                    iter: iter_expr,
                    body,
                });
            }
        }
        "break_statement" => out.push(CirStmt::Break),
        "continue_statement" => out.push(CirStmt::Continue),
        "pass_statement" => {}
        "comment" => {}
        _ => {
            let line_txt = syntax::text(node, source).lines().next().unwrap_or("").trim();
            if !line_txt.is_empty() {
                out.push(CirStmt::Comment(format!("[py:{}] {line_txt}", node.kind())));
            }
        }
    }
}

fn lower_py_assign(
    node: Node,
    source: &str,
    defined: &mut BTreeSet<String>,
    out: &mut Vec<CirStmt>,
) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    let Some(right) = node.child_by_field_name("right") else {
        return;
    };
    let mut val = lower_py_expr(right, source);

    if node.kind() == "augmented_assignment" {
        let op = node
            .child_by_field_name("operator")
            .map_or("+", |o| syntax::text(o, source).trim_end_matches('='))
            .trim()
            .to_string();
        let lhs_expr = lower_py_expr(left, source);
        val = CirExpr::Binary {
            left: Box::new(lhs_expr),
            op,
            right: Box::new(val),
        };
    }

    let ty = node
        .child_by_field_name("type")
        .map(|t| map_source_type(Lang::Python, syntax::text(t, source)));

    match left.kind() {
        "identifier" => {
            let name = syntax::text(left, source).trim().to_string();
            out.push(emit_var_assign(defined, name, ty, val));
        }
        "attribute" => {
            if let (Some(obj), Some(attr)) = (
                left.child_by_field_name("object"),
                left.child_by_field_name("attribute"),
            ) {
                out.push(CirStmt::FieldAssign {
                    object: lower_py_expr(obj, source),
                    field: syntax::text(attr, source).trim().to_string(),
                    value: val,
                });
            }
        }
        "subscript" => {
            if let (Some(obj), Some(idx)) = (
                left.child_by_field_name("value"),
                left.child_by_field_name("subscript"),
            ) {
                out.push(CirStmt::IndexAssign {
                    object: lower_py_expr(obj, source),
                    index: lower_py_expr(idx, source),
                    value: val,
                });
            }
        }
        _ => out.push(CirStmt::Comment(format!(
            "unlowered assign `{}`",
            syntax::text(node, source).trim()
        ))),
    }
}

fn lower_py_expr(node: Node, source: &str) -> CirExpr {
    match node.kind() {
        "integer" => syntax::text(node, source)
            .trim()
            .parse::<i64>()
            .map(CirExpr::IntLit)
            .unwrap_or_else(|_| CirExpr::Raw(syntax::text(node, source).trim().into())),
        "float" => CirExpr::FloatLit(syntax::text(node, source).trim().into()),
        "true" => CirExpr::BoolLit(true),
        "false" => CirExpr::BoolLit(false),
        "none" => CirExpr::NoneLit,
        "identifier" => CirExpr::Ident(syntax::text(node, source).trim().into()),
        "string" => {
            let raw = syntax::text(node, source).trim();
            if let Some(inner) = strip_py_quotes(raw) {
                CirExpr::StrLit(inner.to_string())
            } else {
                CirExpr::Raw(raw.into())
            }
        }
        "parenthesized_expression" => syntax::named_children(node)
            .into_iter()
            .next()
            .map_or_else(|| CirExpr::IntLit(0), |c| lower_py_expr(c, source)),
        "binary_operator" | "comparison_operator" | "boolean_operator" => {
            let children = syntax::named_children(node);
            if children.len() >= 2 {
                let left = lower_py_expr(children[0], source);
                let right = lower_py_expr(children[children.len() - 1], source);
                let op = node
                    .child_by_field_name("operators")
                    .or_else(|| node.child_by_field_name("operator"))
                    .map(|o| syntax::text(o, source).trim().to_string())
                    .unwrap_or_else(|| extract_mid_op(node, children[0], children[1], source));
                let cl_op = if op == "//" { "/" } else { op.as_str() };
                CirExpr::Binary {
                    left: Box::new(left),
                    op: cl_op.to_string(),
                    right: Box::new(right),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "unary_operator" | "not_operator" => {
            let children = syntax::named_children(node);
            let op = if node.kind() == "not_operator" {
                "not ".to_string()
            } else {
                "-" .to_string()
            };
            children
                .into_iter()
                .last()
                .map_or(CirExpr::IntLit(0), |c| CirExpr::Unary {
                    op,
                    expr: Box::new(lower_py_expr(c, source)),
                })
        }
        "attribute" => {
            if let (Some(obj), Some(attr)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("attribute"),
            ) {
                CirExpr::FieldAccess {
                    object: Box::new(lower_py_expr(obj, source)),
                    field: syntax::text(attr, source).trim().into(),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "subscript" => {
            if let (Some(obj), Some(idx)) = (
                node.child_by_field_name("value"),
                node.child_by_field_name("subscript"),
            ) {
                CirExpr::Index {
                    object: Box::new(lower_py_expr(obj, source)),
                    index: Box::new(lower_py_expr(idx, source)),
                }
            } else {
                CirExpr::Raw(syntax::text(node, source).trim().into())
            }
        }
        "list" => {
            let items = syntax::named_children(node)
                .into_iter()
                .map(|c| lower_py_expr(c, source))
                .collect();
            CirExpr::ListLit(items)
        }
        "call" => lower_py_call(node, source),
        _ => CirExpr::Raw(syntax::text(node, source).trim().into()),
    }
}

fn lower_py_call(node: Node, source: &str) -> CirExpr {
    let Some(func) = node.child_by_field_name("function") else {
        return CirExpr::Raw(syntax::text(node, source).trim().into());
    };
    let args: Vec<CirExpr> = node
        .child_by_field_name("arguments")
        .map(|a| {
            syntax::named_children(a)
                .into_iter()
                .map(|c| lower_py_expr(c, source))
                .collect()
        })
        .unwrap_or_default();

    let fn_txt = syntax::text(func, source).trim();
    match fn_txt {
        "print" if args.len() == 1 => {
            return CirExpr::Raw(format!("put {}", crate::emit_cl::emit_expr(&args[0])));
        }
        "len" if args.len() == 1 => {
            return CirExpr::Call {
                callee: "list_size".into(),
                args,
            };
        }
        "int" if args.len() == 1 => return args[0].clone(),
        "str" if args.len() == 1 => {
            return CirExpr::Call {
                callee: "to_text".into(),
                args,
            };
        }
        _ => {}
    }

    if func.kind() == "attribute"
        && let (Some(obj), Some(attr)) = (
            func.child_by_field_name("object"),
            func.child_by_field_name("attribute"),
        )
    {
        let m = syntax::text(attr, source).trim();
        let recv = lower_py_expr(obj, source);
        if m == "append" && args.len() == 1 {
            return CirExpr::Call {
                callee: "list_push".into(),
                args: vec![recv, args[0].clone()],
            };
        }
        return CirExpr::MethodCall {
            object: Box::new(recv),
            method: m.into(),
            args,
        };
    }

    CirExpr::Call {
        callee: fn_txt.into(),
        args,
    }
}

fn extract_mid_op(parent: Node, left: Node, right: Node, source: &str) -> String {
    let start = left.end_byte();
    let end = right.start_byte();
    if start <= end && end <= source.len() {
        source[start..end].trim().to_string()
    } else {
        let _ = parent;
        "+".into()
    }
}

fn strip_py_quotes(raw: &str) -> Option<&str> {
    for q in ["\"\"\"", "'''", "\"", "'"] {
        if raw.starts_with(q) && raw.ends_with(q) && raw.len() >= q.len() * 2 {
            return Some(&raw[q.len()..raw.len() - q.len()]);
        }
    }
    None
}

fn infer_expr_type(raw: &str) -> CirType {
    let t = raw.trim();
    if t.starts_with('"') || t.starts_with('\'') {
        CirType::Str
    } else if t == "True" || t == "False" {
        CirType::Bool
    } else if t.contains('.') && t.parse::<f64>().is_ok() {
        CirType::Float
    } else {
        CirType::Int
    }
}
