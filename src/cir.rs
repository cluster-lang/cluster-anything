//! Canonical Migration IR (`CIR`): language-neutral typed representation & wave planner.
//!
//! Normalizes Python, C, C++, and Rust parsed structures (`RepoUsageProfile`) into typed Cluster
//! modules (`model`, `enum`, `contract`, `fn`, `const`, ownership, error semantics) ordered in a
//! bottom-up topological dependency wave plan.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::lang::Lang;
use crate::lang::usage::{ExternalDepUsage, RepoUsageProfile};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CirOwnership {
    Owned,
    Ref,
    MutRef,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CirType {
    #[default]
    Void,
    Int,
    I32,
    I64,
    U64,
    Float,
    Bool,
    Str,
    Bytes,
    Ptr(Box<CirType>),
    Vector(Box<CirType>),
    Dict(Box<CirType>, Box<CirType>),
    Set(Box<CirType>),
    Option(Box<CirType>),
    Result(Box<CirType>, Box<CirType>),
    Named(String),
}

impl CirType {
    /// Render canonical Cluster syntax type string.
    pub fn to_cl_type(&self) -> String {
        match self {
            Self::Void => String::new(),
            Self::Int => "int".into(),
            Self::I32 => "i32".into(),
            Self::I64 => "i64".into(),
            Self::U64 => "u64".into(),
            Self::Float => "float".into(),
            Self::Bool => "bool".into(),
            Self::Str => "string".into(),
            Self::Bytes => "vector[u8]".into(),
            Self::Ptr(_) => "ptr".into(),
            Self::Vector(inner) => format!("vector[{}]", inner.to_cl_type()),
            Self::Dict(k, v) => format!("dict[{}, {}]", k.to_cl_type(), v.to_cl_type()),
            Self::Set(inner) => format!("set[{}]", inner.to_cl_type()),
            Self::Option(inner) => format!("Option[{}]", inner.to_cl_type()),
            Self::Result(ok, err) => format!("Result[{}, {}]", ok.to_cl_type(), err.to_cl_type()),
            Self::Named(n) => sanitize_cl_type_name(n),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirConst {
    pub name: String,
    pub ty: CirType,
    pub value_expr: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirField {
    pub name: String,
    pub ty: CirType,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirStruct {
    pub name: String,
    pub type_params: Vec<String>,
    pub bases: Vec<String>,
    pub fields: Vec<CirField>,
    pub has_drop: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirEnumVariant {
    pub name: String,
    pub fields: Vec<CirField>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirEnum {
    pub name: String,
    pub variants: Vec<CirEnumVariant>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirContract {
    pub name: String,
    pub methods: Vec<CirFn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirImpl {
    pub struct_name: String,
    pub contract_name: Option<String>,
    pub type_params: Vec<String>,
    pub methods: Vec<CirFn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirMatchArm {
    pub pattern: String,
    pub body: Vec<CirStmt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CirStmt {
    Comment(String),
    Let {
        name: String,
        ty: Option<CirType>,
        value: CirExpr,
    },
    Assign {
        target: String,
        value: CirExpr,
    },
    FieldAssign {
        object: CirExpr,
        field: String,
        value: CirExpr,
    },
    IndexAssign {
        object: CirExpr,
        index: CirExpr,
        value: CirExpr,
    },
    If {
        cond: CirExpr,
        then_body: Vec<CirStmt>,
        else_body: Vec<CirStmt>,
    },
    While {
        cond: CirExpr,
        body: Vec<CirStmt>,
    },
    ForIn {
        var: String,
        iter: CirExpr,
        body: Vec<CirStmt>,
    },
    Match {
        expr: CirExpr,
        arms: Vec<CirMatchArm>,
    },
    Return(Option<CirExpr>),
    Break,
    Continue,
    UnsafeBlock(Vec<CirStmt>),
    ExprStmt(CirExpr),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CirExpr {
    IntLit(i64),
    FloatLit(String),
    StrLit(String),
    BoolLit(bool),
    NoneLit,
    Ident(String),
    Binary {
        left: Box<CirExpr>,
        op: String,
        right: Box<CirExpr>,
    },
    Unary {
        op: String,
        expr: Box<CirExpr>,
    },
    Call {
        callee: String,
        args: Vec<CirExpr>,
    },
    MethodCall {
        object: Box<CirExpr>,
        method: String,
        args: Vec<CirExpr>,
    },
    FieldAccess {
        object: Box<CirExpr>,
        field: String,
    },
    Index {
        object: Box<CirExpr>,
        index: Box<CirExpr>,
    },
    ListLit(Vec<CirExpr>),
    DictLit(Vec<(CirExpr, CirExpr)>),
    StructInit {
        name: String,
        fields: Vec<(String, CirExpr)>,
    },
    EnumInit {
        enum_name: String,
        variant: String,
        args: Vec<CirExpr>,
    },
    TryExpr(Box<CirExpr>),
    Raw(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirParam {
    pub name: String,
    pub ty: CirType,
    pub ownership: CirOwnership,
    pub default_expr: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirFn {
    pub name: String,
    pub source_file: String,
    pub line: u32,
    pub params: Vec<CirParam>,
    pub return_type: CirType,
    pub is_async: bool,
    pub type_params: Vec<String>,
    pub needs_unsafe: bool,
    pub raw_signature: Option<String>,
    pub stmts: Vec<CirStmt>,
    pub body_lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirModule {
    pub name: String,
    pub cluster_path: String,
    pub source_files: Vec<String>,
    pub std_imports: Vec<String>,
    pub pkg_imports: Vec<String>,
    pub local_imports: Vec<String>,
    pub constants: Vec<CirConst>,
    pub enums: Vec<CirEnum>,
    pub structs: Vec<CirStruct>,
    pub contracts: Vec<CirContract>,
    pub impls: Vec<CirImpl>,
    pub functions: Vec<CirFn>,
    pub has_main: bool,
    pub wave: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_override_cl: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CirWave {
    pub level: usize,
    pub modules: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CirProject {
    pub name: String,
    pub source_lang: Lang,
    pub modules: Vec<CirModule>,
    pub waves: Vec<CirWave>,
    pub external_deps: Vec<ExternalDepUsage>,
}

/// Map source-language type annotations into canonical `CirType`.
pub fn map_source_type(lang: Lang, raw: &str) -> CirType {
    let t = raw.trim();
    if t.is_empty() || t == "void" || t == "None" || t == "()" {
        return CirType::Void;
    }
    if t == "unknown" || t == "any" || t == "Any" || t == "object" {
        return CirType::Int;
    }
    let clean = t
        .trim_start_matches("const ")
        .trim_start_matches("mut ")
        .trim_start_matches("&mut ")
        .trim_start_matches('&')
        .trim();

    if clean == "bool" || clean == "boolean" || clean == "Boolean" || clean == "_Bool" {
        return CirType::Bool;
    }
    if matches!(
        clean,
        "str"
            | "String"
            | "string"
            | "CharSequence"
            | "&str"
            | "std::string"
            | "std::string_view"
            | "const char *"
            | "char*"
            | "char *"
    ) {
        return CirType::Str;
    }
    if matches!(
        clean,
        "number" | "float" | "double" | "Float" | "Double" | "f32" | "f64" | "float32" | "float64" | "float64_t"
    ) {
        return CirType::Float;
    }
    if matches!(
        clean,
        "int" | "isize" | "long" | "Integer" | "Long" | "rune" | "byte" | "ssize_t" | "ptrdiff_t" | "intptr_t"
    ) {
        return CirType::Int;
    }
    if matches!(clean, "i32" | "int8" | "int16" | "int32" | "int32_t" | "short" | "Short" | "Byte" | "int16_t" | "int8_t") {
        return CirType::I32;
    }
    if matches!(clean, "i64" | "int64" | "int64_t" | "long long") {
        return CirType::I64;
    }
    if matches!(clean, "u64" | "usize" | "uint" | "uint64" | "uintptr" | "size_t" | "uint64_t" | "unsigned long") {
        return CirType::U64;
    }
    if matches!(clean, "uint8" | "uint16" | "uint32") {
        return CirType::I32;
    }
    if matches!(clean, "bytes" | "bytearray" | "Vec<u8>" | "&[u8]" | "[]byte" | "byte[]") {
        return CirType::Bytes;
    }
    if clean.ends_with('*') || clean.starts_with('*') || clean.starts_with("void*") || clean.starts_with("void *") {
        return CirType::Ptr(Box::new(CirType::Int));
    }

    // Container unwrapping (Python list[T], Rust Vec<T>, C++ std::vector<T>, Java List<T>/T[], Go []T).
    if let Some(inner) = clean.strip_prefix("[]") {
        return CirType::Vector(Box::new(map_source_type(lang, inner)));
    }
    if let Some(inner) = clean.strip_suffix("[]") {
        return CirType::Vector(Box::new(map_source_type(lang, inner)));
    }
    for prefix in [
        "vector[",
        "Vec<",
        "list[",
        "List[",
        "List<",
        "ArrayList<",
        "LinkedList<",
        "Collection<",
        "std::vector<",
    ] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let close = if prefix.ends_with('[') { ']' } else { '>' };
            if let Some(inner) = rest.strip_suffix(close) {
                return CirType::Vector(Box::new(map_source_type(lang, inner)));
            }
        }
    }
    for prefix in ["set[", "Set[", "HashSet<", "BTreeSet<", "std::set<", "std::unordered_set<"] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let close = if prefix.ends_with('[') { ']' } else { '>' };
            if let Some(inner) = rest.strip_suffix(close) {
                return CirType::Set(Box::new(map_source_type(lang, inner)));
            }
        }
    }
    if let Some(rest) = clean.strip_prefix("map[") {
        if let Some((k, v)) = rest.split_once(']') {
            return CirType::Dict(
                Box::new(map_source_type(lang, k)),
                Box::new(map_source_type(lang, v)),
            );
        }
    }
    for prefix in [
        "dict[",
        "Dict[",
        "Map<",
        "HashMap<",
        "TreeMap<",
        "BTreeMap<",
        "std::map<",
        "std::unordered_map<",
    ] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let close = if prefix.ends_with('[') { ']' } else { '>' };
            if let Some(inner) = rest.strip_suffix(close) {
                if let Some((k, v)) = inner.split_once(',') {
                    return CirType::Dict(
                        Box::new(map_source_type(lang, k)),
                        Box::new(map_source_type(lang, v)),
                    );
                }
            }
        }
    }
    for prefix in ["Option<", "Optional[", "std::optional<"] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let close = if prefix.ends_with('[') { ']' } else { '>' };
            if let Some(inner) = rest.strip_suffix(close) {
                return CirType::Option(Box::new(map_source_type(lang, inner)));
            }
        }
    }
    if let Some(rest) = clean.strip_prefix("Result<") {
        if let Some(inner) = rest.strip_suffix('>') {
            if let Some((ok, err)) = inner.split_once(',') {
                return CirType::Result(
                    Box::new(map_source_type(lang, ok)),
                    Box::new(map_source_type(lang, err)),
                );
            }
        }
    }

    let tail = clean.rsplit("::").next().unwrap_or(clean);
    CirType::Named(tail.to_string())
}

pub fn infer_ownership(lang: Lang, raw_type: &str) -> CirOwnership {
    let t = raw_type.trim();
    if t.starts_with("&mut ") {
        return CirOwnership::MutRef;
    }
    if t.starts_with('&') && !t.starts_with("&str") {
        return CirOwnership::Ref;
    }
    if matches!(lang, Lang::C | Lang::Cpp) && t.contains('*') && !t.starts_with("const ") {
        return CirOwnership::MutRef;
    }
    CirOwnership::Owned
}

/// Convert a scanned `RepoUsageProfile` into a typed, wave-ordered `CirProject`.
pub fn build_cir_from_usage(root: &Path, usage: &RepoUsageProfile) -> CirProject {
    let proj_name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cluster_app")
        .to_string();

    let mut modules_by_key: BTreeMap<String, CirModule> = BTreeMap::new();

    for src_rel in &usage.source_files {
        let mod_name = canonical_module_name(src_rel);
        let entry = modules_by_key
            .entry(mod_name.clone())
            .or_insert_with(|| CirModule {
                name: mod_name.clone(),
                cluster_path: canonical_cluster_path(src_rel),
                source_files: Vec::new(),
                std_imports: Vec::new(),
                pkg_imports: Vec::new(),
                local_imports: usage
                    .local_imports
                    .get(src_rel)
                    .iter()
                    .flat_map(|v| v.iter())
                    .map(|imp| canonical_module_name(imp))
                    .filter(|m| m != &mod_name)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                constants: Vec::new(),
                enums: Vec::new(),
                structs: Vec::new(),
                contracts: Vec::new(),
                impls: Vec::new(),
                functions: Vec::new(),
                has_main: src_rel.ends_with("main.py")
                    || src_rel.ends_with("main.c")
                    || src_rel.ends_with("main.cpp")
                    || src_rel.ends_with("main.rs")
                    || src_rel.ends_with("Main.java")
                    || src_rel.ends_with("main.go"),
                wave: 0,
                raw_override_cl: None,
            });
        entry.source_files.push(src_rel.clone());
    }

    for cnst in &usage.constants {
        let mod_name = canonical_module_name(&cnst.file);
        if let Some(m) = modules_by_key.get_mut(&mod_name) {
            m.constants.push(CirConst {
                name: cnst.name.clone(),
                ty: map_source_type(usage.lang, &cnst.ty_hint),
                value_expr: cnst.value_expr.clone(),
            });
        }
    }

    for en in &usage.enums {
        let mod_name = canonical_module_name(&en.file);
        if let Some(m) = modules_by_key.get_mut(&mod_name) {
            m.enums.push(CirEnum {
                name: sanitize_cl_type_name(&en.name),
                variants: en
                    .variants
                    .iter()
                    .map(|v| CirEnumVariant {
                        name: v.clone(),
                        fields: Vec::new(),
                    })
                    .collect(),
            });
        }
    }

    for st in &usage.structs {
        let mod_name = canonical_module_name(&st.file);
        if let Some(m) = modules_by_key.get_mut(&mod_name) {
            m.structs.push(CirStruct {
                name: sanitize_cl_type_name(&st.name),
                type_params: st.type_params.clone(),
                bases: st.bases.clone(),
                fields: st
                    .fields
                    .iter()
                    .map(|f| CirField {
                        name: f.name.clone(),
                        ty: map_source_type(usage.lang, &f.ty),
                    })
                    .collect(),
                has_drop: false,
            });
        }
    }

    for func in &usage.functions {
        let mod_name = canonical_module_name(&func.file);
        let m = modules_by_key
            .entry(mod_name.clone())
            .or_insert_with(|| CirModule {
                name: mod_name.clone(),
                cluster_path: canonical_cluster_path(&func.file),
                source_files: vec![func.file.clone()],
                std_imports: Vec::new(),
                pkg_imports: Vec::new(),
                local_imports: Vec::new(),
                constants: Vec::new(),
                enums: Vec::new(),
                structs: Vec::new(),
                contracts: Vec::new(),
                impls: Vec::new(),
                functions: Vec::new(),
                has_main: func.name == "main",
                wave: 0,
                raw_override_cl: None,
            });
        let raw_ret = func
            .native_return
            .as_deref()
            .unwrap_or(&func.returns);
        let params: Vec<CirParam> = func
            .params
            .iter()
            .map(|p| {
                let raw_t = p.native_type.as_deref().unwrap_or(&p.ts_type);
                CirParam {
                    name: p.name.clone(),
                    ty: map_source_type(usage.lang, raw_t),
                    ownership: infer_ownership(usage.lang, raw_t),
                    default_expr: p.default.clone(),
                }
            })
            .collect();
        let needs_unsafe = params
            .iter()
            .any(|p| matches!(p.ty, CirType::Ptr(_)));
        m.functions.push(CirFn {
            name: func.name.clone(),
            source_file: func.file.clone(),
            line: func.line,
            params,
            return_type: map_source_type(usage.lang, raw_ret),
            is_async: func.is_async,
            type_params: func.type_params.clone(),
            needs_unsafe,
            raw_signature: func.prototype.clone(),
            stmts: Vec::new(),
            body_lines: Vec::new(),
        });
    }

    let mut modules: Vec<CirModule> = modules_by_key.into_values().collect();
    let waves = assign_topological_waves(&mut modules);

    CirProject {
        name: proj_name,
        source_lang: usage.lang,
        modules,
        waves,
        external_deps: usage.deps.clone(),
    }
}

/// Topologically order `modules` bottom-up from leaf dependencies to roots, breaking cycles safely.
pub fn assign_topological_waves(modules: &mut [CirModule]) -> Vec<CirWave> {
    let n = modules.len();
    if n == 0 {
        return Vec::new();
    }
    let idx_of: BTreeMap<String, usize> = modules
        .iter()
        .enumerate()
        .map(|(i, m)| (m.name.clone(), i))
        .collect();

    let mut indegree = vec![0usize; n];
    let mut dependents = vec![Vec::<usize>::new(); n];
    let mut resolved_deps = vec![Vec::<usize>::new(); n];

    for (i, m) in modules.iter().enumerate() {
        for dep in &m.local_imports {
            if let Some(&d_idx) = idx_of.get(dep) {
                if d_idx != i && !resolved_deps[i].contains(&d_idx) {
                    resolved_deps[i].push(d_idx);
                    dependents[d_idx].push(i);
                    indegree[i] += 1;
                }
            }
        }
    }

    let mut wave_of = vec![0usize; n];
    let mut placed = vec![false; n];
    let mut queue = VecDeque::new();
    for (i, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(i);
        }
    }

    let mut placed_count = 0usize;
    while placed_count < n {
        if queue.is_empty() {
            // Deterministic cycle break: pick remaining unplaced module with smallest indegree.
            if let Some((best, _)) = (0..n)
                .filter(|&i| !placed[i])
                .map(|i| (i, indegree[i]))
                .min_by_key(|&(i, d)| (d, i))
            {
                queue.push_back(best);
            }
        }
        while let Some(u) = queue.pop_front() {
            if placed[u] {
                continue;
            }
            placed[u] = true;
            placed_count += 1;
            for &v in &dependents[u] {
                wave_of[v] = wave_of[v].max(wave_of[u] + 1);
                indegree[v] = indegree[v].saturating_sub(1);
                if indegree[v] == 0 && !placed[v] {
                    queue.push_back(v);
                }
            }
        }
    }

    let mut by_wave: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (i, m) in modules.iter_mut().enumerate() {
        m.wave = wave_of[i];
        by_wave.entry(wave_of[i]).or_default().push(m.name.clone());
    }

    modules.sort_by(|a, b| a.wave.cmp(&b.wave).then_with(|| a.name.cmp(&b.name)));
    by_wave
        .into_iter()
        .map(|(level, mods)| CirWave {
            level,
            modules: mods,
        })
        .collect()
}

pub fn canonical_module_name(rel: &str) -> String {
    let norm = rel.replace('\\', "/");
    let no_ext = norm
        .rsplit_once('.')
        .map_or(norm.as_str(), |(stem, _)| stem);
    let trimmed = no_ext
        .strip_prefix("src/")
        .unwrap_or(no_ext)
        .strip_prefix("include/")
        .unwrap_or(no_ext);
    trimmed.replace(['/', '-', '.'], "_")
}

pub fn canonical_cluster_path(rel: &str) -> String {
    let mod_name = canonical_module_name(rel);
    format!("src/{mod_name}.cl")
}

fn sanitize_cl_type_name(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out = "Obj".into();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_types_across_languages_to_cluster() {
        assert_eq!(map_source_type(Lang::Python, "list[str]").to_cl_type(), "vector[string]");
        assert_eq!(
            map_source_type(Lang::Python, "dict[str, int]").to_cl_type(),
            "dict[string, int]"
        );
        assert_eq!(
            map_source_type(Lang::Cpp, "std::vector<double>").to_cl_type(),
            "vector[float]"
        );
        assert_eq!(
            map_source_type(Lang::Rust, "Result<String, Error>").to_cl_type(),
            "Result[string, Error]"
        );
        assert_eq!(map_source_type(Lang::C, "const char *").to_cl_type(), "string");
    }

    #[test]
    fn orders_modules_in_topological_waves() {
        let mut mods = vec![
            CirModule {
                name: "main".into(),
                cluster_path: "src/main.cl".into(),
                source_files: vec![],
                std_imports: vec![],
                pkg_imports: vec![],
                local_imports: vec!["service".into()],
                constants: vec![],
                enums: vec![],
                structs: vec![],
                contracts: vec![],
                impls: vec![],
                functions: vec![],
                has_main: true,
                wave: 0,
                raw_override_cl: None,
            },
            CirModule {
                name: "service".into(),
                cluster_path: "src/service.cl".into(),
                source_files: vec![],
                std_imports: vec![],
                pkg_imports: vec![],
                local_imports: vec!["types".into()],
                constants: vec![],
                enums: vec![],
                structs: vec![],
                contracts: vec![],
                impls: vec![],
                functions: vec![],
                has_main: false,
                wave: 0,
                raw_override_cl: None,
            },
            CirModule {
                name: "types".into(),
                cluster_path: "src/types.cl".into(),
                source_files: vec![],
                std_imports: vec![],
                pkg_imports: vec![],
                local_imports: vec![],
                constants: vec![],
                enums: vec![],
                structs: vec![],
                contracts: vec![],
                impls: vec![],
                functions: vec![],
                has_main: false,
                wave: 0,
                raw_override_cl: None,
            },
        ];
        let waves = assign_topological_waves(&mut mods);
        assert_eq!(waves.len(), 3);
        assert_eq!(waves[0].modules, vec!["types"]);
        assert_eq!(waves[1].modules, vec!["service"]);
        assert_eq!(waves[2].modules, vec!["main"]);
    }
}
