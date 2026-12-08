//! Shared High-Level `CIR` Transpiler Orchestration (Parts 8–11).
//!
//! Each language module (`python`, `c`, `cpp`, `rust`, `java`, `go`) lowers source ASTs directly
//! into our single canonical High-Level Migration IR (`crate::cir::CirProject`), which
//! `crate::emit_cl` emits into clean, compiler-verified Cluster (`.cl`) code.

pub mod c;
pub mod cpp;
pub mod go;
pub mod java;
pub mod python;
pub mod rust;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;

use crate::cir::{
    CirExpr, CirFn, CirModule, CirProject, CirStmt, assign_topological_waves, build_cir_from_usage,
};
use crate::lang::Lang;
use crate::lang::usage::RepoUsageProfile;
use crate::llm::LlmConfig;

/// Lower an entire repository (`Python`, `C`, `C++`, `Rust`) into Shared High-Level `CIR`.
pub fn transpile_repo_to_cir(
    root: &Path,
    usage: &RepoUsageProfile,
    std_map: &BTreeMap<String, String>,
    vendored_pkgs: &BTreeSet<String>,
    llm: Option<&LlmConfig>,
) -> Result<CirProject> {
    let mut project = build_cir_from_usage(root, usage);

    // Map external imports on every module to `std/...` or `vendor/<mod>` cleanly.
    for dep in &usage.deps {
        let std_target = std_map.get(&dep.raw_dep).cloned();
        let vendor_target = if vendored_pkgs.contains(&dep.mod_ident) {
            Some(format!("vendor/{}", dep.mod_ident))
        } else {
            None
        };
        for file in &dep.files {
            if let Some(m) = project
                .modules
                .iter_mut()
                .find(|m| m.source_files.iter().any(|sf| sf == file))
            {
                if let Some(ref st) = std_target {
                    if !m.std_imports.contains(st) {
                        m.std_imports.push(st.clone());
                    }
                } else if let Some(ref vt) = vendor_target
                    && !m.pkg_imports.contains(vt)
                {
                    m.pkg_imports.push(vt.clone());
                }
            }
        }
    }

    // Lower file bodies language-by-language directly into `CirModule` statements/structs/impls.
    for m in &mut project.modules {
        let mut combined_src = String::new();
        for rel in &m.source_files {
            if let Ok(text) = std::fs::read_to_string(root.join(rel)) {
                if !combined_src.is_empty() {
                    combined_src.push('\n');
                }
                combined_src.push_str(&text);
            }
        }
        if combined_src.is_empty() {
            continue;
        }
        match usage.lang {
            Lang::Python => python::lower_into_module(m, &combined_src),
            Lang::C => c::lower_into_module(m, &combined_src),
            Lang::Cpp => cpp::lower_into_module(m, &combined_src),
            Lang::Rust => rust::lower_into_module(m, &combined_src),
            Lang::Java => java::lower_into_module(m, &combined_src),
            Lang::Go => go::lower_into_module(m, &combined_src),
            _ => {}
        }
        if let Some(cfg) = llm
            && cfg.is_live()
        {
            refine_module_with_llm(m, &combined_src, usage.lang, cfg);
        }
    }

    let waves = assign_topological_waves(&mut project.modules);
    project.waves = waves;
    Ok(project)
}

