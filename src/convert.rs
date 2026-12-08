//! Whole-Repo End-to-End Converter (`Part 12`: `cluster-anything convert`).
//!
//! Pipeline:
//! 1. Discover files & extract call-site dependency usage (`RepoUsageProfile`).
//! 2. Resolve `std/` + `packages/` & synthesize/verify any missing modules via AI (`modules.rs`).
//! 3. Lower ASTs wave-by-wave into Shared High-Level `CIR` (`transpile` + `cir`).
//! 4. Emit clean Cluster project (`emit_cl.rs`: `src/*.cl`, `src/vendor/*.cl`, `cl.toml`).
//! 5. Run `cl check` + `cl build` with automated AI repair loop & write `CONVERT_REPORT.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cir::CirProject;
use crate::emit_cl::write_cir_project;
use crate::ir_lift::{default_cl_il_bin, try_lift_cir_module};
use crate::lang::Lang;
use crate::lang::usage::extract_repo_usage;
use crate::llm::{CLUSTER_SYNTAX_GUIDE, LlmConfig};
use crate::modules::{
    MissingTargetSpec, ResolutionStatus, default_cl_bin, ensure_modules_with_ai, scan_repo,
    wire_module_into_project,
};
use crate::transpile::{module_has_unlowered_stubs, transpile_repo_to_cir};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IrMode {
    /// Lower clean high-level constructs via Shared `CIR` and lift complex/unlowered C/C++/Rust
    /// units automatically via `LLVM IR -> cl-il lift`.
    #[default]
    Hybrid,
    /// Use Shared High-Level `CIR` AST lowering only.
    Cir,
    /// Prefer true compiler IR (`clang`/`clang++`/`rustc -> LLVM IR -> cl-il lift`) for C/C++/Rust.
    Llvm,
}

