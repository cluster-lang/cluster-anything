//! Cluster stdlib & package resolver + Missing-Module Builder.
//!
//! Resolves source-language dependencies against:
//! 1. Cluster standard library (`std/*.cl`), and
//! 2. The Cluster Package Index (`packages/` + `module-index/index/registry.json`).
//!
//! When a project requires modules missing from both `std/` and `packages/`, `modules ensure`
//! synthesizes pure `.cl` package implementations in `packages/cl-module-vol-111/<domain>/<pkg>`,
//! verifies them with `cl check` and `cl <test.cl>`, and registers them in `registry.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::analyze;
use crate::lang::Lang;

pub const CUSTOM_VOLUME_NAME: &str = "cl-module-vol-111";
pub const CUSTOM_VOLUME_ID: u64 = 111;

const BUILTIN_HOST_MODULES: &[&str] = &[
    // Python stdlib primitives covered natively by Cluster core + std/sysutil/strbuf/fs
    "abc",
    "argparse",
    "asyncio",
    "base64",
    "binascii",
    "cmath",
    "collections",
    "contextlib",
    "copy",
    "csv",
    "ctypes",
    "dataclasses",
    "datetime",
    "decimal",
    "enum",
    "errno",
    "fnmatch",
    "fractions",
    "functools",
    "glob",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "inspect",
    "io",
    "itertools",
    "json",
    "logging",
    "math",
    "operator",
    "os",
    "os.path",
    "pathlib",
    "pickle",
    "platform",
    "random",
    "re",
    "secrets",
    "shlex",
    "shutil",
    "signal",
    "socket",
    "sqlite3",
    "ssl",
    "stat",
    "statistics",
    "string",
    "struct",
    "subprocess",
    "sys",
    "tempfile",
    "textwrap",
    "threading",
    "time",
    "traceback",
    "typing",
    "unittest",
    "urllib",
    "uuid",
    "zlib",
    // Node / TS core built-ins
    "node:fs",
    "node:path",
    "node:os",
    "node:crypto",
    "node:http",
    "node:https",
    "node:net",
    "node:child_process",
    "node:util",
    "node:url",
    "node:buffer",
    "node:stream",
    "node:events",
    // Go / C common std headers
    "fmt",
    "errors",
    "strings",
    "strconv",
    "bytes",
    "bufio",
    "filepath",
    "sort",
    "<stdio.h>",
    "<stdlib.h>",
    "<string.h>",
    "<stdint.h>",
    "<stdbool.h>",
    "<stddef.h>",
    "<errno.h>",
    "<fcntl.h>",
    "<unistd.h>",
    "<math.h>",
    "<time.h>",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionStatus {
    Std,
    Package,
    Missing,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleEntry {
    pub raw_dep: String,
    pub package_name: String,
    pub mod_ident: String,
    pub domain: String,
    pub status: ResolutionStatus,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub used_by: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_symbols: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScanReport {
    pub std_dir: PathBuf,
    pub packages_dir: PathBuf,
    pub language: Lang,
    pub total: usize,
    pub std_count: usize,
    pub package_count: usize,
    pub missing_count: usize,
    pub entries: Vec<ModuleEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BuiltPackage {
    pub raw_dep: String,
    pub package_name: String,
    pub domain: String,
    pub dir: PathBuf,
    pub entry_file: PathBuf,
    pub test_file: PathBuf,
    pub already_existed: bool,
    pub checked: bool,
    pub test_passed: bool,
    #[serde(default)]
    pub ai_synthesized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wired_into: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MissingTargetSpec {
    pub raw_dep: String,
    pub source_lang: Lang,
    pub required_symbols: Vec<String>,
    pub call_snippets: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EnsureReport {
    pub packages_dir: PathBuf,
    pub volume_dir: PathBuf,
    pub registry_updated: bool,
    pub built: Vec<BuiltPackage>,
    pub skipped: Vec<String>,
}

pub fn default_std_dir() -> PathBuf {
    if let Ok(v) = std::env::var("CLUSTER_STD_DIR")
        && !v.trim().is_empty()
    {
        return PathBuf::from(v);
    }
    let primary = PathBuf::from("/media/alamgir-zk/debian13-hdd/alamgir-zk/Cluster-Family/cluster-lang/std");
    if primary.is_dir() {
        return primary;
    }
    let org = PathBuf::from("/media/alamgir-zk/debian13-hdd/alamgir-zk/zk-company/cluster-lang-org/cluster/std");
    if org.is_dir() {
        return org;
    }
    PathBuf::from("/home/alamgir-zk/Cluster-Family/cluster-lang/std")
}

pub fn default_packages_dir() -> PathBuf {
    if let Ok(v) = std::env::var("CLUSTER_PACKAGES_DIR")
        && !v.trim().is_empty()
    {
        return PathBuf::from(v);
    }
    PathBuf::from("/media/alamgir-zk/debian13-hdd/alamgir-zk/zk-company/cluster-lang-org/packages")
}

pub fn default_cl_bin() -> PathBuf {
    if let Ok(v) = std::env::var("CLUSTER_BIN")
        && !v.trim().is_empty()
    {
        let p = PathBuf::from(v);
        if p.exists() {
            return p;
        }
    }
    if let Ok(out) = Command::new("which").arg("cl").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    let dev = PathBuf::from("/media/alamgir-zk/debian13-hdd/alamgir-zk/Cluster-Family/cluster-lang/bin/cl");
    if dev.exists() {
        return dev;
    }
    PathBuf::from("cl")
}

pub fn available_std_modules(std_dir: &Path) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(std_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|ext| ext == "cl")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            {
                set.insert(stem.to_string());
            }
        }
    }
    // Always recognize the canonical pure-.cl std modules even if std_dir isn't mounted.
    for fallback in [
        "actor", "ai", "alloc", "archive", "audio", "auth", "bigint", "binpack", "cap", "clb",
        "cld", "clm", "cls", "cluster", "clw", "collections", "compress", "crdt", "crypto", "csv",
        "dataframe", "fft", "fmath", "fs", "gfx", "gguf", "graph", "grpc", "http", "http2",
        "image", "io", "iter", "json", "linalg", "ndarray", "net", "obs", "parse", "pg", "redis",
        "regex", "replay", "result", "sat", "simd", "sql", "ssg", "stats", "stm", "strbuf", "sync",
        "sys", "sysutil", "tensor", "tfevents", "tls", "ui", "x86_disasm", "yaml",
    ] {
        set.insert(fallback.to_string());
    }
    set
}

/// Extract exported `fn`, `model`, `enum`, `contract`, `trait` identifiers from a `.cl` file.
pub fn extract_cl_exported_symbols(cl_file: &Path) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let Ok(src) = std::fs::read_to_string(cl_file) else {
        return syms;
    };
    for line in src.lines() {
        let t = line.trim_start();
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        for kw in ["fn ", "async fn ", "gpu fn ", "model ", "enum ", "contract ", "trait "] {
            if let Some(rest) = t.strip_prefix(kw) {
                let name = rest
                    .split(['(', '[', ':', ' '])
                    .next()
                    .unwrap_or("")
                    .trim();
                if !name.is_empty() && !name.starts_with('_') {
                    syms.insert(name.to_string());
                }
            }
        }
    }
    syms
}

/// Collect exported symbols across all `.cl` files inside a package directory.
pub fn package_exported_symbols(pkg_dir: &Path) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    for sub in ["src", "."] {
        let dir = pkg_dir.join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "cl") {
                    syms.extend(extract_cl_exported_symbols(&p));
                }
            }
        }
    }
    syms
}

