//! Code generation for the Pure Cluster (`.cl`) Track 1 target (`--target cluster`).
//!
//! Scaffolds:
//! - `cl.toml`: package manifest with resolved `std/*` and `packages/*` dependencies
//! - `src/port.cl`: typed pure Cluster function/model stubs
//! - `src/abi.cl`: C-ABI JSON dispatcher (`cluster_anything_call`) compiled via `cl build --shared`
//! - `include/<lib>.h`: C ABI header for C/C++/Go/Ruby/PHP/C# callers
//! - `python/<lib>/__init__.py`: Python `ctypes` wrapper compatible with `harness_py::diff` & `bench`

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::bridge::{Manifest, RType, param_type};
use crate::lang::Lang;
use crate::modules::{ResolutionStatus, ScanReport};

/// Map a normalized bridge `RType` to its Cluster type name.
pub fn cl_type(ty: &RType) -> &'static str {
    match ty {
        RType::Int => "int",
        RType::F64 => "float",
        RType::Bool => "bool",
        RType::Str => "string",
        RType::Unit => "int",
        RType::Bytes | RType::Vec(_) | RType::Opt(_) | RType::Json => "string",
    }
}

/// Sanitize a source function/parameter identifier to a valid Cluster identifier.
pub fn cl_ident(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    let clean = clean.trim_start_matches('_');
    let base = if clean.is_empty() {
        "arg".to_string()
    } else if clean.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("p_{clean}")
    } else {
        clean.to_string()
    };
    match base.as_str() {
        "fn" | "let" | "if" | "else" | "elif" | "while" | "for" | "in" | "return"
        | "import" | "model" | "enum" | "match" | "break" | "continue" | "true"
        | "false" | "and" | "or" | "not" | "self" | "ptr" | "int" | "float"
        | "string" | "bool" => format!("v_{base}"),
        _ => base,
    }
}

fn default_return_expr(ty: &RType) -> &'static str {
    match ty {
        RType::Int => "0",
        RType::F64 => "0.0",
        RType::Bool => "false",
        RType::Str => "\"PORT_UNIMPLEMENTED\"",
        RType::Unit => "0",
        RType::Bytes | RType::Vec(_) | RType::Opt(_) | RType::Json => "\"null\"",
    }
}

/// Emit `cl.toml` for a pure-Cluster migration unit.
pub fn cl_toml(m: &Manifest, scan: Option<&ScanReport>) -> String {
    let mut out = format!(
        "[package]\n\
         name = \"{}\"\n\
         version = \"0.1.0\"\n\
         edition = \"2026\"\n\
         entry = \"src/port.cl\"\n\
         abi_entry = \"src/abi.cl\"\n\
         license = \"MIT OR Apache-2.0\"\n\
         \n\
         [dependencies]\n",
        m.crate_name
    );
    let mut wrote_dep = false;
    if let Some(s) = scan {
        let mut seen = BTreeSet::new();
        for e in &s.entries {
            if e.status == ResolutionStatus::Std && seen.insert(e.target.clone()) {
                let _ = writeln!(out, "{} = {{ std = true }}", e.target.trim_start_matches("std/"));
                wrote_dep = true;
            } else if e.status == ResolutionStatus::Package
                && let Some(p) = &e.path
                && seen.insert(e.package_name.clone())
            {
                let _ = writeln!(out, "{} = {{ path = \"{}\" }}", e.package_name, p.display());
                wrote_dep = true;
            }
        }
    }
    if !wrote_dep {
        out.push_str("json = { std = true }\n");
        out.push_str("sysutil = { std = true }\n");
    }
    out
}