#[derive(Clone, Debug)]
pub struct ConvertOptions {
    pub source_repo: PathBuf,
    pub out_dir: PathBuf,
    pub lang: Option<Lang>,
    pub std_dir: PathBuf,
    pub packages_dir: PathBuf,
    pub cl_bin: PathBuf,
    pub llm_cfg: LlmConfig,
    pub ir_mode: IrMode,
    pub dry_run: bool,
    pub verify: bool,
    pub pure_static: bool,
    pub strict_unsafe: bool,
    pub max_repairs: usize,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            source_repo: PathBuf::from("."),
            out_dir: PathBuf::from("./cluster_out"),
            lang: None,
            std_dir: crate::modules::default_std_dir(),
            packages_dir: crate::modules::default_packages_dir(),
            cl_bin: default_cl_bin(),
            llm_cfg: LlmConfig::from_env(),
            ir_mode: IrMode::Hybrid,
            dry_run: false,
            verify: false,
            pure_static: false,
            strict_unsafe: false,
            max_repairs: 4,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ConvertReport {
    pub source_repo: PathBuf,
    pub out_dir: PathBuf,
    pub language: Lang,
    pub ir_mode: IrMode,
    pub waves_count: usize,
    pub modules_converted: Vec<String>,
    pub llvm_lifted_modules: Vec<String>,
    pub std_modules_used: Vec<String>,
    pub synthesized_packages: Vec<String>,
    pub wired_packages: Vec<String>,
    pub check_passed: bool,
    pub build_passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiled_binary: Option<PathBuf>,
    pub repair_rounds: usize,
    pub report_md_path: PathBuf,
}

/// Convert an entire Python, C, C++, or Rust repository into a standalone Cluster project.
pub fn convert_repo(opts: &ConvertOptions) -> Result<ConvertReport> {
    let source_repo = opts
        .source_repo
        .canonicalize()
        .with_context(|| format!("resolving source repo {}", opts.source_repo.display()))?;

    let scan = scan_repo(&source_repo, opts.lang, &opts.std_dir, &opts.packages_dir)?;
    let usage = extract_repo_usage(&source_repo, Some(scan.language))?;

    let mut std_map: BTreeMap<String, String> = BTreeMap::new();
    let mut existing_pkg_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut missing_specs: Vec<MissingTargetSpec> = Vec::new();
    let mut vendored_idents: BTreeSet<String> = BTreeSet::new();

    for e in &scan.entries {
        match e.status {
            ResolutionStatus::Std => {
                std_map.insert(e.raw_dep.clone(), e.target.clone());
            }
            ResolutionStatus::Package => {
                if let Some(p) = &e.path {
                    existing_pkg_paths.insert(e.package_name.clone(), p.clone());
                }
                vendored_idents.insert(e.mod_ident.clone());
            }
            ResolutionStatus::Missing => {
                let snippets = usage
                    .deps
                    .iter()
                    .find(|d| d.raw_dep == e.raw_dep)
                    .map(|d| {
                        d.called_apis
                            .iter()
                            .take(8)
                            .map(|c| c.snippet.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                missing_specs.push(MissingTargetSpec {
                    raw_dep: e.raw_dep.clone(),
                    source_lang: scan.language,
                    required_symbols: e.required_symbols.clone(),
                    call_snippets: snippets,
                });
                vendored_idents.insert(e.mod_ident.clone());
            }
        }
    }

    if !opts.dry_run {
        std::fs::create_dir_all(opts.out_dir.join(".convert_cache"))?;
    }

    // Step 2: Build missing packages + wire both existing and newly synthesized packages into `out_dir`.
    let mut synthesized_packages = Vec::new();
    let mut wired_packages = Vec::new();
    let mut cl_toml_deps: BTreeMap<String, String> = BTreeMap::new();

    if !missing_specs.is_empty() {
        let ensure_rep = ensure_modules_with_ai(
            &missing_specs,
            &opts.packages_dir,
            &opts.cl_bin,
            &opts.llm_cfg,
            if opts.dry_run {
                None
            } else {
                Some(&opts.out_dir)
            },
            opts.dry_run,
            false,
            false,
        )?;
        for b in ensure_rep.built {
            synthesized_packages.push(b.package_name.clone());
            wired_packages.push(b.package_name.clone());
            cl_toml_deps.insert(b.package_name, b.dir.to_string_lossy().replace('\\', "/"));
        }
    }

    for (slug, pkg_dir) in &existing_pkg_paths {
        let mod_ident = crate::modules::normalize_mod_ident(slug);
        let entry_cl = pkg_dir.join("src").join(format!("{mod_ident}.cl"));
        if !opts.dry_run && entry_cl.exists() {
            wire_module_into_project(&opts.out_dir, slug, &mod_ident, &entry_cl, pkg_dir)?;
        }
        wired_packages.push(slug.clone());
        cl_toml_deps.insert(slug.clone(), pkg_dir.to_string_lossy().replace('\\', "/"));
    }

    // Step 3: Lower entire repo -> Shared High-Level CIR (+ LLVM IR lift via `cl-il` where configured).
    let mut cir = transpile_repo_to_cir(
        &source_repo,
        &usage,
        &std_map,
        &vendored_idents,
        Some(&opts.llm_cfg),
    )?;
    let mut llvm_lifted_modules = Vec::new();
    if opts.ir_mode != IrMode::Cir && matches!(scan.language, Lang::C | Lang::Cpp | Lang::Rust) {
        let cl_il_bin = default_cl_il_bin();
        for m in &mut cir.modules {
            let want_lift = match opts.ir_mode {
                IrMode::Llvm => m.raw_override_cl.is_none(),
                IrMode::Hybrid => m.raw_override_cl.is_none() && module_has_unlowered_stubs(m),
                IrMode::Cir => false,
            };
            if want_lift {
                let verify_now = opts.ir_mode == IrMode::Hybrid || !opts.llm_cfg.is_live();
                if let Some(lifted_cl) = try_lift_cir_module(
                    scan.language,
                    &source_repo,
                    m,
                    &cl_il_bin,
                    &opts.cl_bin,
                    verify_now,
                ) {
                    m.raw_override_cl = Some(lifted_cl);
                    llvm_lifted_modules.push(m.cluster_path.clone());
                }
            }
        }
    }

    let modules_converted: Vec<String> = cir.modules.iter().map(|m| m.cluster_path.clone()).collect();
    let waves_count = cir.waves.len();
    let std_modules_used: Vec<String> = std_map.values().cloned().collect::<BTreeSet<_>>().into_iter().collect();

    if opts.dry_run {
        return Ok(ConvertReport {
            source_repo,
            out_dir: opts.out_dir.clone(),
            language: scan.language,
            ir_mode: opts.ir_mode,
            waves_count,
            modules_converted,
            llvm_lifted_modules,
            std_modules_used,
            synthesized_packages,
            wired_packages,
            check_passed: false,
            build_passed: false,
            compiled_binary: None,
            repair_rounds: 0,
            report_md_path: opts.out_dir.join("CONVERT_REPORT.md"),
        });
    }

    let plan_path = opts.out_dir.join(".convert_cache/MIGRATION_PLAN.json");
    std::fs::write(&plan_path, serde_json::to_string_pretty(&cir)?)?;

    write_cir_project(&cir, &opts.out_dir, &cl_toml_deps)?;

    // Determine primary entry `.cl` file
    let entry_rel = cir
        .modules
        .iter()
        .find(|m| m.has_main)
        .or_else(|| cir.modules.first())
        .map_or_else(|| "src/main.cl".into(), |m| m.cluster_path.clone());
    let entry_cl = opts.out_dir.join(&entry_rel);

    // Step 4: Project-wide wave-by-wave `cl check` + automated repair loop + final `cl build`.
    let (check_passed, repair_rounds) =
        check_and_repair_project(&cir, &entry_cl, opts)?;

    let mut build_passed = false;
    let mut compiled_binary = None;
    if check_passed {
        let bin_name = format!("{}.out", cir.name);
        let bin_path = opts.out_dir.join(bin_name);
        let mut bcmd = Command::new(&opts.cl_bin);
        bcmd.arg("build").arg(&entry_cl).arg("-o").arg(&bin_path);
        if opts.pure_static {
            bcmd.arg("--static-pure");
        }
        if opts.strict_unsafe {
            bcmd.arg("--strict-unsafe");
        }
        let bout = bcmd
            .output()
            .with_context(|| format!("invoking {} build", opts.cl_bin.display()))?;
        if bout.status.success() && bin_path.exists() {
            build_passed = true;
            compiled_binary = Some(bin_path);
        }
    }

    let report_md_path = opts.out_dir.join("CONVERT_REPORT.md");
    let mut md = format!(
        "# Cluster Conversion Report: `{}`\n\n\
         - **Source Language:** {}\n\
         - **Waves:** {}\n\
         - **Modules Converted:** {}\n\
         - **cl check:** {}\n\
         - **cl build:** {}\n\
         - **Repair Rounds:** {}\n\n\
         ## Files\n",
        cir.name,
        scan.language.name(),
        waves_count,
        modules_converted.len(),
        if check_passed { "PASS" } else { "FAIL" },
        if build_passed { "PASS" } else { "FAIL" },
        repair_rounds
    );
    for mc in &modules_converted {
        let _ = writeln!(md, "- `{mc}`");
    }
    if !synthesized_packages.is_empty() {
        md.push_str("\n## Synthesized & Auto-Wired Missing Packages\n");
        for sp in &synthesized_packages {
            let _ = writeln!(md, "- `{sp}`");
        }
    }
    std::fs::write(&report_md_path, md)?;

    Ok(ConvertReport {
        source_repo,
        out_dir: opts.out_dir.clone(),
        language: scan.language,
        ir_mode: opts.ir_mode,
        waves_count,
        modules_converted,
        llvm_lifted_modules,
        std_modules_used,
        synthesized_packages,
        wired_packages,
        check_passed,
        build_passed,
        compiled_binary,
        repair_rounds,
        report_md_path,
    })
}

/// Run `cl check` (with optional `--strict-unsafe`), and if errors appear with a live AI model,
/// feed diagnostics back into `llm::complete` to repair `entry_cl` iteratively.
pub fn repair_cl_file(
    cl_bin: &Path,
    entry_cl: &Path,
    strict_unsafe: bool,
    llm_cfg: &LlmConfig,
    max_repairs: usize,
) -> Result<(bool, usize)> {
    let mut rounds = 0usize;
    loop {
        let mut cmd = Command::new(cl_bin);
        cmd.arg("check").arg(entry_cl);
        if strict_unsafe {
            cmd.arg("--strict-unsafe");
        }
        let out = cmd
            .output()
            .with_context(|| format!("running {} check", cl_bin.display()))?;
        if out.status.success() {
            return Ok((true, rounds));
        }
        if !llm_cfg.is_live() || rounds >= max_repairs {
            return Ok((false, rounds));
        }
        rounds += 1;
        let current = std::fs::read_to_string(entry_cl)?;
        let diag = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let prompt = format!(
            "Fix the following Cluster file `{}` so it compiles cleanly under `cl check`.\n\
             Compiler diagnostic:\n{diag}\n\n\
             Current code:\n```cl\n{current}\n```",
            entry_cl.display()
        );
        match crate::llm::complete(llm_cfg, CLUSTER_SYNTAX_GUIDE, &prompt) {
            Ok(resp) if resp.cl_code.is_some() => {
                std::fs::write(entry_cl, resp.cl_code.unwrap())?;
            }
            Ok(_) => bail!("AI repair response omitted ```cl``` block"),
            Err(e) => return Err(e),
        }
    }
}

fn check_and_repair_project(cir: &CirProject, entry_cl: &Path, opts: &ConvertOptions) -> Result<(bool, usize)> {
    let mut total_rounds = 0usize;
    let mut checked_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for wave in &cir.waves {
        for mod_name in &wave.modules {
            if let Some(m) = cir.modules.iter().find(|m| &m.name == mod_name) {
                let path = opts.out_dir.join(&m.cluster_path);
                if path.exists() && path != entry_cl && checked_paths.insert(path.clone()) {
                    let (_ok, r) = repair_cl_file(
                        &opts.cl_bin,
                        &path,
                        opts.strict_unsafe,
                        &opts.llm_cfg,
                        opts.max_repairs,
                    )?;
                    total_rounds += r;
                }
            }
        }
    }

    let (entry_ok, entry_r) = repair_cl_file(
        &opts.cl_bin,
        entry_cl,
        opts.strict_unsafe,
        &opts.llm_cfg,
        opts.max_repairs,
    )?;
    total_rounds += entry_r;
    Ok((entry_ok, total_rounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_multi_file_python_repo_with_missing_module_and_builds_binary() {
        let cl = default_cl_bin();
        if !cl.exists() {
            return;
        }
        let _guard = crate::llm::lock_mock_for_test();
        let tmp = crate::app::temp_dir("convert-e2e-py").unwrap();
        let src = tmp.join("legacy_py");
        let out = tmp.join("cluster_proj");
        let pkgs = tmp.join("packages");
        std::fs::create_dir_all(&src).unwrap();

        std::fs::write(
            src.join("math_util.py"),
            r#"
def compute_sum(limit: int) -> int:
    acc = 0
    for i in range(limit):
        acc += i
    return acc
"#,
        )
        .unwrap();

        std::fs::write(
            src.join("main.py"),
            r#"
import mini_kv

def main() -> int:
    print(mini_kv_score(5))
    return 0

if __name__ == "__main__":
    main()
"#,
        )
        .unwrap();

        // Provide mock AI synthesis responses for missing `mini_kv` + test:
        crate::llm::clear_mock_responses();
        crate::llm::push_mock_response(
            "```cl\nfn mini_kv_score(n: int) -> int:\n    return n * 10\n```",
        );
        crate::llm::push_mock_response(
            "```cl\nimport \"../src/mini_kv.cl\"\nfn main() -> int:\n    if mini_kv_score(5) != 50:\n        sys_exit(1)\n    return 0\n```",
        );

        let opts = ConvertOptions {
            source_repo: src,
            out_dir: out.clone(),
            lang: Some(Lang::Python),
            std_dir: crate::modules::default_std_dir(),
            packages_dir: pkgs,
            cl_bin: cl,
            llm_cfg: LlmConfig {
                provider: crate::llm::LlmProvider::Mock,
                model: "mock".into(),
                endpoint: String::new(),
                api_key: String::new(),
                timeout_secs: 10,
                temperature: 0.0,
            },
            dry_run: false,
            verify: false,
            pure_static: false,
            strict_unsafe: false,
            max_repairs: 2,
            ..Default::default()
        };
        let rep = convert_repo(&opts).unwrap();
        assert_eq!(rep.language, Lang::Python);
        assert!(rep.check_passed);
        assert!(rep.build_passed);
        assert!(rep.synthesized_packages.contains(&"cl-mini-kv".to_string()));
        assert!(rep.report_md_path.exists());
        let bin = rep.compiled_binary.unwrap();
        let run = Command::new(&bin).output().unwrap();
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "50");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn converts_c_repo_via_llvm_ir_mode_and_builds_binary() {
        let cl = default_cl_bin();
        let cl_il = crate::ir_lift::default_cl_il_bin();
        if !cl.exists()
            || !cl_il.exists()
            || crate::ir_lift::find_ir_frontend(Lang::C).is_none()
        {
            return;
        }
        let tmp = crate::app::temp_dir("convert-llvm-c").unwrap();
        let src = tmp.join("orig_c");
        let out = tmp.join("cl_out");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("main.c"),
            r#"
int pick_and_sum(int n, int mode) {
    int base = 0;
    switch (mode) {
        case 1: base = 10; break;
        case 2: base = 20; break;
        default: base = 5; break;
    }
    int s = base;
    for (int i = 1; i <= n; i++) {
        s += i;
    }
    return s;
}

int main() {
    return 0;
}
"#,
        )
        .unwrap();

        let opts = ConvertOptions {
            source_repo: src,
            out_dir: out.clone(),
            lang: Some(Lang::C),
            std_dir: crate::modules::default_std_dir(),
            packages_dir: tmp.join("packages"),
            cl_bin: cl,
            llm_cfg: LlmConfig {
                provider: crate::llm::LlmProvider::Offline,
                ..Default::default()
            },
            ir_mode: IrMode::Llvm,
            max_repairs: 0,
            ..Default::default()
        };
        let rep = convert_repo(&opts).unwrap();
        assert_eq!(rep.ir_mode, IrMode::Llvm);
        assert!(rep.llvm_lifted_modules.iter().any(|m| m.ends_with("main.cl")));
        assert!(rep.check_passed, "LLVM-lifted C module failed cl check");
        assert!(rep.build_passed, "LLVM-lifted C module failed cl build");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
