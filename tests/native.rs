//! Bridges built for real: compile the generated crate, load it from the original language and
//! replay the recording. Run on every CI platform, since linking differs between them.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use cluster_anything::bridge::{self, Kind};
use cluster_anything::harness::{self, DiffOptions, RecordOptions};

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "rust-anything-native-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
}

/// Bridge `unit`, record the original, port `name` with `body`, build, and replay.
fn round_trip(root: &Path, unit: &str, kind: Kind, name: &str, body: &str) {
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root,
        unit,
        kind: Some(kind),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 0, "{recorded:?}");

    let port_path = dir.join("src/port.rs");
    let port = std::fs::read_to_string(&port_path).unwrap();
    let start = port
        .find(&format!("pub fn {name}("))
        .unwrap_or_else(|| panic!("no {name} in\n{port}"));
    let open = start + port[start..].find('{').unwrap();
    let close = open + port[open..].find("\n}").unwrap();
    let ported = format!("{}{{\n    {body}{}", &port[..open], &port[close..]);
    std::fs::write(&port_path, ported).unwrap();

    harness::build(&dir).unwrap();
    let outcome = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap();
    assert_eq!(
        (outcome.failed, outcome.passed),
        (0, outcome.total),
        "{:#?}",
        outcome.mismatches
    );

    std::fs::write(&port_path, std::fs::read(&port_path).unwrap()).unwrap();
    let stale = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap_err();
    assert!(
        format!("{stale:#}").contains("rust-anything build"),
        "{stale:#}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn napi_addon_builds_loads_and_matches_in_space_and_unicode_path() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi path with spaces ünïcøde",
        &[
            ("package.json", r#"{"name":"shout","version":"0.1.0"}"#),
            (
                "src/shout.ts",
                "export function shout(text: string): string {\n  return text + \"!\";\n}\n",
            ),
        ],
    );
    round_trip(
        &root,
        "src/shout.ts",
        Kind::Napi,
        "shout",
        "Ok(format!(\"{text}!\"))",
    );
}

#[test]
fn pyo3_extension_builds_imports_and_matches() {
    if common::python().is_none() {
        return;
    }
    let root = project(
        "pyo3",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"shout\"\nversion = \"0.1.0\"\n",
            ),
            (
                "shout/__init__.py",
                "def shout(text: str) -> str:\n    return text + \"!\"\n",
            ),
        ],
    );
    round_trip(
        &root,
        "shout/",
        Kind::Pyo3,
        "shout",
        "Ok(format!(\"{text}!\"))",
    );
}