/// Emit `src/port.cl` with typed Cluster stubs and resolved `std/` + `packages/` imports.
pub fn port_cl(m: &Manifest, scan: Option<&ScanReport>) -> String {
    let mut out = format!(
        "// Pure Cluster (`.cl`) migration unit for `{}` ({})\n\
         // Implement each function below, replacing the PORT_UNIMPLEMENTED stub return values,\n\
         // then run: cluster-anything build <dir> && cluster-anything diff <dir> && cluster-anything gate <dir>\n\n",
        m.unit,
        m.language.name()
    );

    let mut imports = BTreeSet::new();
    imports.insert("std/sysutil".to_string());
    if let Some(s) = scan {
        for e in &s.entries {
            match e.status {
                ResolutionStatus::Std => {
                    if e.target != "std/sysutil" {
                        imports.insert(e.target.clone());
                    }
                }
                ResolutionStatus::Package => {
                    if let Some(p) = &e.path {
                        let entry = p.join("src").join(format!("{}.cl", e.mod_ident));
                        if entry.exists() {
                            imports.insert(entry.to_string_lossy().into_owned());
                        }
                    }
                }
                ResolutionStatus::Missing => {
                    let _ = writeln!(
                        out,
                        "// NOTE: Missing package `{}` -> run `cluster-anything modules ensure --pkg {}`",
                        e.package_name, e.raw_dep
                    );
                }
            }
        }
    }
    for imp in &imports {
        let _ = writeln!(out, "import \"{imp}\"");
    }
    out.push('\n');

    for f in &m.exports {
        let fn_name = cl_ident(&f.name);
        let ret_ty = RType::from_ts(&f.returns);
        let params: Vec<String> = f
            .params
            .iter()
            .map(|p| {
                let pt = param_type(p);
                format!("{}: {}", cl_ident(&p.name), cl_type(&pt))
            })
            .collect();
        let ret_sig = if matches!(ret_ty, RType::Unit) {
            String::new()
        } else {
            format!(" -> {}", cl_type(&ret_ty))
        };
        let _ = writeln!(out, "fn {fn_name}({}){ret_sig}:", params.join(", "));
        if matches!(ret_ty, RType::Unit) {
            out.push_str("    // PORT_UNIMPLEMENTED\n    return\n\n");
        } else {
            let _ = writeln!(
                out,
                "    // PORT_UNIMPLEMENTED\n    return {}\n",
                default_return_expr(&ret_ty)
            );
        }
    }

    for c in &m.classes {
        let cls_name = cl_ident(&c.name);
        let _ = writeln!(out, "model {cls_name}:");
        out.push_str("    _handle: int := 0\n\n");
        let ctor_params: Vec<String> = c
            .constructor
            .iter()
            .map(|p| format!("{}: {}", cl_ident(&p.name), cl_type(&param_type(p))))
            .collect();
        let _ = writeln!(
            out,
            "fn new_{cls_name}({}) -> {cls_name}:",
            ctor_params.join(", ")
        );
        out.push_str("    // PORT_UNIMPLEMENTED\n");
        let _ = writeln!(out, "    return {cls_name}(0)\n");
        for meth in &c.methods {
            let mname = format!("{cls_name}_{}", cl_ident(&meth.name));
            let mut mparams = vec![format!("self_obj: {cls_name}")];
            for p in &meth.params {
                mparams.push(format!("{}: {}", cl_ident(&p.name), cl_type(&param_type(p))));
            }
            let rty = RType::from_ts(&meth.returns);
            let rsig = if matches!(rty, RType::Unit) {
                String::new()
            } else {
                format!(" -> {}", cl_type(&rty))
            };
            let _ = writeln!(out, "fn {mname}({}){rsig}:", mparams.join(", "));
            if matches!(rty, RType::Unit) {
                out.push_str("    // PORT_UNIMPLEMENTED\n    return\n\n");
            } else {
                let _ = writeln!(
                    out,
                    "    // PORT_UNIMPLEMENTED\n    return {}\n",
                    default_return_expr(&rty)
                );
            }
        }
    }

    out
}