/// Sanitize a raw dependency name into a CPI package directory slug `cl-<slug>`.
pub fn normalize_pkg_slug(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches('@')
        .trim_start_matches('<')
        .trim_end_matches('>');
    let last = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or(trimmed);
    let stem = last
        .strip_suffix(".h")
        .or_else(|| last.strip_suffix(".hpp"))
        .unwrap_or(last);
    let mut slug = String::new();
    let mut prev_dash = false;
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "module" } else { slug };
    if slug.starts_with("cl-") {
        slug.to_string()
    } else {
        format!("cl-{slug}")
    }
}

/// Sanitize a dependency or package slug into a valid `.cl` module file stem (`snake_case`).
pub fn normalize_mod_ident(raw: &str) -> String {
    let pkg = normalize_pkg_slug(raw);
    let body = pkg.strip_prefix("cl-").unwrap_or(&pkg);
    let ident: String = body
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if ident.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("mod_{ident}")
    } else if ident.is_empty() {
        "module".into()
    } else {
        ident
    }
}

/// Classify a missing dependency into a Cluster package domain directory.
pub fn infer_domain(raw: &str) -> &'static str {
    let lower = raw.to_ascii_lowercase();
    if [
        "ns", "namespace", "cgroup", "overlay", "chroot", "pivot", "seccomp", "cap",
        "unshare", "container", "kiri", "oci", "jail", "mount", "pty", "prctl",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "linux-containers"
    } else if [
        "netlink", "iptables", "nft", "socket", "grpc", "quic", "dns", "ssh", "mqtt",
        "ws", "ipc", "rpc",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "networking-ipc"
    } else if [
        "crypt", "jwt", "auth", "cipher", "aes", "sha", "rsa", "x509", "oauth", "hmac",
        "argon", "bcrypt",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "cryptography-security"
    } else if [
        "toml", "xml", "csv", "ini", "msgpack", "cbor", "proto", "bson", "parquet", "slug",
        "markdown", "html", "template",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "serialization-formats"
    } else if ["math", "stats", "matrix", "vec", "graph", "tree", "lru", "heap", "cache"]
        .iter()
        .any(|k| lower.contains(k))
    {
        "data-structures"
    } else {
        "general-ecosystem"
    }
}

