//! Compiler IR Lifter Integration (`C / C++ / Rust -> LLVM IR -> cl-il lift -> Cluster .cl`).
//!
//! Invokes host compilers (`clang`, `clang++`, `rustc`) to emit SSA LLVM IR (`.ll`), passes it
//! through `cl-il lift` to produce pure structured Cluster (`.cl`) code, and verifies the result
//! with `cl check`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::cir::CirModule;
use crate::lang::Lang;

/// Locate the `cl-il` binary across env, sibling paths, workspace, or PATH.
pub fn default_cl_il_bin() -> PathBuf {
    if let Ok(p) = std::env::var("CL_IL_BIN")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    let cl_bin = crate::modules::default_cl_bin();
    if let Some(dir) = cl_bin.parent() {
        let sib = dir.join("cl-il");
        if sib.exists() {
            return sib;
        }
    }
    let workspace = PathBuf::from(
        "/media/alamgir-zk/debian13-hdd/alamgir-zk/Cluster-Family/cluster-lang/bin/cl-il",
    );
    if workspace.exists() {
        return workspace;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() {
        let cand = PathBuf::from(home).join(".local/bin/cl-il");
        if cand.exists() {
            return cand;
        }
    }
    PathBuf::from("cl-il")
}

/// Locate host compiler frontend capable of emitting LLVM IR for `lang`.
pub fn find_ir_frontend(lang: Lang) -> Option<PathBuf> {
    let candidates: &[&str] = match lang {
        Lang::C => &["clang", "gcc"],
        Lang::Cpp => &["clang++", "g++"],
        Lang::Rust => &["rustc"],
        _ => return None,
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = Vec::new();
    if !home.is_empty() {
        dirs.push(PathBuf::from(&home).join(".local/bin"));
        dirs.push(PathBuf::from(&home).join(".cargo/bin"));
    }
    dirs.push(PathBuf::from(
        "/media/alamgir-zk/debian13-hdd/alamgir-zk/zk-company/cluster-lang-org/cluster-compiler-binary/bin",
    ));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));

    for bin in candidates {
        for d in &dirs {
            let p = d.join(bin);
            if p.exists() {
                return Some(p);
            }
        }
        if let Ok(out) = Command::new("which").arg(bin).output()
            && out.status.success()
        {
            let found = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !found.is_empty() {
                return Some(PathBuf::from(found));
            }
        }
    }
    None
}