/// Emit `src/abi.cl`: C-ABI JSON bridge over `src/port.cl`.
pub fn abi_cl(m: &Manifest) -> String {
    let mut out = format!(
"// Auto-generated Cluster C-ABI dispatcher for `{}`.
// Regenerate with `cluster-anything refresh`; compile with `cl build src/abi.cl --shared -O2`.

import \"std/json\"
import \"port\"

fn _abi_as_float(doc: JsonDoc, nid: int) -> float:
    k := doc.kind(nid)
    if k == JSON_INT:
        return to_float(doc.as_int(nid))
    if k == JSON_FLOAT:
        return to_float(doc.as_str(nid))
    if k == JSON_OBJECT:
        tag := doc.get_str(nid, \"$num\", \"\")
        if tag == \"-0\":
            return -0.0
        fl := doc.get_str(nid, \"$float\", \"\")
        if string_length(fl) > 0:
            return to_float(fl)
    return 0.0

fn _abi_as_bool(doc: JsonDoc, nid: int) -> bool:
    k := doc.kind(nid)
    if k == JSON_BOOL:
        if doc.as_int(nid) != 0:
            return true
        return false
    if k == JSON_INT:
        if doc.as_int(nid) != 0:
            return true
        return false
    return false

fn _abi_as_json(doc: JsonDoc, nid: int) -> string:
    if nid < 0:
        return \"null\"
    if doc.kind(nid) == JSON_STRING:
        return doc.as_str(nid)
    return doc.to_json(nid)

fn cluster_anything_abi_version() -> int:
    return 1

fn cluster_anything_free(_p: ptr):
    return
",
        m.unit
    );

    let mut dispatch = String::new();
    for f in &m.exports {
        let fn_name = cl_ident(&f.name);
        let helper = format!("_abi_fn_{fn_name}");
        let ret_ty = RType::from_ts(&f.returns);
        let _ = writeln!(out, "fn {helper}(doc: JsonDoc) -> ptr:");
        let mut call_args = Vec::new();
        for (idx, p) in f.params.iter().enumerate() {
            let p_ty = param_type(p);
            let var = format!("arg_{idx}");
            call_args.push(var.clone());
            match p_ty {
                RType::Int => {
                    let _ = writeln!(out, "    {var} := doc.as_int(doc.at(0, {idx}))");
                }
                RType::F64 => {
                    let _ = writeln!(out, "    {var} := _abi_as_float(doc, doc.at(0, {idx}))");
                }
                RType::Bool => {
                    let _ = writeln!(out, "    {var} := _abi_as_bool(doc, doc.at(0, {idx}))");
                }
                RType::Str => {
                    let _ = writeln!(out, "    {var} := doc.as_str(doc.at(0, {idx}))");
                }
                _ => {
                    let _ = writeln!(out, "    {var} := _abi_as_json(doc, doc.at(0, {idx}))");
                }
            }
        }
        let call = format!("{fn_name}({})", call_args.join(", "));
        match ret_ty {
            RType::Unit => {
                let _ = writeln!(out, "    {call}");
                out.push_str("    return str_cstr(\"{\\\"ok\\\":null}\")\n\n");
            }
            RType::Str => {
                let _ = writeln!(out, "    res := {call}");
                out.push_str(
                    "    return str_cstr(\"{\\\"ok\\\":\" + json_quote(res) + \"}\")\n\n",
                );
            }
            RType::Int | RType::F64 => {
                let _ = writeln!(out, "    res := {call}");
                out.push_str(
                    "    return str_cstr(\"{\\\"ok\\\":\" + to_text(res) + \"}\")\n\n",
                );
            }
            RType::Bool => {
                let _ = writeln!(out, "    res := {call}");
                out.push_str("    if res:\n");
                out.push_str("        return str_cstr(\"{\\\"ok\\\":true}\")\n");
                out.push_str("    return str_cstr(\"{\\\"ok\\\":false}\")\n\n");
            }
            _ => {
                let _ = writeln!(out, "    res := {call}");
                out.push_str("    if string_length(res) == 0:\n");
                out.push_str("        return str_cstr(\"{\\\"ok\\\":null}\")\n");
                out.push_str("    b0 := byte_at(res, 0)\n");
                out.push_str("    if b0 == 123 or b0 == 91:\n");
                out.push_str("        return str_cstr(\"{\\\"ok\\\":\" + res + \"}\")\n");
                out.push_str(
                    "    return str_cstr(\"{\\\"ok\\\":\" + json_quote(res) + \"}\")\n\n",
                );
            }
        }
        let _ = writeln!(dispatch, "    if fn_name == \"{}\":", f.name);
        let _ = writeln!(dispatch, "        return {helper}(doc)");
    }

    out.push_str(
        "fn cluster_anything_call(name_ptr: ptr, args_ptr: ptr) -> ptr:\n\
         \x20   fn_name := cstr_to_str(name_ptr)\n\
         \x20   raw := cstr_to_str(args_ptr)\n\
         \x20   doc := json_parse(raw)\n\
         \x20   if doc.ok == 0:\n\
         \x20       return str_cstr(\"{\\\"error\\\":\\\"ValueError: invalid JSON args\\\"}\")\n",
    );
    out.push_str(&dispatch);
    out.push_str("    return str_cstr(\"{\\\"error\\\":\\\"AttributeError: unknown export \\\"\" + fn_name + \"\\\"}\")\n");
    out
}

/// Emit `include/<lib>.h` C ABI header for C/Go/Ruby/PHP callers.
pub fn header_h(m: &Manifest) -> String {
    let guard = format!("CLUSTER_ANYTHING_{}_H", m.lib_name().to_uppercase());
    format!(
        "#ifndef {guard}\n\
         #define {guard}\n\n\
         #ifdef __cplusplus\n\
         extern \"C\" {{\n\
         #endif\n\n\
         int cluster_anything_abi_version(void);\n\
         const char *cluster_anything_call(const char *name, const char *args_json);\n\
         void cluster_anything_free(const char *ptr);\n\n\
         #ifdef __cplusplus\n\
         }}\n\
         #endif\n\n\
         #endif /* {guard} */\n"
    )
}

/// Emit `python/<lib>/__init__.py` ctypes wrapper matching Python signatures & JSON markers.
pub fn python_wrapper(m: &Manifest) -> String {
    let lib = m.lib_name();
    let mut defs = String::new();
    for f in &m.exports {
        let mut params = Vec::new();
        let mut pack = Vec::new();
        for p in &f.params {
            let pname = &p.name;
            if p.optional {
                params.push(format!("{pname}=None"));
            } else {
                params.push(pname.clone());
            }
            pack.push(pname.clone());
        }
        let _ = writeln!(
            defs,
            "def {name}({sig}):\n    return _call({name:?}, [{args}])\n",
            name = f.name,
            sig = params.join(", "),
            args = pack.join(", "),
        );
    }

    format!(
        r#"# Pure Cluster (.cl) ctypes bridge generated by cluster-anything for `{unit}`.

import ctypes
import json
import math
import os
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))
_MODE = os.environ.get("CLUSTER_ANYTHING_MODE") or os.environ.get("RUST_ANYTHING_MODE") or "new"

_EXCEPTIONS = {{
    "ValueError": ValueError,
    "TypeError": TypeError,
    "KeyError": KeyError,
    "IndexError": IndexError,
    "OverflowError": OverflowError,
    "ZeroDivisionError": ZeroDivisionError,
    "AttributeError": AttributeError,
    "RuntimeError": RuntimeError,
    "NotImplementedError": NotImplementedError,
    "LookupError": LookupError,
    "ArithmeticError": ArithmeticError,
    "UnicodeError": UnicodeError,
}}


def _find_shared_lib():
    names = ["lib{lib}.so", "lib{lib}.dylib", "{lib}.dll"]
    roots = [_HERE, os.path.abspath(os.path.join(_HERE, "..", "..", "build"))]
    for r in roots:
        for n in names:
            p = os.path.join(r, n)
            if os.path.exists(p):
                return p
    raise FileNotFoundError(f"built Cluster shared library for '{lib}' not found; run `cluster-anything build`")


_LIB = ctypes.CDLL(_find_shared_lib())
_LIB.cluster_anything_call.argtypes = [ctypes.c_char_p, ctypes.c_char_p]
_LIB.cluster_anything_call.restype = ctypes.c_char_p


def _enc(v):
    if isinstance(v, float):
        if math.isnan(v):
            return {{"$num": "NaN"}}
        if math.isinf(v):
            return {{"$num": "Infinity" if v > 0 else "-Infinity"}}
        if v == 0.0 and math.copysign(1.0, v) < 0:
            return {{"$num": "-0"}}
        return v
    if isinstance(v, list):
        return [_enc(x) for x in v]
    if isinstance(v, tuple):
        return [_enc(x) for x in v]
    if isinstance(v, dict):
        return {{str(k): _enc(val) for k, val in v.items()}}
    return v


def _call(name, args):
    payload = json.dumps(_enc(args), ensure_ascii=False).encode("utf-8")
    raw = _LIB.cluster_anything_call(name.encode("utf-8"), payload)
    data = json.loads(raw.decode("utf-8"))
    if "error" in data:
        msg = str(data["error"])
        kind, _, text = msg.partition(": ")
        exc = _EXCEPTIONS.get(kind, ValueError)
        raise exc(text or msg)
    return data.get("ok")


{defs}
"#,
        unit = m.unit,
        lib = lib,
        defs = defs
    )
}