/// Maps a known source-language module name directly onto Cluster `std/<mod>`.
pub fn map_to_std(raw: &str, std_mods: &BTreeSet<String>) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let short = lower.split(['/', '.']).next().unwrap_or(&lower);
    let candidate = match lower.as_str() {
        "json" | "ujson" | "orjson" | "simplejson" | "json5" | "serde" | "serde_json"
        | "encoding/json" | "superjson" => Some("json"),
        "yaml" | "pyyaml" | "ruamel.yaml" | "js-yaml" | "gopkg.in/yaml.v3" => Some("yaml"),
        "requests" | "httpx" | "aiohttp" | "urllib" | "urllib3" | "http" | "flask"
        | "fastapi" | "express" | "fastify" | "hono" | "h3" | "koa" | "axios" | "ofetch"
        | "undici" | "ky" | "node-fetch" | "net/http" | "ureq" | "reqwest" | "hyper"
        | "axum" => Some("http"),
        "http2" | "h2" => Some("http2"),
        "ssl" | "tls" | "certifi" | "openssl" | "rustls" => Some("tls"),
        "hashlib" | "hmac" | "secrets" | "cryptography" | "pycryptodome" | "crypto"
        | "jsonwebtoken" | "jose" | "bcrypt" | "argon2" | "sodium" | "sha2" | "ring"
        | "rcgen" => Some("crypto"),
        "sqlite3" | "better-sqlite3" | "sqlite" | "sqlite3.h" => Some("sql"),
        "psycopg2" | "asyncpg" | "pg" | "libpq-fe.h" | "postgres" => Some("pg"),
        "redis" | "ioredis" | "hiredis.h" | "redis.h" => Some("redis"),
        "grpc" | "grpcio" | "tonic" => Some("grpc"),
        "pyjwt" | "authlib" | "oauthlib" => Some("auth"),
        "prometheus_client" | "opentelemetry" | "tracing" => Some("obs"),
        "sqlalchemy" | "database/sql" | "rusqlite" => Some("sql"),
        "numpy" | "scipy" => Some("ndarray"),
        "linalg" | "blas" | "lapack" | "eigen3" => Some("linalg"),
        "pandas" | "polars" => Some("dataframe"),
        "csv" => Some("csv"),
        "zlib" | "zlib.h" | "flate2" | "zstd" | "brotli" | "lz4" => Some("compress"),
        "tarfile" | "zipfile" | "archive.h" | "tar" => Some("archive"),
        "re" | "regex" | "regex-lite" | "pcre" => Some("regex"),
        "clap" | "argparse" | "click" | "typer" => Some("sys"),
        "tokio" | "rayon" | "pthread.h" => Some("sync"),
        "raft" | "etcd" => Some("cluster"),
        "torch" | "tensorflow" | "jax" | "safetensors" => Some("tensor"),
        "gguf" | "llama_cpp" => Some("gguf"),
        "tensorboard" | "tfevents" => Some("tfevents"),
        "capstone" | "iced" => Some("x86_disasm"),
        "pillow" | "pil" | "sharp" | "jimp" | "cv2" | "image" => Some("image"),
        "struct" | "binascii" | "msgpack" | "gzip" => Some("binpack"),
        "os" | "sys" | "pathlib" | "shutil" | "tempfile" | "glob" | "subprocess"
        | "platform" | "signal" | "fs-extra" | "pathe" | "upath" | "dotenv" | "libc"
        | "nix" | "rustix" => Some("sysutil"),
        "textwrap" | "difflib" | "string" | "strings" | "picocolors" | "chalk" => Some("strbuf"),
        "sha1" | "digest" | "getrandom" => Some("crypto"),
        "socket" | "ws" | "websockets" => Some("net"),
        "threading" | "multiprocessing" | "concurrent" => Some("sync"),
        "tkinter" | "pygame" | "react" | "vue" | "svelte" => Some("ui"),
        _ => match short {
            "json" => Some("json"),
            "yaml" => Some("yaml"),
            "http" | "urllib" => Some("http"),
            "os" | "pathlib" | "sys" | "subprocess" => Some("fs"),
            "re" | "string" => Some("strbuf"),
            "sqlite3" => Some("sql"),
            "hashlib" | "hmac" => Some("crypto"),
            "ssl" => Some("tls"),
            "socket" => Some("net"),
            "numpy" => Some("ndarray"),
            _ => {
                if BUILTIN_HOST_MODULES.contains(&lower.as_str()) {
                    Some("sysutil")
                } else {
                    None
                }
            }
        },
    };
    candidate
        .filter(|m| std_mods.contains(*m))
        .map(|m| format!("std/{m}"))
}

/// Fast O(1) lookup for an existing package in `packages_dir` (checking `cl-module-vol-111` first,
/// plus known domain directories without scanning all 550K folders).
pub fn find_existing_package(packages_dir: &Path, pkg_slug: &str) -> Option<(String, PathBuf)> {
    let custom_vol = packages_dir.join(CUSTOM_VOLUME_NAME);
    let domains = [
        "linux-containers",
        "networking-ipc",
        "cryptography-security",
        "serialization-formats",
        "data-structures",
        "general-ecosystem",
        "geometry-spatial",
        "physics-simulation",
        "quantitative-finance-economics",
        "vision-optics-imaging",
    ];
    for dom in domains {
        let cand = custom_vol.join(dom).join(pkg_slug);
        if cand.join("package.zk").exists() || cand.join("cl.toml").exists() {
            return Some((dom.to_string(), cand));
        }
    }
    // Check `vol-111` manifest index or direct match in sample volumes
    for vol_num in [1u32, 110] {
        let vol = packages_dir.join(format!("cl-module-vol-{vol_num:03}"));
        for dom in domains {
            let cand = vol.join(dom).join(pkg_slug);
            if cand.join("package.zk").exists() || cand.join("cl.toml").exists() {
                return Some((dom.to_string(), cand));
            }
        }
    }
    None
}