#[test]
fn pyo3_bytes_bridge_accepts_bytes_bytearray_memoryview_and_returns_bytes() {
    let Some(python) = common::python() else {
        return;
    };
    let root = project(
        "pyo3-bytes",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"crc\"\nversion = \"0.1.0\"\n",
            ),
            (
                "crc/__init__.py",
                "def xor_bytes(data: bytes, mask: int) -> bytes:\n\
                 \x20   return bytes((b ^ (mask & 0xFF)) for b in data)\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "crc/",
        kind: Some(Kind::Pyo3),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();

    let port_path = dir.join("src/port.rs");
    let port = std::fs::read_to_string(&port_path).unwrap();
    assert!(
        port.contains("pub fn xor_bytes(data: Vec<u8>, mask: i64) -> Result<Vec<u8>, String>"),
        "{port}"
    );

    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 20,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 0, "{recorded:?}");

    let start = port.find("pub fn xor_bytes(").unwrap();
    let open = start + port[start..].find('{').unwrap();
    let close = open + port[open..].find("\n}").unwrap();
    let ported = format!(
        "{}{{\n    Ok(data.into_iter().map(|b| b ^ (mask as u8)).collect()){}",
        &port[..open],
        &port[close..]
    );
    std::fs::write(&port_path, ported).unwrap();

    harness::build(&dir).unwrap();
    let outcome = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap();
    assert_eq!(
        (outcome.failed, outcome.passed),
        (0, outcome.total),
        "{:#?}",
        outcome.mismatches
    );

    let check = Command::new(python)
        .env("PYTHONPATH", dir.join("python"))
        .args([
            "-c",
            "import crc_rs as m\n\
             for inp in (b'abc', bytearray(b'abc'), memoryview(b'abc'), memoryview(b'axbxc')[::2]):\n\
             \x20   out = m.xor_bytes(inp, 1)\n\
             \x20   assert type(out) is bytes, type(out)\n\
             \x20   assert out == bytes(b ^ 1 for b in b'abc'), out\n",
        ])
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pyo3_float_param_with_integer_default_builds_and_matches() {
    if common::python().is_none() {
        return;
    }
    let root = project(
        "pyo3-float-default",
        &[(
            "scale.py",
            "def scale(x: float, factor: float = 2) -> float:\n    return float(x) * float(factor)\n",
        )],
    );
    round_trip(&root, "scale.py", Kind::Pyo3, "scale", "Ok(x * factor)");
}

/// A freshly bridged crate is all `unimplemented!` stubs: replaying it must pass no case, even
/// where the original throws the same kind of error a panic turns into.
fn stubs_fail(root: &Path, unit: &str, kind: Option<Kind>, program: &str) {
    if !common::have(program) {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "rust-anything-stubs-{}-{}",
        root.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root,
        unit,
        kind,
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 20,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(
        recorded.errors > 0,
        "{}: no recorded case throws, so this proves nothing",
        root.display()
    );
    harness::build(&dir).unwrap();
    let outcome = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(outcome.passed, 0, "a stub matched {outcome:#?}");
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn unported_stubs_never_match_in_typescript() {
    stubs_fail(
        &fixture("classes"),
        "src/stats.ts",
        Some(Kind::Napi),
        "node",
    );
}

#[test]
fn unported_stubs_never_match_in_python() {
    let Some(python) = common::python() else {
        return;
    };
    stubs_fail(&fixture("python"), "src/textkit/", None, python);
}

#[test]
fn unported_stubs_never_match_a_ruby_runtime_error() {
    if cfg!(windows) {
        eprintln!(
            "skipped: RubyInstaller's Ruby is built with MinGW, and an MSVC Rust extension cannot load into it"
        );
        return;
    }
    if !common::have_ruby_3() {
        return;
    }
    let root = project(
        "stubs-ruby",
        &[
            ("shout.gemspec", ""),
            (
                "lib/shout.rb",
                "module Shout\n  def self.shout(s)\n    raise \"empty\" if s.empty?\n    s + \"!\"\n  end\nend\n",
            ),
        ],
    );
    stubs_fail(&root, "lib/shout.rb", None, "ruby");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unported_stubs_never_match_a_java_runtime_exception() {
    let root = project(
        "stubs-java",
        &[
            (
                "pom.xml",
                "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <groupId>com.example</groupId>\n  <artifactId>shout</artifactId>\n  <version>0.1.0</version>\n</project>\n",
            ),
            (
                "src/main/java/com/example/shout/Shout.java",
                "package com.example.shout;\n\npublic final class Shout {\n    public static String shout(String s) {\n        if (s.isEmpty()) {\n            throw new RuntimeException(\"empty\");\n        }\n        return s + \"!\";\n    }\n}\n",
            ),
        ],
    );
    stubs_fail(&root, "src/main/java/com/example/shout/", None, "java");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unported_stubs_never_match_a_go_panic() {
    let root = project(
        "stubs-go",
        &[
            ("go.mod", "module example.com/shout\n\ngo 1.22\n"),
            (
                "shout/shout.go",
                "package shout\n\nfunc Shout(s string) string {\n\tif s == \"\" {\n\t\tpanic(\"empty\")\n\t}\n\treturn s + \"!\"\n}\n",
            ),
        ],
    );
    stubs_fail(&root, "shout/", None, "go");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn napi_errors_keep_their_class_and_async_exports_reject() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi-errors",
        &[
            ("package.json", r#"{"name":"guard","version":"0.1.0"}"#),
            (
                "src/guard.ts",
                "export function check(text: string): string {\n  if (text === '') throw new TypeError('empty');\n  return text;\n}\n\
                 export async function later(text: string): Promise<string> {\n  return text;\n}\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/guard.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let port = port
        .replacen(
            "unimplemented!(\"port `check` from src/guard.ts\")",
            "if text.is_empty() { return Err(\"TypeError: empty\".into()); }\n    Ok(text)",
            1,
        )
        .replacen(
            "unimplemented!(\"port `later` from src/guard.ts\")",
            "panic!(\"boom\")",
            1,
        );
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const m = require(process.argv[1])
const out = []
try { m.check('') } catch (e) { out.push(e instanceof TypeError, e.message) }
try { m.check('a\uD800') } catch (e) { out.push(e instanceof TypeError && /lone surrogate/.test(e.message)) }
let threw = false
const p = (() => { try { return m.later(5) } catch { threw = true } })()
out.push(!threw && p instanceof Promise)
;(p ? p.catch(e => e.name) : Promise.resolve(null)).then(name => {
  out.push(name)
  return m.later('x').catch(e => e.code)
}).then(code => { out.push(code); console.log(JSON.stringify(out)) })
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        stdout.trim(),
        r#"[true,"empty",true,true,"TypeError","RUST_PANIC"]"#,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn napi_carries_bytes_maps_sets_dates_and_bigints() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi-types",
        &[
            ("package.json", r#"{"name":"types","version":"0.1.0"}"#),
            (
                "src/types.ts",
                "export function size(m: Map<string, number>): number { return m.size }\n\
                 export function echo(b: Uint8Array): Uint8Array { return b }\n\
                 export function big(n: bigint): bigint { return n * 2n }\n\
                 export function day(d: Date): Date { return d }\n\
                 export function keys(s: Set<string>): Set<string> { return s }\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/types.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let mut port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    for (name, body) in [
        (
            "size",
            "Ok(m[\"$map\"].as_array().map_or(0, Vec::len) as f64)",
        ),
        ("echo", "Ok(b)"),
        (
            "big",
            "let n: i128 = n[\"$bigint\"].as_str().ok_or(\"not a bigint\")?.parse().map_err(|e| format!(\"{e}\"))?;\n    Ok(serde_json::json!({ \"$bigint\": (n * 2).to_string() }))",
        ),
        ("day", "Ok(d)"),
        ("keys", "Ok(s)"),
    ] {
        let stub = format!("unimplemented!(\"port `{name}` from src/types.ts\")");
        assert!(port.contains(&stub), "{port}");
        port = port.replacen(&stub, body, 1);
    }
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const m = require(process.argv[1])
const bytes = m.echo(new Uint8Array([0, 7, 255]))
const buffer = m.echo(Buffer.from('hi'))
const when = new Date('2024-02-29T12:00:00.000Z')
console.log(JSON.stringify([
  m.size(new Map([['a', 1], ['b', 2]])),
  bytes instanceof Uint8Array && [...bytes].join(','),
  Buffer.isBuffer(buffer) && buffer.toString(),
  String(m.big(9007199254740993n)),
  m.day(when) instanceof Date && m.day(when).getTime() === when.getTime(),
  [...m.keys(new Set(['x', 'y']))].join(','),
]))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"[2,"0,7,255","hi","18014398509481986",true,"x,y"]"#,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn java_records_with_the_bridge_crate_inside_the_project() {
    if !common::have("javac") {
        return;
    }
    let root = project(
        "java-default-out",
        &[
            (
                "pom.xml",
                "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <groupId>com.example</groupId>\n  <artifactId>smoke</artifactId>\n  <version>0.1.0</version>\n</project>\n",
            ),
            (
                "src/main/java/com/example/smoke/TextKit.java",
                "package com.example.smoke;\n\npublic final class TextKit {\n    public static int wordCount(String s) {\n        return s.isBlank() ? 0 : s.trim().split(\"\\\\s+\").length;\n    }\n}\n",
            ),
        ],
    );
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/main/java/com/example/smoke/",
        kind: None,
        out: None,
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    assert!(outcome.crate_dir.ends_with("rust/smoke-rs"), "{outcome:?}");
    let recorded = harness::record(&RecordOptions {
        crate_dir: &outcome.crate_dir,
        count: 10,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(recorded.cases > 0, "{recorded:?}");
}

fn bridge_python(root: &Path, unit: &str) -> anyhow::Result<bridge::Outcome> {
    bridge::bridge(&bridge::Options {
        root,
        unit,
        kind: None,
        out: Some(root.join("port")),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
}

#[test]
fn a_name_defined_twice_in_a_unit_is_refused() {
    let root = project(
        "twice",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"hp\"\nversion = \"0.1.0\"\n",
            ),
            (
                "hp/__init__.py",
                "from . import verdict as _v\n\ndef verdict(*args, **options):\n    return _v.verdict(*args, **options)\n",
            ),
            (
                "hp/verdict.py",
                "def verdict(score: int) -> str:\n    return \"ok\" if score > 0 else \"no\"\n",
            ),
        ],
    );
    let err = bridge_python(&root, "hp/").unwrap_err();
    std::fs::remove_dir_all(&root).unwrap();
    let text = format!("{err:#}");
    assert!(text.contains("`verdict` is defined twice"), "{text}");
    assert!(
        text.contains("hp/__init__.py") && text.contains("hp/verdict.py"),
        "{text}"
    );
}

#[test]
fn cli_entry_points_stay_in_python() {
    let root = project(
        "entry",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"tool\"\nversion = \"0.1.0\"\n",
            ),
            (
                "tool/cli.py",
                "import argparse\n\n\
                 def build_parser() -> argparse.ArgumentParser:\n    return argparse.ArgumentParser()\n\n\
                 def shout(text: str) -> str:\n    return text.upper()\n\n\
                 def main() -> int:\n    build_parser().parse_args()\n    return 0\n\n\
                 if __name__ == \"__main__\":\n    raise SystemExit(main())\n",
            ),
        ],
    );
    let outcome = bridge_python(&root, "tool/").unwrap();
    let manifest = cluster_anything::bridge::Manifest::load(&outcome.crate_dir).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(outcome.exports, ["shout"]);
    let kept: Vec<&str> = manifest.js_only.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(kept, ["build_parser", "main"]);
    assert!(
        manifest.js_only[0]
            .reason
            .contains("command-line entry point")
    );
}

#[test]
fn dataclass_parameters_get_real_instances() {
    if !common::have("python3") {
        return;
    }
    let root = project(
        "dataclass",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"clip\"\nversion = \"0.1.0\"\n",
            ),
            ("clip/__init__.py", ""),
            (
                "clip/models.py",
                "from dataclasses import dataclass\n\n\
                 @dataclass\nclass Limits:\n    low: int\n    high: int = 10\n",
            ),
            (
                "clip/ops.py",
                "from .models import Limits\n\n\
                 def clamp(value: int, limits: Limits) -> int:\n    return max(limits.low, min(value, limits.high))\n",
            ),
        ],
    );
    let outcome = bridge_python(&root, "clip/").unwrap();
    harness::record(&RecordOptions {
        crate_dir: &outcome.crate_dir,
        count: 40,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    let cases = std::fs::read_to_string(outcome.crate_dir.join("cases.jsonl")).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let with_instance = cases
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|c| c["fn"] == "clamp")
        .filter(|c| c["args"][1]["$object"] == "Limits" && c.get("ok").is_some())
        .count();
    assert!(
        with_instance >= 5,
        "only {with_instance} clamp cases ran with a real Limits instance:\n{cases}"
    );
}

#[test]
fn one_file_of_a_unit_can_be_bridged_alone() {
    if !common::have("python3") {
        return;
    }
    let root = project(
        "one-file",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"pkg\"\nversion = \"0.1.0\"\n",
            ),
            ("pkg/__init__.py", ""),
            (
                "pkg/core.py",
                "def score(text: str) -> int:\n    return len(text.split())\n",
            ),
            (
                "pkg/tool.py",
                "def helper(path: str) -> str:\n    return open(path).read()\n",
            ),
        ],
    );
    let outcome = bridge_python(&root, "pkg/core.py").unwrap();
    assert_eq!(outcome.exports, ["score"]);
    let manifest = cluster_anything::bridge::Manifest::load(&outcome.crate_dir).unwrap();
    assert_eq!(manifest.unit, "pkg/core.py");
    let recorded = harness::record(&RecordOptions {
        crate_dir: &outcome.crate_dir,
        count: 10,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    let missing = bridge_python(&root, "pkg/nope.py").unwrap_err();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(recorded.cases > 0, "{recorded:?}");
    assert!(format!("{missing:#}").contains("no unit or source file"));
}

#[test]
fn napi_batches_take_structured_parameters() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "batch-options",
        &[
            ("package.json", r#"{"name":"fmt","version":"0.1.0"}"#),
            (
                "src/fmt.ts",
                "export function label(n: number, options?: { long?: boolean }): string {\n  return options?.long ? `${n} units` : `${n}u`;\n}\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/fmt.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: vec!["label:n".into()],
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let port = port.replacen(
        "unimplemented!(\"port `label` from src/fmt.ts\")",
        "let long = options\n        .as_ref()\n        .and_then(|o| o.get(\"long\"))\n        .and_then(serde_json::Value::as_bool)\n        .unwrap_or(false);\n    Ok(if long { format!(\"{n} units\") } else { format!(\"{n}u\") })",
        1,
    );
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const { LabelBatch } = require(process.argv[1])
const batch = new LabelBatch([1, 2])
const refused = [() => new LabelBatch(3), () => new LabelBatch([1, '2'])].map(f => { try { f(); return 'no' } catch (e) { return e.name } })
console.log(JSON.stringify([batch.run(), batch.run({ long: true }), batch instanceof LabelBatch, refused]))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"[["1u","2u"],["1 units","2 units"],true,["TypeError","TypeError"]]"#,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn napi_string_batches_cross_joined() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "batch-strings",
        &[
            ("package.json", r#"{"name":"wrap","version":"0.1.0"}"#),
            (
                "src/wrap.ts",
                "export function wrap(s: string): string {\n  return `<${s}>`;\n}\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/wrap.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: vec!["wrap:s".into()],
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let port = port.replacen(
        "unimplemented!(\"port `wrap` from src/wrap.ts\")",
        "Ok(format!(\"<{s}>\"))",
        1,
    );
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const { WrapBatch } = require(process.argv[1])
const items = ['', 'a', 'é', '😀x', '日本', 'b\uD800c', 'ascii only']
const batch = new WrapBatch(items)
const refused = [() => new WrapBatch('ab'), () => new WrapBatch(['a', 1])].map(f => { try { f(); return 'no' } catch (e) { return e.name } })
console.log(JSON.stringify([batch.run(), batch instanceof WrapBatch, refused, new WrapBatch([]).run()]))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"[["<>","<a>","<é>","<😀x>","<日本>","<b�c>","<ascii only>"],true,["TypeError","TypeError"],[]]"#,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn python_batches_build_and_run_on_rusty_alloc() {
    if !common::have("python3") {
        return;
    }
    let root = project(
        "rusty-alloc",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"tally\"\nversion = \"0.1.0\"\n",
            ),
            ("tally/__init__.py", ""),
            (
                "tally/words.py",
                "def shout(text: str) -> str:\n    return \" \".join(w.upper() + \"!\" for w in text.split())\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "tally/",
        kind: None,
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: vec!["shout:text".into()],
        as_json: Vec::new(),
        allocator: bridge::Allocator::RustyAlloc,
    })
    .unwrap();
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let port = port.replacen(
        "unimplemented!(\"port `shout` from tally/words.py\")",
        "Ok(text\n        .split_whitespace()\n        .map(|w| format!(\"{}!\", w.to_uppercase()))\n        .collect::<Vec<_>>()\n        .join(\" \"))",
        1,
    );
    assert!(port.contains("to_uppercase"), "{port}");
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
import sys
sys.path[:0] = [sys.argv[1] + "/python", sys.argv[2]]
from tally_rs import ShoutBatch
from tally.words import shout
items = [f"item {i} of the batch, {'x' * (i % 50)}" for i in range(5000)]
print(ShoutBatch(items).run() == [shout(t) for t in items])
"#;
    let output = Command::new("python3")
        .args(["-c", script])
        .arg(&dir)
        .arg(&root)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "True",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn python_errors_raise_the_originals_own_classes() {
    let Some(python) = common::python() else {
        return;
    };
    let root = project(
        "pyo3-errors",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"guard\"\nversion = \"0.1.0\"\n",
            ),
            (
                "guard/errors.py",
                "class GuardError(Exception):\n    \"\"\"The package's own error.\"\"\"\n\n\n\
                 class q\u{301}Error(Exception):\n    \"\"\"A name Python allows: a combining mark after q.\"\"\"\n",
            ),
            (
                "guard/__init__.py",
                "from guard.errors import GuardError\n\n\n\
                 def check(text: str) -> str:\n    if not text:\n        raise GuardError(\"blank\")\n    return text\n\n\n\
                 def need(text: str) -> str:\n    if not text:\n        raise FileNotFoundError(\"nothing to open\")\n    return text\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "guard/",
        kind: Some(Kind::Pyo3),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let inputs = dir.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\": \"check\", \"args\": [\"\"]}\n{\"fn\": \"check\", \"args\": [\"ok\"]}\n\
         {\"fn\": \"need\", \"args\": [\"\"]}\n",
    )
    .unwrap();
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let port = port
        .replacen(
            "unimplemented!(\"port `check` from guard/__init__.py\")",
            "if text.is_empty() {\n        return Err(\"guard.errors.GuardError: blank\".into());\n    }\n    Ok(text)",
            1,
        )
        .replacen(
            "unimplemented!(\"port `need` from guard/__init__.py\")",
            "if text.is_empty() {\n        return Err(\"FileNotFoundError: nothing to open\".into());\n    }\n    \
             match text.as_str() {\n        \
             \"not-a-class\" => Err(\"os.path: a module\".into()),\n        \
             \"not-an-error\" => Err(\"builtins.int: a class, not an exception\".into()),\n        \
             \"no-module\" => Err(\"no_such_module.Error: gone\".into()),\n        \
             \"sentence\" => Err(\"Could not open it: no such file\".into()),\n        \
             \"combining\" => Err(\"guard.errors.q\u{301}Error: marked\".into()),\n        \
             \"needs-more\" => Err(\"json.decoder.JSONDecodeError: takes a document and a position\".into()),\n        \
             _ => Ok(text),\n    }",
            1,
        );
    assert!(port.contains("guard.errors.GuardError"), "{port}");
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let outcome = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap();
    assert_eq!(
        (outcome.failed, outcome.passed),
        (0, outcome.total),
        "{:#?}",
        outcome.mismatches
    );
    // Names that are not an exception class keep today's ValueError with the whole message.
    let script = r#"
import sys
sys.path[:0] = [sys.argv[1] + "/python", sys.argv[2]]
from guard_rs import check, need
from guard.errors import GuardError
out = []
for f, arg in [(check, ""), (need, ""), (need, "not-a-class"), (need, "not-an-error"),
               (need, "no-module"), (need, "sentence"), (need, "needs-more"),
               (need, "combining")]:
    try:
        f(arg)
    except Exception as e:
        name = type(e).__name__.encode("ascii", "backslashreplace").decode()
        out.append(f"{type(e).__module__}.{name}: {e}")
print("\n".join(out))
"#;
    let output = Command::new(python)
        .args(["-c", script])
        .arg(&dir)
        .arg(&root)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .replace("\r\n", "\n")
            .trim(),
        "guard.errors.GuardError: blank\n\
         builtins.FileNotFoundError: nothing to open\n\
         builtins.ValueError: os.path: a module\n\
         builtins.ValueError: builtins.int: a class, not an exception\n\
         builtins.ValueError: no_such_module.Error: gone\n\
         builtins.ValueError: Could not open it: no such file\n\
         builtins.ValueError: json.decoder.JSONDecodeError: takes a document and a position\n\
         guard.errors.q\\u0301Error: marked",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn napi_none_answers_null_where_the_source_declares_null() {
    // A call the binary wire refuses (`null` for an optional array, which is not `T | null`) takes the JSON path, and
    // async calls always do: `None` must still reach JS as the `null` the source declares,
    // through a type alias and `Promise` too, and stay `undefined` where it says `undefined`.
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi-none",
        &[
            ("package.json", r#"{"name":"none","version":"0.1.0"}"#),
            (
                "src/none.ts",
                "type Verdict = \"named\" | null\n\
                 export function direct(names?: string[]): \"named\" | null { return names?.length ? \"named\" : null }\n\
                 export function aliased(names?: string[]): Verdict { return names?.length ? \"named\" : null }\n\
                 export async function later(names?: string[]): Promise<\"named\" | null> { return names?.length ? \"named\" : null }\n\
                 export function loose(names?: string[]): \"named\" | undefined { return names?.length ? \"named\" : undefined }\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/none.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let body = "Ok(names.filter(|n| !n.is_empty()).map(|_| \"named\".to_string()))";
    let mut port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    for name in ["direct", "aliased", "later", "loose"] {
        let stub = format!("unimplemented!(\"port `{name}` from src/none.ts\")");
        assert!(port.contains(&stub), "{port}");
        port = port.replacen(&stub, body, 1);
    }
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const m = require(process.argv[1])
const show = v => v === null ? 'null' : v === undefined ? 'undefined' : v
Promise.all([m.direct(null), m.aliased(null), m.later(null), m.loose(null), m.direct(['a'])])
  .then(vs => console.log(vs.map(show).join(',')))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "null,null,null,undefined,named",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn napi_async_call_without_an_optional_array_gets_none() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi-omitted",
        &[
            ("package.json", r#"{"name":"omitted","version":"0.1.0"}"#),
            (
                "src/refusal.ts",
                "export async function refusalAsync(raw: string, names: readonly string[] | undefined): Promise<\"long\" | \"named\" | null> {\n\
                 \x20 if (raw.length > 5) return \"long\"\n\
                 \x20 return names?.some((n) => raw.includes(n)) ? \"named\" : null\n\
                 }\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/refusal.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let body = "if raw.encode_utf16().count() > 5 { return Ok(Some(\"long\".into())); }\n    \
                Ok(names.unwrap_or_default().iter().any(|n| raw.contains(n.as_str())).then(|| \"named\".into()))";
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let stub = "unimplemented!(\"port `refusalAsync` from src/refusal.ts\")";
    assert!(port.contains(stub), "{port}");
    std::fs::write(dir.join("src/port.rs"), port.replacen(stub, body, 1)).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const m = require(process.argv[1])
const show = v => v === null ? 'null' : v === undefined ? 'undefined' : v
Promise.all([m.refusalAsync('HELLO'), m.refusalAsync('HELLO', undefined), m.refusalAsync('HELLO', null), m.refusalAsync('HELLO', ['ELL']), m.refusalAsync('LONGER')])
  .then(vs => console.log(vs.map(show).join(',')), e => console.log('error: ' + e.message))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "null,null,null,named,long",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn napi_substring_keeps_half_a_surrogate_pair() {
    // JS `slice` can cut a surrogate pair and hand back the lone half. A port that follows the
    // bridge's advice for string offsets must give the same string, not U+FFFD.
    if !common::have("node") {
        return;
    }
    let root = project(
        "napi-utf16",
        &[
            ("package.json", r#"{"name":"head","version":"0.1.0"}"#),
            (
                "src/head.ts",
                "export function head(s: string): string { return s.slice(0, 1) }\n",
            ),
        ],
    );
    let dir = root.join("port");
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/head.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    assert!(
        outcome.notes.iter().any(|n| n.contains("slice_units")),
        "{:#?}",
        outcome.notes
    );
    // Port it as the note says: the result becomes a `serde_json::Value` that can hold a lone
    // surrogate, and `refresh` regenerates the binding for the new signature.
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    let stub = "-> Result<String, String> {\n    let _ = &s;\n    \
                unimplemented!(\"port `head` from src/head.ts\")";
    assert!(port.contains(stub), "{port}");
    let port = port.replacen(
        stub,
        "-> Result<serde_json::Value, String> {\n    \
         Ok(crate::js::utf16_string(crate::utf16::slice_units(&crate::utf16::units(&s), 0, 1)))",
        1,
    );
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    bridge::refresh(&dir).unwrap();
    harness::build(&dir).unwrap();
    let script = r#"
const m = require(process.argv[1])
const units = r => Array.from({ length: r.length }, (_, i) => r.charCodeAt(i))
console.log(JSON.stringify(['\uD83D\uDE00', 'a\uD83D\uDE00', ''].map(s => units(m.head(s)))))
"#;
    let output = Command::new("node")
        .args(["-e", script])
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "[[55357],[97],[]]",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