/// Compile a single C, C++, or Rust source file into LLVM IR text (`.ll`).
pub fn compile_source_to_llvm_ir(
    lang: Lang,
    compiler: &Path,
    src_file: &Path,
    include_dirs: &[PathBuf],
    out_ll: &Path,
) -> Result<()> {
    let mut cmd = Command::new(compiler);
    match lang {
        Lang::C => {
            cmd.args(["-S", "-emit-llvm", "-O1", "-fno-discard-value-names", "-w"]);
            for inc in include_dirs {
                cmd.arg("-I").arg(inc);
            }
            cmd.arg(src_file).arg("-o").arg(out_ll);
        }
        Lang::Cpp => {
            cmd.args([
                "-S",
                "-emit-llvm",
                "-O1",
                "-fno-discard-value-names",
                "-std=c++17",
                "-w",
            ]);
            for inc in include_dirs {
                cmd.arg("-I").arg(inc);
            }
            cmd.arg(src_file).arg("-o").arg(out_ll);
        }
        Lang::Rust => {
            cmd.args(["--emit=llvm-ir", "-C", "opt-level=1", "-C", "debuginfo=0", "--crate-type", "lib"])
                .arg(src_file)
                .arg("-o")
                .arg(out_ll);
        }
        _ => bail!("LLVM IR frontend unsupported for {}", lang.name()),
    }
    let out = cmd
        .output()
        .with_context(|| format!("running IR compiler {}", compiler.display()))?;
    if !out.status.success() || !out_ll.exists() {
        bail!(
            "{} IR emit failed for {}: {}",
            compiler.display(),
            src_file.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// Invoke `cl-il lift <ll_path> -o <tmp.cl> --pkg <pkg_name>` and return generated Cluster source.
pub fn lift_llvm_ir_file(cl_il_bin: &Path, ll_path: &Path, pkg_name: &str) -> Result<String> {
    if !cl_il_bin.exists() && which_exists(cl_il_bin).is_none() {
        bail!("cl-il binary not found at {}", cl_il_bin.display());
    }
    const MAX_LL_BYTES: u64 = 4 * 1024 * 1024;
    if let Ok(meta) = std::fs::metadata(ll_path)
        && meta.len() > MAX_LL_BYTES
    {
        bail!(
            "LLVM IR file {} ({} bytes) exceeds {}B safety cap; skipping heavy monomorphized unit",
            ll_path.display(),
            meta.len(),
            MAX_LL_BYTES
        );
    }
    let out_cl = ll_path.with_extension("lifted.cl");
    let out = Command::new(cl_il_bin)
        .arg("lift")
        .arg(ll_path)
        .arg("-o")
        .arg(&out_cl)
        .arg("--pkg")
        .arg(pkg_name)
        .output()
        .with_context(|| format!("invoking {} lift", cl_il_bin.display()))?;
    if !out.status.success() || !out_cl.exists() {
        bail!(
            "cl-il lift failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let lifted = std::fs::read_to_string(&out_cl)
        .with_context(|| format!("reading lifted Cluster file {}", out_cl.display()))?;
    let _ = std::fs::remove_file(&out_cl);
    Ok(lifted)
}

fn which_exists(bin: &Path) -> Option<PathBuf> {
    if bin.exists() {
        return Some(bin.to_path_buf());
    }
    Command::new("which")
        .arg(bin)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
}

/// Compile a module's source files to LLVM IR and lift them into valid Cluster `.cl` code.
///
/// If `verify_cl` is true, verifies the generated `.cl` with `cl check` before returning `Some`.
pub fn try_lift_cir_module(
    lang: Lang,
    repo_root: &Path,
    module: &CirModule,
    cl_il_bin: &Path,
    cl_bin: &Path,
    verify_cl: bool,
) -> Option<String> {
    if !matches!(lang, Lang::C | Lang::Cpp | Lang::Rust) {
        return None;
    }
    let compiler = find_ir_frontend(lang)?;
    if which_exists(cl_il_bin).is_none() {
        return None;
    }

    let work = crate::app::temp_dir(&format!("irlift-{}", module.name)).ok()?;
    let mut combined_cl = String::new();
    for imp in &module.std_imports {
        let _ = writeln!(combined_cl, "import \"{}\"", imp.trim_end_matches(".cl"));
    }
    for imp in &module.pkg_imports {
        let _ = writeln!(combined_cl, "import \"{}\"", imp.trim_end_matches(".cl"));
    }
    for imp in &module.local_imports {
        let _ = writeln!(combined_cl, "import \"{}\"", imp.trim_end_matches(".cl"));
    }
    if !combined_cl.is_empty() {
        combined_cl.push('\n');
    }

    let mut include_dirs = vec![repo_root.to_path_buf()];
    let mut lifted_any = false;
    for (idx, rel) in module.source_files.iter().enumerate() {
        let src_abs = repo_root.join(rel);
        if !src_abs.exists() {
            continue;
        }
        if let Some(p) = src_abs.parent()
            && !include_dirs.iter().any(|d| d == p)
        {
            include_dirs.push(p.to_path_buf());
        }
        let ll_path = work.join(format!("unit_{idx}.ll"));
        if compile_source_to_llvm_ir(lang, &compiler, &src_abs, &include_dirs, &ll_path).is_err() {
            let _ = std::fs::remove_dir_all(&work);
            return None;
        }
        let Ok(lifted) = lift_llvm_ir_file(cl_il_bin, &ll_path, &module.name) else {
            let _ = std::fs::remove_dir_all(&work);
            return None;
        };
        if !lifted.contains("fn ") {
            continue;
        }
        let _ = writeln!(combined_cl, "// --- LLVM IR -> CL-IL lift of `{rel}` ---");
        combined_cl.push_str(&lifted);
        combined_cl.push('\n');
        lifted_any = true;
    }

    if !lifted_any {
        let _ = std::fs::remove_dir_all(&work);
        return None;
    }

    if verify_cl && cl_bin.exists() {
        let check_cl = work.join("verify.cl");
        if std::fs::write(&check_cl, &combined_cl).is_ok() {
            let chk = Command::new(cl_bin).arg("check").arg(&check_cl).output();
            let ok = chk.is_ok_and(|o| o.status.success());
            if !ok {
                let _ = std::fs::remove_dir_all(&work);
                return None;
            }
        }
    }

    let _ = std::fs::remove_dir_all(&work);
    Some(combined_cl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clang_to_cl_il_lift_compiles_and_executes_complex_control_flow() {
        let cl_bin = crate::modules::default_cl_bin();
        let cl_il = default_cl_il_bin();
        if !cl_bin.exists() || !cl_il.exists() || find_ir_frontend(Lang::C).is_none() {
            return;
        }

        let dir = crate::app::temp_dir("irlift-c-e2e").unwrap();
        let c_file = dir.join("calc.c");
        std::fs::write(
            &c_file,
            r#"
int fib_switch(int n) {
    switch (n) {
        case 0: return 0;
        case 1: return 1;
        default: break;
    }
    int a = 0, b = 1;
    for (int i = 2; i <= n; i++) {
        int next = a + b;
        a = b;
        b = next;
    }
    return b;
}
"#,
        )
        .unwrap();

        let ll_file = dir.join("calc.ll");
        let clang = find_ir_frontend(Lang::C).unwrap();
        compile_source_to_llvm_ir(Lang::C, &clang, &c_file, &[dir.clone()], &ll_file).unwrap();
        let lifted = lift_llvm_ir_file(&cl_il, &ll_file, "calc").unwrap();

        let runner_cl = dir.join("run.cl");
        std::fs::write(
            &runner_cl,
            format!("{lifted}\nfn main():\n    put fib_switch(0)\n    put fib_switch(1)\n    put fib_switch(7)\n"),
        )
        .unwrap();

        let bin = dir.join("run.out");
        let bld = Command::new(&cl_bin)
            .arg("build")
            .arg(&runner_cl)
            .arg("-o")
            .arg(&bin)
            .output()
            .unwrap();
        assert!(
            bld.status.success(),
            "lifted cl build failed:\n{}\n{}\n--- source ---\n{}",
            String::from_utf8_lossy(&bld.stdout),
            String::from_utf8_lossy(&bld.stderr),
            lifted
        );
        let run = Command::new(&bin).output().unwrap();
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "0\n1\n13");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