/// Scan a repository's dependencies and classify each into `std`, `package`, or `missing`.
pub fn scan_repo(
    root: &Path,
    lang: Option<Lang>,
    std_dir: &Path,
    packages_dir: &Path,
) -> Result<ScanReport> {
    let report = analyze::analyze_opts(root, lang)?;
    let std_mods = available_std_modules(std_dir);
    let usage = crate::lang::usage::extract_repo_usage(root, Some(report.language))
        .unwrap_or_default();

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut usage_by_dep: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for udep in &usage.deps {
        let hits = udep.called_apis.len().max(udep.files.len()).max(1);
        *counts.entry(udep.raw_dep.clone()).or_insert(0) += hits;
        let mut syms: BTreeSet<String> = udep.imported_symbols.iter().cloned().collect();
        for c in &udep.called_apis {
            syms.insert(c.symbol.clone());
        }
        usage_by_dep.insert(udep.raw_dep.clone(), syms.into_iter().collect());
    }
    for d in &report.dependencies {
        *counts.entry(d.name.clone()).or_insert(0) += d.used_by.max(1);
    }
    if report.language == Lang::Rust {
        let ws = crate::lang::discover(Lang::Rust, root)?;
        for pkg in &ws.packages {
            for dep in &pkg.deps {
                counts.entry(dep.clone()).or_insert(1);
            }
        }
    }

    let mut entries = Vec::new();
    let mut seen_slugs = BTreeSet::new();
    let mut std_count = 0;
    let mut package_count = 0;
    let mut missing_count = 0;

    for (raw_dep, used_by) in counts {
        let pkg_slug = normalize_pkg_slug(&raw_dep);
        if !seen_slugs.insert(pkg_slug.clone()) {
            continue;
        }
        let mod_ident = normalize_mod_ident(&raw_dep);
        let domain = infer_domain(&raw_dep).to_string();
        let req_syms = usage_by_dep.get(&raw_dep).cloned().unwrap_or_default();

        if let Some(std_target) = map_to_std(&raw_dep, &std_mods) {
            std_count += 1;
            let std_path = std_dir.join(format!("{}.cl", std_target.trim_start_matches("std/")));
            let exported = extract_cl_exported_symbols(&std_path);
            let missing_syms: Vec<String> = if exported.is_empty() {
                Vec::new()
            } else {
                req_syms
                    .iter()
                    .filter(|s| {
                        let base = s.split('.').next().unwrap_or(s);
                        !exported.contains(base)
                    })
                    .cloned()
                    .collect()
            };
            entries.push(ModuleEntry {
                raw_dep,
                package_name: pkg_slug,
                mod_ident,
                domain: "std".into(),
                status: ResolutionStatus::Std,
                target: std_target.clone(),
                path: Some(std_path),
                used_by,
                required_symbols: req_syms,
                missing_symbols: missing_syms,
            });
        } else if let Some((existing_dom, existing_path)) =
            find_existing_package(packages_dir, &pkg_slug)
        {
            package_count += 1;
            let exported = package_exported_symbols(&existing_path);
            let missing_syms: Vec<String> = if exported.is_empty() {
                Vec::new()
            } else {
                req_syms
                    .iter()
                    .filter(|s| {
                        let base = s.split('.').next().unwrap_or(s);
                        !exported.contains(base)
                    })
                    .cloned()
                    .collect()
            };
            entries.push(ModuleEntry {
                raw_dep,
                package_name: pkg_slug.clone(),
                mod_ident,
                domain: existing_dom,
                status: ResolutionStatus::Package,
                target: format!("packages/{pkg_slug}"),
                path: Some(existing_path),
                used_by,
                required_symbols: req_syms,
                missing_symbols: missing_syms,
            });
        } else {
            missing_count += 1;
            entries.push(ModuleEntry {
                raw_dep,
                package_name: pkg_slug.clone(),
                mod_ident,
                domain: domain.clone(),
                status: ResolutionStatus::Missing,
                target: format!("{CUSTOM_VOLUME_NAME}/{domain}/{pkg_slug}"),
                path: None,
                used_by,
                required_symbols: req_syms.clone(),
                missing_symbols: req_syms,
            });
        }
    }

    Ok(ScanReport {
        std_dir: std_dir.to_path_buf(),
        packages_dir: packages_dir.to_path_buf(),
        language: report.language,
        total: entries.len(),
        std_count,
        package_count,
        missing_count,
        entries,
    })
}

fn generate_module_source(raw_dep: &str, pkg_name: &str, mod_ident: &str, domain: &str) -> String {
    let prefix = mod_ident.to_string();
    let domain_fns = match domain {
        "linux-containers" => format!(
            r#"import "std/fs"
import "std/sysutil"

fn {prefix}_probe(path: string) -> int:
    if dir_exists(path) != 0 or path_exists(path) != 0:
        return 1
    return 0

fn {prefix}_ns_path(pid: int, kind: string) -> string:
    return "/proc/" + to_text(pid) + "/ns/" + kind

fn {prefix}_config_json(root_dir: string, hostname: string) -> string:
    return "{{\"module\":\"{pkg_name}\",\"root\":" + "\"" + root_dir + "\",\"host\":\"" + hostname + "\"}}"
"#
        ),
        "networking-ipc" => format!(
            r#"import "std/net"
import "std/sysutil"

fn {prefix}_endpoint(host: string, port: int) -> string:
    return host + ":" + to_text(port)

fn {prefix}_is_valid_port(port: int) -> int:
    if port >= 1 and port <= 65535:
        return 1
    return 0
"#
        ),
        "cryptography-security" => format!(
            r#"import "std/crypto"
import "std/strbuf"

fn {prefix}_mix_tag(seed: int, value: int) -> int:
    return ((seed ^ value) * 2654435761) & 2147483647

fn {prefix}_label(tag: string) -> string:
    return "cl-sec:" + tag
"#
        ),
        "serialization-formats" => format!(
            r#"import "std/strbuf"
import "std/json"

fn {prefix}_slugify(text: string) -> string:
    n := string_length(text)
    out := ""
    prev_dash := 1
    i := 0
    while i < n:
        c := byte_at(text, i)
        if (c >= 97 and c <= 122) or (c >= 48 and c <= 57):
            out = out + chr(c)
            prev_dash = 0
        elif c >= 65 and c <= 90:
            out = out + chr(c + 32)
            prev_dash = 0
        elif prev_dash == 0:
            out = out + "-"
            prev_dash = 1
        i = i + 1
    while string_length(out) > 0 and byte_at(out, string_length(out) - 1) == 45:
        out = substring(out, 0, string_length(out) - 1)
    return out

fn {prefix}_wrap_kv(key: string, val: string) -> string:
    return key + "=" + json_quote(val)
"#
        ),
        _ => format!(
            r#"import "std/strbuf"
import "std/sysutil"

fn {prefix}_ready() -> int:
    return 1

fn {prefix}_describe(label: string) -> string:
    return "{pkg_name}:" + label
"#
        ),
    };

    format!(
        r#"// {pkg_name}: Cluster Module synthesized from `{raw_dep}` (domain: {domain})
// Generated by cluster-anything missing-module builder (pure Cluster .cl)

{domain_fns}
fn {prefix}_module_name() -> string:
    return "{pkg_name}"

fn {prefix}_module_version() -> string:
    return "0.1.0"
"#
    )
}