/// Emit `index.cjs` / language marker for non-Python units so shared library path is exposed cleanly.
pub fn readme_cl(m: &Manifest) -> String {
    let fns: String = m
        .exports
        .iter()
        .map(|f| format!("- `{}` (`{}:{}`)\n", f.name, f.file, f.line))
        .collect();
    let prefix = if m.language == Lang::Python {
        format!(
            "Python wrapper at `python/{}/__init__.py` calls `build/lib{}.so` over C ABI.",
            m.lib_name(),
            m.lib_name()
        )
    } else {
        format!(
            "Shared library compiled to `build/lib{}.so` with C ABI header `include/{}.h`.",
            m.lib_name(),
            m.lib_name()
        )
    };
    format!(
        "# {name}\n\n\
         Pure Cluster (`.cl`) port of `{unit}` ({lang}).\n\n\
         {prefix}\n\n\
         ## Exports\n\n\
         {fns}\n\
         ## Commands\n\n\
         ```sh\n\
         cluster-anything record .\n\
         cluster-anything build .\n\
         cluster-anything diff .\n\
         cluster-anything gate .\n\
         ```\n",
        name = m.crate_name,
        unit = m.unit,
        lang = m.language.name(),
        prefix = prefix,
        fns = fns
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{Allocator, Kind};
    use crate::ts::exports::{ExportedFn, Param};

    fn sample_manifest() -> Manifest {
        Manifest {
            schema: crate::bridge::SCHEMA.into(),
            root: std::path::PathBuf::from("."),
            root_written: None,
            unit: "math_ops.py".into(),
            language: Lang::Python,
            kind: Kind::Cluster,
            crate_name: "math-ops-cl".into(),
            exports: vec![
                ExportedFn {
                    name: "add_ints".into(),
                    params: vec![
                        Param {
                            name: "a".into(),
                            ts_type: "int".into(),
                            optional: false,
                            rest: false,
                            default: None,
                            keyword_only: false,
                            native_type: None,
                        },
                        Param {
                            name: "b".into(),
                            ts_type: "int".into(),
                            optional: false,
                            rest: false,
                            default: None,
                            keyword_only: false,
                            native_type: None,
                        },
                    ],
                    returns: "int".into(),
                    is_async: false,
                    is_generator: false,
                    type_params: vec![],
                    uses_instanceof: false,
                    blocker: None,
                    file: "math_ops.py".into(),
                    line: 1,
                    native_return: None,
                    prototype: None,
                },
                ExportedFn {
                    name: "greet".into(),
                    params: vec![Param {
                        name: "name".into(),
                        ts_type: "string".into(),
                        optional: false,
                        rest: false,
                        default: None,
                        keyword_only: false,
                        native_type: None,
                    }],
                    returns: "string".into(),
                    is_async: false,
                    is_generator: false,
                    type_params: vec![],
                    uses_instanceof: false,
                    blocker: None,
                    file: "math_ops.py".into(),
                    line: 4,
                    native_return: None,
                    prototype: None,
                },
            ],
            classes: vec![],
            js_only: vec![],
            batches: vec![],
            allocator: Allocator::default(),
            float_tolerance: None,
            ignore_key_order: false,
        }
    }

    #[test]
    fn generates_valid_cluster_bridge_files() {
        let m = sample_manifest();
        let port = port_cl(&m, None);
        let abi = abi_cl(&m);
        let toml = cl_toml(&m, None);
        let py = python_wrapper(&m);
        assert!(port.contains("fn add_ints(a: int, b: int) -> int:"));
        assert!(port.contains("fn greet(name: string) -> string:"));
        assert!(abi.contains("fn cluster_anything_call(name_ptr: ptr, args_ptr: ptr) -> ptr:"));
        assert!(toml.contains("entry = \"src/port.cl\""));
        assert!(py.contains("def add_ints(a, b):"));

        let cl = crate::modules::default_cl_bin();
        if cl.exists() {
            let tmp = crate::app::temp_dir("codegen-cl-check").unwrap();
            std::fs::create_dir_all(tmp.join("src")).unwrap();
            std::fs::write(tmp.join("src/port.cl"), &port).unwrap();
            std::fs::write(tmp.join("src/abi.cl"), &abi).unwrap();
            let out = std::process::Command::new(&cl)
                .arg("check")
                .arg(tmp.join("src/abi.cl"))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "cl check src/abi.cl failed:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let so = tmp.join("libtest.so");
            let built = std::process::Command::new(&cl)
                .arg("build")
                .arg(tmp.join("src/abi.cl"))
                .arg("--shared")
                .arg("-O2")
                .arg("-o")
                .arg(&so)
                .output()
                .unwrap();
            assert!(
                built.status.success() && so.exists(),
                "cl build --shared failed:\n{}\n{}",
                String::from_utf8_lossy(&built.stdout),
                String::from_utf8_lossy(&built.stderr)
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
}
