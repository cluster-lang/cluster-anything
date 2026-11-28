//! Cluster build, check, and test runner (`cl check`, `cl build --shared`, `cl <test>`).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::bridge::Manifest;
use crate::harness::install;
use crate::modules::default_cl_bin;

fn cl_bin() -> PathBuf {
    default_cl_bin()
}

fn run_cl(cmd: &mut Command, what: &str) -> Result<()> {
    let out = cmd
        .output()
        .map_err(|e| crate::process::spawn_error(cmd, what, e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "{what} failed ({}):\n{}\n{}",
            out.status,
            stdout.trim(),
            stderr.trim()
        );
    }
    Ok(())
}

/// The path of the native Cluster shared library inside a bridged unit directory.
pub fn shared_lib_path(unit_dir: &Path, manifest: &Manifest) -> PathBuf {
    let lib = manifest.lib_name();
    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    unit_dir.join("build").join(format!("lib{lib}.{ext}"))
}

/// Check `src/port.cl` and `src/abi.cl`, compile `build/lib<lib>.so` with `cl build --shared`,
/// and install into language wrapper folders (e.g. `python/<lib>/`).
pub fn build(unit_dir: &Path, manifest: &Manifest) -> Result<PathBuf> {
    let cl = cl_bin();
    let port_cl = unit_dir.join("src").join("port.cl");
    let abi_cl = unit_dir.join("src").join("abi.cl");
    if !port_cl.exists() {
        bail!("missing {} (run `cluster-anything bridge --target cluster`)", port_cl.display());
    }
    if !abi_cl.exists() {
        bail!("missing {} (run `cluster-anything refresh`)", abi_cl.display());
    }

    run_cl(
        Command::new(&cl).arg("check").arg(&port_cl),
        "cl check src/port.cl",
    )?;
    run_cl(
        Command::new(&cl).arg("check").arg(&abi_cl),
        "cl check src/abi.cl",
    )?;

    let out_so = shared_lib_path(unit_dir, manifest);
    if let Some(parent) = out_so.parent() {
        std::fs::create_dir_all(parent)?;
    }

    run_cl(
        Command::new(&cl)
            .arg("build")
            .arg(&abi_cl)
            .arg("--shared")
            .arg("-O2")
            .arg("-o")
            .arg(&out_so),
        "cl build --shared",
    )?;

    if !out_so.exists() {
        bail!(
            "cl build --shared succeeded but did not produce {}",
            out_so.display()
        );
    }

    // Install into `python/<lib>/lib<lib>.so` when bridging a Python unit so `harness_py::diff`
    // imports the compiled Cluster library seamlessly.
    if manifest.language == crate::lang::Lang::Python {
        let (py_dir, py_name) = crate::harness_py::package(unit_dir, manifest);
        let py_lib_dest = py_dir
            .join(&py_name)
            .join(out_so.file_name().unwrap_or_default());
        install(&out_so, &py_lib_dest)?;
    }

    // Also run any pure-Cluster tests under `tests/*.cl` during build if present? Wait — `gate`
    // runs unit tests explicitly via `run_tests`. Keep `build` focused on compiling `.so`.
    Ok(out_so)
}

/// Run `cl check` and execute every `tests/*.cl` test file if present.
pub fn run_tests(unit_dir: &Path) -> Result<(usize, String)> {
    let tests_dir = unit_dir.join("tests");
    if !tests_dir.is_dir() {
        return Ok((0, "no tests/*.cl files".to_string()));
    }
    let cl = cl_bin();
    let mut cl_tests: Vec<PathBuf> = std::fs::read_dir(&tests_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "cl"))
        .collect();
    cl_tests.sort();
    for t in &cl_tests {
        let mut cmd = Command::new(&cl);
        cmd.arg(t);
        run_cl(&mut cmd, &format!("cl {}", t.display()))
            .with_context(|| format!("Cluster unit test failed: {}", t.display()))?;
    }
    Ok((
        cl_tests.len(),
        format!("{} .cl test file(s) passed", cl_tests.len()),
    ))
}