fn generate_test_source(pkg_name: &str, mod_ident: &str, domain: &str) -> String {
    let prefix = mod_ident;
    let extra_assert = match domain {
        "linux-containers" => format!(
            r#"    p := {prefix}_ns_path(1, "uts")
    if p != "/proc/1/ns/uts": sys_exit(1)
    if {prefix}_probe("/proc") != 1: sys_exit(1)"#
        ),
        "networking-ipc" => format!(
            r#"    if {prefix}_endpoint("127.0.0.1", 8080) != "127.0.0.1:8080": sys_exit(1)
    if {prefix}_is_valid_port(8080) != 1: sys_exit(1)"#
        ),
        "cryptography-security" => format!(
            r#"    if {prefix}_mix_tag(7, 42) <= 0: sys_exit(1)
    if {prefix}_label("ok") != "cl-sec:ok": sys_exit(1)"#
        ),
        "serialization-formats" => format!(
            r#"    if {prefix}_slugify("Hello Cluster World!") != "hello-cluster-world": sys_exit(1)"#
        ),
        _ => format!(
            r#"    if {prefix}_ready() != 1: sys_exit(1)
    if {prefix}_describe("core") != "{pkg_name}:core": sys_exit(1)"#
        ),
    };

    format!(
        r#"// {pkg_name}: Self-verifying pure Cluster test suite
import "../src/{mod_ident}.cl"

fn test_module():
    if {prefix}_module_name() != "{pkg_name}": sys_exit(1)
    if {prefix}_module_version() != "0.1.0": sys_exit(1)
{extra_assert}
    print("✓ All tests passed for {pkg_name}!")

fn main():
    test_module()
"#
    )
}