/// Return true if a lowered `CirModule` still has empty function stubs or unlowered comment markers.
pub fn module_has_unlowered_stubs(m: &CirModule) -> bool {
    if m.functions
        .iter()
        .any(|f| f.stmts.is_empty() && f.body_lines.is_empty())
    {
        return true;
    }
    fn stmts_have_stub(stmts: &[CirStmt]) -> bool {
        for s in stmts {
            match s {
                CirStmt::Comment(c) if c.starts_with("[c:") || c.starts_with("TODO") => return true,
                CirStmt::If { then_body, else_body, .. } => {
                    if stmts_have_stub(then_body) || stmts_have_stub(else_body) {
                        return true;
                    }
                }
                CirStmt::While { body, .. } | CirStmt::ForIn { body, .. } | CirStmt::UnsafeBlock(body) => {
                    if stmts_have_stub(body) {
                        return true;
                    }
                }
                CirStmt::Match { arms, .. } => {
                    if arms.iter().any(|a| stmts_have_stub(&a.body)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
    m.functions.iter().any(|f| stmts_have_stub(&f.stmts))
}

fn refine_module_with_llm(m: &mut CirModule, source: &str, lang: Lang, cfg: &LlmConfig) {
    if !module_has_unlowered_stubs(m) {
        return;
    }
    let stub = crate::emit_cl::emit_module_cl(m);
    let prompt = format!(
        "Complete the Cluster (`.cl`) implementation for `{}` converted from {}.\n\
         Keep exact module imports, model/enum definitions, and function signatures.\n\
         Return a single complete ```cl ... ``` module replacing all TODOs and unlowered comments.\n\
         Original source:\n```\n{}\n```\n\
         Current CIR-emitted skeleton:\n```cl\n{stub}\n```",
        m.cluster_path,
        lang.name(),
        source.chars().take(6000).collect::<String>()
    );
    if let Ok(resp) = crate::llm::complete(cfg, crate::llm::CLUSTER_SYNTAX_GUIDE, &prompt)
        && let Some(code) = resp.cl_code
    {
        let trimmed = code.trim();
        if trimmed.contains("fn ") || trimmed.contains("model ") || trimmed.contains("enum ") {
            m.raw_override_cl = Some(format!("{trimmed}\n"));
        }
    }
}

/// Shared scope helper: turns a variable assignment into `CirStmt::Let` on first definition
/// within `defined`, or `CirStmt::Assign` on subsequent reassignments (preventing `W003` / shadowing).
pub(crate) fn emit_var_assign(
    defined: &mut BTreeSet<String>,
    name: String,
    ty: Option<crate::cir::CirType>,
    value: CirExpr,
) -> CirStmt {
    if defined.insert(name.clone()) {
        CirStmt::Let { name, ty, value }
    } else {
        CirStmt::Assign {
            target: name,
            value,
        }
    }
}

/// Replace/add a `CirFn` cleanly inside `CirModule.functions` (updating stub metadata with lowered body).
pub(crate) fn upsert_fn(m: &mut CirModule, new_fn: CirFn) {
    if let Some(existing) = m.functions.iter_mut().find(|f| f.name == new_fn.name) {
        if !new_fn.params.is_empty() {
            existing.params = new_fn.params;
        }
        if new_fn.return_type != crate::cir::CirType::Void {
            existing.return_type = new_fn.return_type;
        }
        existing.stmts = new_fn.stmts;
        existing.body_lines = new_fn.body_lines;
        existing.needs_unsafe |= new_fn.needs_unsafe;
    } else {
        m.functions.push(new_fn);
    }
    if m.functions.iter().any(|f| f.name == "main") {
        m.has_main = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit_cl::write_cir_project;
    use crate::lang::usage::extract_repo_usage;
    use crate::modules::default_cl_bin;
    use std::process::Command;

    fn run_e2e_transpile_case(name: &str, lang: Lang, rel: &str, src: &str, expected_out: &str) {
        let cl = default_cl_bin();
        if !cl.exists() {
            return;
        }
        let dir = crate::app::temp_dir(&format!("transpile-{name}")).unwrap();
        let src_dir = dir.join("orig");
        let out_dir = dir.join("cl_out");
        std::fs::create_dir_all(src_dir.join(Path::new(rel).parent().unwrap_or(Path::new(""))))
            .unwrap();
        std::fs::write(src_dir.join(rel), src).unwrap();

        let usage = extract_repo_usage(&src_dir, Some(lang)).unwrap();
        let cir = transpile_repo_to_cir(&src_dir, &usage, &BTreeMap::new(), &BTreeSet::new(), None)
            .unwrap();
        write_cir_project(&cir, &out_dir, &BTreeMap::new()).unwrap();

        let main_cl = out_dir.join(cir.modules[0].cluster_path.as_str());
        let bin = out_dir.join("app.out");
        let bld = Command::new(&cl)
            .arg("build")
            .arg(&main_cl)
            .arg("-o")
            .arg(&bin)
            .output()
            .unwrap();
        assert!(
            bld.status.success(),
            "{name} cl build failed:\n{}\n{}\n--- code ---\n{}",
            String::from_utf8_lossy(&bld.stdout),
            String::from_utf8_lossy(&bld.stderr),
            std::fs::read_to_string(&main_cl).unwrap_or_default()
        );
        let run = Command::new(&bin).output().unwrap();
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            expected_out,
            "{name} output mismatch\n--- code ---\n{}",
            std::fs::read_to_string(&main_cl).unwrap_or_default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transpiles_python_c_cpp_and_rust_to_working_cluster_binaries() {
        run_e2e_transpile_case(
            "py",
            Lang::Python,
            "main.py",
            r#"
def sum_even(n: int) -> int:
    total = 0
    for i in range(n):
        if i % 2 == 0:
            total += i
    return total

if __name__ == "__main__":
    print(sum_even(10))
"#,
            "20",
        );

        run_e2e_transpile_case(
            "c",
            Lang::C,
            "main.c",
            r#"
#include <stdio.h>

int fact(int n) {
    int acc = 1;
    for (int i = 2; i <= n; i++) {
        acc = acc * i;
    }
    return acc;
}

int main() {
    printf("%d\n", fact(5));
    return 0;
}
"#,
            "120",
        );

        run_e2e_transpile_case(
            "cpp",
            Lang::Cpp,
            "main.cpp",
            r#"
#include <iostream>

int fib(int n) {
    int a = 0;
    int b = 1;
    int i = 0;
    while (i < n) {
        int nxt = a + b;
        a = b;
        b = nxt;
        i = i + 1;
    }
    return a;
}

int main() {
    std::cout << fib(8) << std::endl;
    return 0;
}
"#,
            "21",
        );

        run_e2e_transpile_case(
            "rust",
            Lang::Rust,
            "src/main.rs",
            r#"
pub fn square_sum(n: i64) -> i64 {
    let mut s = 0;
    let mut k = 1;
    while k <= n {
        s += k * k;
        k += 1;
    }
    return s;
}

fn main() {
    println!("{}", square_sum(4));
}
"#,
            "30",
        );

        run_e2e_transpile_case(
            "java",
            Lang::Java,
            "Main.java",
            r#"
public class Main {
    public static int tri(int n) {
        int acc = 0;
        for (int i = 1; i <= n; i++) {
            acc += i;
        }
        return acc;
    }

    public static void main(String[] args) {
        System.out.println(tri(6));
    }
}
"#,
            "21",
        );

        run_e2e_transpile_case(
            "go",
            Lang::Go,
            "main.go",
            r#"
package main

import "fmt"

func pow2sum(n int) int {
    acc := 0
    for i := 1; i <= n; i++ {
        acc += i * 2
    }
    return acc
}

func main() {
    fmt.Println(pow2sum(4))
}
"#,
            "20",
        );
    }
}