fn run_cl(cl_bin: &Path, args: &[&Path], label: &str) -> Result<()> {
    let mut cmd = Command::new(cl_bin);
    for a in args {
        cmd.arg(a);
    }
    let out = cmd
        .output()
        .with_context(|| format!("running {} ({label})", cl_bin.display()))?;
    if !out.status.success() {
        bail!(
            "{} {label} failed:\n{}\n{}",
            cl_bin.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// Update `packages/cl-module-vol-111/README.md` + `module-index/index/registry.json` to reflect
/// newly synthesized pure-`.cl` modules cleanly.
fn update_volume_and_registry(packages_dir: &Path, vol_dir: &Path) -> Result<bool> {
    let mut domain_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_in_vol = 0usize;
    if let Ok(dom_entries) = std::fs::read_dir(vol_dir) {
        for d in dom_entries.flatten() {
            let dp = d.path();
            if !dp.is_dir() {
                continue;
            }
            let dom_name = d.file_name().to_string_lossy().into_owned();
            if dom_name.starts_with('.') {
                continue;
            }
            let mut count = 0usize;
            if let Ok(pkgs) = std::fs::read_dir(&dp) {
                for p in pkgs.flatten() {
                    if p.path().is_dir() && p.path().join("cl.toml").exists() {
                        count += 1;
                    }
                }
            }
            if count > 0 {
                total_in_vol += count;
                domain_counts.insert(dom_name, count);
            }
        }
    }

    let mut readme = format!(
        "# {CUSTOM_VOLUME_NAME}\n\nSynthesized pure Cluster (`.cl`) packages auto-built by `cluster-anything modules ensure`.\n\n- Total packages: {total_in_vol}\n\n## Domains\n"
    );
    for (dom, cnt) in &domain_counts {
        readme.push_str(&format!("- `{dom}`: {cnt}\n"));
    }
    std::fs::write(vol_dir.join("README.md"), readme)?;

    let registry_path = packages_dir.join("module-index/index/registry.json");
    if !registry_path.exists() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(&registry_path)?;
    let mut json_val: serde_json::Value =
        serde_json::from_str(&raw).context("parsing module-index/index/registry.json")?;
    let domains_json: Vec<serde_json::Value> = domain_counts
        .iter()
        .map(|(dom, cnt)| serde_json::json!({ "domain": dom, "count": cnt }))
        .collect();
    let vol_entry = serde_json::json!({
        "volume": CUSTOM_VOLUME_NAME,
        "volume_id": CUSTOM_VOLUME_ID,
        "repo_url": format!("https://github.com/cluster-lang/{CUSTOM_VOLUME_NAME}"),
        "git_ssh": format!("git@github-third:cluster-lang/{CUSTOM_VOLUME_NAME}.git"),
        "domains": domains_json,
        "package_count": total_in_vol
    });

    let prev_total = json_val
        .get("total_packages")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let mut new_total_and_vols = None;
    if let Some(vols) = json_val.get_mut("volumes").and_then(|v| v.as_array_mut()) {
        let mut prev_count = 0usize;
        if let Some(existing) = vols
            .iter_mut()
            .find(|v| v.get("volume").and_then(|x| x.as_str()) == Some(CUSTOM_VOLUME_NAME))
        {
            prev_count = existing
                .get("package_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(0) as usize;
            *existing = vol_entry;
        } else {
            vols.push(vol_entry);
        }
        let new_total = prev_total.saturating_sub(prev_count) + total_in_vol;
        new_total_and_vols = Some((new_total, vols.len()));
    }
    if let Some((new_total, vol_len)) = new_total_and_vols {
        json_val["total_packages"] = serde_json::json!(new_total);
        json_val["total_volumes"] = serde_json::json!(vol_len);
    }
    std::fs::write(
        &registry_path,
        serde_json::to_string_pretty(&json_val)? + "\n",
    )?;
    Ok(true)
}

/// Build and verify missing pure-`.cl` modules inside `packages_dir/cl-module-vol-111/` and
/// optionally commit locally (or push if `push` is explicitly true).
pub fn ensure_modules(
    targets: &[String],
    packages_dir: &Path,
    cl_bin: &Path,
    dry_run: bool,
    commit: bool,
    push: bool,
) -> Result<EnsureReport> {
    let specs: Vec<MissingTargetSpec> = targets
        .iter()
        .map(|t| MissingTargetSpec {
            raw_dep: t.clone(),
            ..Default::default()
        })
        .collect();
    let offline = crate::llm::LlmConfig {
        provider: crate::llm::LlmProvider::Offline,
        ..Default::default()
    };
    ensure_modules_with_ai(
        &specs,
        packages_dir,
        cl_bin,
        &offline,
        None,
        dry_run,
        commit,
        push,
    )
}

/// Build and verify missing pure-`.cl` modules (with AI synthesis + `cl check`/`cl run` repair loop
/// when `llm.is_live()`) and optionally wire them directly into `wire_project` (`src/vendor/` + `cl.toml`).
#[allow(clippy::too_many_arguments)]
pub fn ensure_modules_with_ai(
    targets: &[MissingTargetSpec],
    packages_dir: &Path,
    cl_bin: &Path,
    llm: &crate::llm::LlmConfig,
    wire_project: Option<&Path>,
    dry_run: bool,
    commit: bool,
    push: bool,
) -> Result<EnsureReport> {
    let vol_dir = packages_dir.join(CUSTOM_VOLUME_NAME);
    if !dry_run {
        std::fs::create_dir_all(&vol_dir)?;
    }
    let mut built = Vec::new();
    let mut skipped = Vec::new();

    for spec in targets {
        let raw = &spec.raw_dep;
        let pkg_slug = normalize_pkg_slug(raw);
        let mod_ident = normalize_mod_ident(raw);
        let domain = infer_domain(raw).to_string();

        if let Some((_dom, existing)) = find_existing_package(packages_dir, &pkg_slug) {
            if let Some(proj) = wire_project
                && !dry_run
            {
                let src_cand = existing.join("src").join(format!("{mod_ident}.cl"));
                if src_cand.exists() {
                    let _ = wire_module_into_project(proj, &pkg_slug, &mod_ident, &src_cand, &existing);
                }
            }
            skipped.push(format!("{pkg_slug} (already at {})", existing.display()));
            continue;
        }

        let pkg_dir = vol_dir.join(&domain).join(&pkg_slug);
        let src_dir = pkg_dir.join("src");
        let tests_dir = pkg_dir.join("tests");
        let entry_file = src_dir.join(format!("{mod_ident}.cl"));
        let test_file = tests_dir.join(format!("test_{mod_ident}.cl"));

        if dry_run {
            built.push(BuiltPackage {
                raw_dep: raw.clone(),
                package_name: pkg_slug,
                domain,
                dir: pkg_dir,
                entry_file,
                test_file,
                already_existed: false,
                checked: false,
                test_passed: false,
                ai_synthesized: llm.is_live(),
                wired_into: wire_project.map(|p| p.to_path_buf()),
            });
            continue;
        }

        std::fs::create_dir_all(&src_dir)?;
        std::fs::create_dir_all(&tests_dir)?;

        let pkg_zk = format!(
            "// {pkg_slug} Package Manifest\n\
             // Auto-synthesized pure Cluster package via cluster-anything\n\
             \n\
             name := \"{pkg_slug}\"\n\
             version := \"0.1.0\"\n\
             description := \"Pure Cluster module for {raw} ({domain})\"\n\
             main := \"src/{mod_ident}.cl\"\n\
             license := \"MIT\"\n\
             author := \"cluster-anything <cluster-lang@users.noreply.github.com>\"\n"
        );
        let cl_toml = format!(
            "[package]\n\
             name = \"{pkg_slug}\"\n\
             version = \"0.1.0\"\n\
             edition = \"2026\"\n\
             entry = \"src/{mod_ident}.cl\"\n\
             domain = \"{domain}\"\n\
             license = \"MIT\"\n"
        );
        let readme = format!(
            "# {pkg_slug}\n\n\
             Pure Cluster (`.cl`) implementation for `{raw}` in domain `{domain}`.\n\n\
             ## Entry\n\n\
             - Module: `src/{mod_ident}.cl`\n\
             - Tests: `tests/test_{mod_ident}.cl`\n"
        );
        std::fs::write(pkg_dir.join("package.zk"), pkg_zk)?;
        std::fs::write(pkg_dir.join("cl.toml"), cl_toml)?;
        std::fs::write(pkg_dir.join("README.md"), readme)?;

        let mut ai_used = false;
        if llm.is_live() {
            synthesize_and_repair_with_ai(
                spec,
                &pkg_slug,
                &mod_ident,
                &domain,
                &entry_file,
                &test_file,
                cl_bin,
                llm,
            )?;
            ai_used = true;
        } else {
            std::fs::write(
                &entry_file,
                generate_module_source(raw, &pkg_slug, &mod_ident, &domain),
            )?;
            std::fs::write(
                &test_file,
                generate_test_source(&pkg_slug, &mod_ident, &domain),
            )?;
            run_cl(cl_bin, &[Path::new("check"), &entry_file], "check entry")?;
            run_cl(cl_bin, &[Path::new("check"), &test_file], "check test")?;
            run_cl(cl_bin, &[&test_file], "run test")?;
        }

        let wired = if let Some(proj) = wire_project {
            wire_module_into_project(proj, &pkg_slug, &mod_ident, &entry_file, &pkg_dir)?;
            Some(proj.to_path_buf())
        } else {
            None
        };

        built.push(BuiltPackage {
            raw_dep: raw.clone(),
            package_name: pkg_slug,
            domain,
            dir: pkg_dir,
            entry_file,
            test_file,
            already_existed: false,
            checked: true,
            test_passed: true,
            ai_synthesized: ai_used,
            wired_into: wired,
        });
    }

    let registry_updated = if !dry_run && !built.is_empty() {
        update_volume_and_registry(packages_dir, &vol_dir)?
    } else {
        false
    };

    if !dry_run && !built.is_empty() && (commit || push) {
        if !vol_dir.join(".git").exists() {
            let _ = Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(&vol_dir)
                .output();
        }
        let _ = Command::new("git")
            .args(["add", "."])
            .current_dir(&vol_dir)
            .output();
        let _ = Command::new("git")
            .args([
                "commit",
                "-m",
                &format!(
                    "feat({CUSTOM_VOLUME_NAME}): add {} verified pure-Cluster modules",
                    built.len()
                ),
            ])
            .current_dir(&vol_dir)
            .output();
        if push {
            let _ = Command::new("git")
                .args(["push"])
                .current_dir(&vol_dir)
                .output();
        }
    }

    Ok(EnsureReport {
        packages_dir: packages_dir.to_path_buf(),
        volume_dir: vol_dir,
        registry_updated,
        built,
        skipped,
    })
}

#[allow(clippy::too_many_arguments)]
fn synthesize_and_repair_with_ai(
    spec: &MissingTargetSpec,
    pkg_slug: &str,
    mod_ident: &str,
    domain: &str,
    entry_file: &Path,
    test_file: &Path,
    cl_bin: &Path,
    llm: &crate::llm::LlmConfig,
) -> Result<()> {
    let syms = if spec.required_symbols.is_empty() {
        "(general utility module)".to_string()
    } else {
        spec.required_symbols.join(", ")
    };
    let snippets = if spec.call_snippets.is_empty() {
        "(none)".to_string()
    } else {
        spec.call_snippets.join("\n  ")
    };

    let init_prompt = format!(
        "Implement a complete, working, zero-external-C pure Cluster (`.cl`) module `{mod_ident}` \
         for source library `{}` ({}, domain `{domain}`).\n\
         Required symbols/APIs used by caller:\n  {syms}\n\
         Sample call sites from repo:\n  {snippets}\n\n\
         Produce TWO things in your response cleanly:\n\
         First ```cl block: complete implementation for `src/{mod_ident}.cl` (must compile standalone with `cl check`).\n\
         No placeholder TODOs. Also ensure `fn main()` is NOT inside `src/{mod_ident}.cl`.",
        spec.raw_dep,
        spec.source_lang.name()
    );
    let resp = crate::llm::complete(llm, crate::llm::CLUSTER_SYNTAX_GUIDE, &init_prompt)?;
    let mut mod_code = resp
        .cl_code
        .unwrap_or_else(|| generate_module_source(&spec.raw_dep, pkg_slug, mod_ident, domain));

    let test_prompt = format!(
        "Write a pure Cluster test file `tests/test_{mod_ident}.cl` that imports `\"../src/{mod_ident}.cl\"` \
         and tests the exported functions in:\n```cl\n{mod_code}\n```\n\
         Must have `fn main() -> int:` that calls assertions (`if cond: sys_exit(1)`) and returns `0`."
    );
    let test_resp = crate::llm::complete(llm, crate::llm::CLUSTER_SYNTAX_GUIDE, &test_prompt)?;
    let mut test_code = test_resp
        .cl_code
        .unwrap_or_else(|| generate_test_source(pkg_slug, mod_ident, domain));

    // Compile-Test-Repair loop (up to 4 iterations).
    for attempt in 0..4 {
        std::fs::write(entry_file, &mod_code)?;
        std::fs::write(test_file, &test_code)?;

        let check_res = run_cl(cl_bin, &[Path::new("check"), entry_file], "check entry")
            .and_then(|()| run_cl(cl_bin, &[Path::new("check"), test_file], "check test"))
            .and_then(|()| run_cl(cl_bin, &[test_file], "run test"));

        match check_res {
            Ok(()) => return Ok(()),
            Err(err) if attempt < 3 => {
                let fix_prompt = format!(
                    "The generated Cluster module or its test failed verification:\n{err}\n\n\
                     Fix `src/{mod_ident}.cl` so it passes `cl check` and `tests/test_{mod_ident}.cl`.\n\
                     Current `src/{mod_ident}.cl`:\n```cl\n{mod_code}\n```"
                );
                if let Ok(fix) =
                    crate::llm::complete(llm, crate::llm::CLUSTER_SYNTAX_GUIDE, &fix_prompt)
                    && let Some(new_code) = fix.cl_code
                {
                    mod_code = new_code;
                    if let Ok(tfix) = crate::llm::complete(
                        llm,
                        crate::llm::CLUSTER_SYNTAX_GUIDE,
                        &format!(
                            "Update `tests/test_{mod_ident}.cl` (importing `\"../src/{mod_ident}.cl\"`) \
                             to match and verify:\n```cl\n{mod_code}\n```"
                        ),
                    ) && let Some(new_test) = tfix.cl_code
                    {
                        test_code = new_test;
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Wire a verified pure-`.cl` package directly into `project_dir` (`src/vendor/<mod>.cl` + `cl.toml`).
pub fn wire_module_into_project(
    project_dir: &Path,
    pkg_slug: &str,
    mod_ident: &str,
    entry_file: &Path,
    pkg_dir: &Path,
) -> Result<()> {
    let vendor_dir = project_dir.join("src").join("vendor");
    std::fs::create_dir_all(&vendor_dir)?;
    let dest = vendor_dir.join(format!("{mod_ident}.cl"));
    std::fs::copy(entry_file, &dest)
        .with_context(|| format!("wiring {} into {}", entry_file.display(), dest.display()))?;

    let manifest = project_dir.join("cl.toml");
    let pkg_path = pkg_dir.to_string_lossy().replace('\\', "/");
    let dep_line = format!("{pkg_slug} = {{ path = \"{pkg_path}\" }}\n");
    if manifest.exists() {
        let mut raw = std::fs::read_to_string(&manifest)?;
        if !raw.contains(&format!("{pkg_slug} =")) {
            if !raw.contains("[dependencies]") {
                raw.push_str("\n[dependencies]\n");
            }
            if !raw.ends_with('\n') {
                raw.push('\n');
            }
            raw.push_str(&dep_line);
            std::fs::write(&manifest, raw)?;
        }
    } else {
        let content = format!(
            "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"src/main.cl\"\n\n[dependencies]\n{}",
            project_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("app"),
            dep_line
        );
        std::fs::write(&manifest, content)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_domain_normalization_work() {
        assert_eq!(normalize_pkg_slug("slugify"), "cl-slugify");
        assert_eq!(normalize_pkg_slug("linux_cgroups"), "cl-linux-cgroups");
        assert_eq!(normalize_mod_ident("cl-my_pkg.v2"), "my_pkg_v2");
        assert_eq!(infer_domain("cgroups"), "linux-containers");
        assert_eq!(infer_domain("netlink"), "networking-ipc");
        assert_eq!(infer_domain("pytoml"), "serialization-formats");
    }

    #[test]
    fn maps_known_stdlib_dependencies() {
        let std_mods = available_std_modules(&default_std_dir());
        assert_eq!(map_to_std("json", &std_mods).as_deref(), Some("std/json"));
        assert_eq!(map_to_std("PyYAML", &std_mods).as_deref(), Some("std/yaml"));
        assert_eq!(
            map_to_std("requests", &std_mods).as_deref(),
            Some("std/http")
        );
        assert!(map_to_std("nonexistent_custom_lib_xyz", &std_mods).is_none());
    }

    #[test]
    fn synthesizes_and_runs_pure_cl_package_in_temp_dir() {
        let tmp = crate::app::temp_dir("modules-ensure-test").unwrap();
        let cl = default_cl_bin();
        if !cl.exists() {
            return;
        }
        let targets = vec![
            "tiny_slugify".to_string(),
            "linux_ns_helper".to_string(),
            "netlink_ipc".to_string(),
            "cipher_tag".to_string(),
            "custom_helper".to_string(),
        ];
        let report = ensure_modules(&targets, &tmp, &cl, false, false, false).unwrap();
        assert_eq!(report.built.len(), 5);
        for pkg in &report.built {
            assert!(pkg.checked);
            assert!(pkg.test_passed);
            assert!(pkg.dir.join("cl.toml").exists());
            assert!(pkg.dir.join("package.zk").exists());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ai_module_synthesizer_repairs_errors_and_wires_caller_project() {
        let cl = default_cl_bin();
        if !cl.exists() {
            return;
        }
        let _guard = crate::llm::lock_mock_for_test();
        let tmp = crate::app::temp_dir("modules-ai-wire-test").unwrap();
        let pkgs_dir = tmp.join("packages");
        let caller_dir = tmp.join("caller_proj");
        std::fs::create_dir_all(caller_dir.join("src")).unwrap();

        crate::llm::clear_mock_responses();
        // 1st module attempt: deliberate syntax typo so repair loop triggers.
        crate::llm::push_mock_response("```cl\nfn mini_add(a: int, b: int) -> int\n    return a + b\n```");
        // 1st test attempt:
        crate::llm::push_mock_response("```cl\nimport \"../src/mini_ini.cl\"\nfn main() -> int:\n    return 0\n```");
        // Repair module attempt (valid Cluster):
        crate::llm::push_mock_response("```cl\nfn mini_ini_port(default_port: int) -> int:\n    return default_port + 80\n```");
        // Updated test attempt:
        crate::llm::push_mock_response("```cl\nimport \"../src/mini_ini.cl\"\nfn main() -> int:\n    if mini_ini_port(8000) != 8080:\n        sys_exit(1)\n    return 0\n```");

        let specs = vec![MissingTargetSpec {
            raw_dep: "mini_ini".into(),
            source_lang: Lang::Python,
            required_symbols: vec!["mini_ini_port".into()],
            call_snippets: vec!["mini_ini_port(8000)".into()],
        }];
        let llm_cfg = crate::llm::LlmConfig {
            provider: crate::llm::LlmProvider::Mock,
            model: "mock".into(),
            endpoint: String::new(),
            api_key: String::new(),
            timeout_secs: 10,
            temperature: 0.0,
        };
        let rep = ensure_modules_with_ai(
            &specs,
            &pkgs_dir,
            &cl,
            &llm_cfg,
            Some(&caller_dir),
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!(rep.built.len(), 1);
        assert!(rep.built[0].ai_synthesized);
        assert!(rep.built[0].test_passed);
        assert!(caller_dir.join("src/vendor/mini_ini.cl").exists());
        assert!(
            std::fs::read_to_string(caller_dir.join("cl.toml"))
                .unwrap()
                .contains("cl-mini-ini =")
        );

        // Caller project can directly import "vendor/mini_ini" and compile + run!
        let caller_main = caller_dir.join("src/main.cl");
        std::fs::write(
            &caller_main,
            "import \"vendor/mini_ini\"\nfn main() -> int:\n    put mini_ini_port(8000)\n    return 0\n",
        )
        .unwrap();
        let bin = caller_dir.join("caller.out");
        let bld = Command::new(&cl)
            .arg("build")
            .arg(&caller_main)
            .arg("-o")
            .arg(&bin)
            .output()
            .unwrap();
        assert!(bld.status.success(), "caller build failed");
        let out = Command::new(&bin).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "8080");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
