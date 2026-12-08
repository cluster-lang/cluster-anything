//! The bridge -> record -> diff -> shadow loop on the fixture repo.
//!
//! A hand-written JS module stands in for the built Rust module, so these tests check the
//! harness itself without compiling a native crate. They need `node` on PATH.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use cluster_anything::bridge::{self, Kind, Manifest};
use cluster_anything::harness::{self, DiffOptions, RecordOptions};
use cluster_anything::shadow;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mini")
}

/// A fresh crate for `util.ts` in a temp folder.
fn bridged(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rust-anything-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/util.ts",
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
    // The tests replace the compiled module with a JS stand-in, so no `.node` file is ever built;
    // an empty one marks the crate as built, which `diff` and `bench` check before starting node.
    let lib = bridge::Manifest::load(&dir).unwrap().lib_name();
    std::fs::write(dir.join(format!("{lib}.node")), "").unwrap();
    dir
}

/// JS stand-in for the Rust module; `buggy` miscounts tabs as spaces.
fn stand_in(dir: &Path, buggy: bool) {
    let space = if buggy { "/[ \\t]/" } else { "/ /" };
    std::fs::write(
        dir.join("index.cjs"),
        format!(
            "const after = /(?<=\\$)\\w+/g\n\
             exports.rangeOf = (text, word) => {{ const start = text.indexOf(word); return {{ start, end: start + word.length, rest: text.slice(start) }} }}\n\
             exports.words = text => [...text.matchAll(after)].map(m => m[0])\n\
             exports.count = text => [...text].filter(c => {space}.test(c)).length\n"
        ),
    )
    .unwrap();
}

#[test]
fn refresh_keeps_the_original_name_for_raw_rust_identifiers() {
    let dir = bridged("raw-identifiers");
    let mut manifest = Manifest::load(&dir).unwrap();
    manifest.exports.truncate(1);
    manifest.exports[0].name = "Type".into();
    manifest.save(&dir).unwrap();
    std::fs::write(dir.join("src/port.rs"), "pub fn r#type() -> f64 { 1.0 }\n").unwrap();

    let refreshed = bridge::refresh(&dir).unwrap();
    assert_eq!(refreshed.functions, ["Type"]);
    let bindings = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(bindings.contains(r#"js_name = "Type""#), "{bindings}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bridge_writes_a_crate_and_never_overwrites_it() {
    let dir = bridged("bridge");
    let manifest = Manifest::load(&dir).unwrap();
    let names: Vec<&str> = manifest.exports.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["rangeOf", "words", "count"]);
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    // Structured results cross as JSON text; string lists cross natively.
    assert!(lib.contains("pub fn range_of(text: String, word: String) -> napi::Result<String>"));
    assert!(lib.contains("pub fn words(text: String) -> napi::Result<Vec<String>>"));
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    assert!(port.contains(
        "pub fn range_of(text: String, word: String) -> Result<serde_json::Value, String>"
    ));
    assert!(
        dir.join("src/utf16.rs").exists(),
        "util.ts uses string offsets"
    );
    let again = bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/util.ts",
        kind: None,
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    });
    let again = again.unwrap_err().to_string();
    assert!(again.contains("never overwrites"), "{again}");
    assert!(
        again.contains(&format!(
            "Run `rust-anything refresh {}` to regenerate the bindings, pass --out or --name for a \
             new crate, or remove the folder to start over",
            dir.display()
        )),
        "{again}"
    );
    let blocked = bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/svelte.ts",
        kind: None,
        out: Some(dir.join("nope")),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    });
    assert!(blocked.unwrap_err().to_string().contains("blocked"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bridge_refuses_a_js_kind_for_a_unit_in_another_language() {
    let root = std::env::temp_dir().join(format!("rust-anything-kind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("mathy.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    for (kind, name) in [(Kind::Napi, "napi"), (Kind::Wasm, "wasm")] {
        let err = bridge::bridge(&bridge::Options {
            root: &root,
            unit: "mathy.py",
            kind: Some(kind),
            out: None,
            name: None,
            force: false,
            keep: Vec::new(),
            lang: None,
            batch: Vec::new(),
            as_json: Vec::new(),
            allocator: Default::default(),
        })
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            format!(
                "--kind {name} is for TS/JS units; mathy.py is Python and is bridged with PyO3"
            )
        );
        assert!(!root.join("rust").exists(), "nothing is written");
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn diff_rejects_an_empty_recording() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("empty-recording");
    std::fs::write(dir.join(harness::CASES), "").unwrap();
    stand_in(&dir, false);
    let err = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap_err();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        err.to_string().contains("no recorded cases to compare"),
        "{err:#}"
    );
}

#[test]
fn record_rejects_a_device_on_host_before_saving_settings() {
    let dir = bridged("record-host-device");
    let manifest = dir.join(bridge::MANIFEST);
    let before = std::fs::read(&manifest).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_cluster-anything"))
        .arg("record")
        .arg(&dir)
        .args(["--ignore-key-order", "--device", "x"])
        .output()
        .unwrap();
    let after = std::fs::read(&manifest).unwrap();
    std::fs::remove_dir_all(dir).unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("`--device` needs `--profile android`"),
        "{stderr}"
    );
    assert_eq!(before, after, "record changed the manifest");
}

#[test]
fn record_and_diff_catch_a_behavior_change() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("diff");
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 120,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(recorded.cases - recorded.traps, 360);
    assert!(recorded.traps > 0);

    let diff = |dir: &Path| {
        harness::diff(&DiffOptions {
            crate_dir: dir,
            module: None,
            ignore_key_order: false,
            float_tolerance: None,
            node_args: &[],
        })
        .unwrap()
    };
    stand_in(&dir, true);
    let buggy = diff(&dir);
    assert!(buggy.failed > 0, "the tab bug must show up");
    assert!(buggy.mismatches.iter().all(|m| m["fn"] == "count"));
    for m in &buggy.mismatches {
        assert_eq!(m["at"]["channel"], "return", "{m}");
        assert_eq!(m["at"]["kind"], "value", "{m}");
        assert_eq!(m["at"]["path"], "$", "{m}");
    }
    assert_eq!(buggy.groups.len(), 1, "{:?}", buggy.groups);
    assert_eq!(buggy.groups[0].cases, buggy.failed);
    assert_eq!(buggy.groups[0].label(), "count: return $ (value)");

    let mut redacted = diff(&dir);
    cluster_anything::mismatch::redact_diff(&mut redacted);
    let text = serde_json::to_string(&redacted).unwrap();
    for m in &buggy.mismatches {
        for arg in m["args"].as_array().unwrap() {
            assert!(!text.contains(&arg.to_string()), "{arg} in {text}");
        }
    }
    assert!(
        !text.contains("\"expected\"") && !text.contains("\"args\""),
        "{text}"
    );
    assert!(redacted.mismatches.iter().all(|m| m["at"]["path"] == "$"));
    assert_eq!(redacted.groups.len(), 1);

    std::fs::write(
        dir.join("index.cjs"),
        "exports.rangeOf = (text, word) => { const start = text.indexOf(word) + 1; return { start, end: start - 1 + word.length, rest: text.slice(start - 1) } }\n\
         exports.words = text => [...text.matchAll(/(?<=\\$)\\w+/g)].map(m => m[0])\n\
         exports.count = text => [...text].filter(c => / /.test(c)).length\n",
    )
    .unwrap();
    let shifted = diff(&dir);
    assert!(shifted.failed > 0);
    for m in &shifted.mismatches {
        assert_eq!(m["fn"], "rangeOf", "{m}");
        assert_eq!(m["at"]["path"], "$.start", "{m}");
    }
    assert_eq!(shifted.groups.len(), 1, "{:?}", shifted.groups);

    stand_in(&dir, false);
    let fixed = diff(&dir);
    assert_eq!((fixed.passed, fixed.failed), (recorded.cases, 0));
    assert!(fixed.groups.is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn diff_replays_large_strings_with_lone_surrogates() {
    if !common::have("node") {
        return;
    }
    let unsplit = 0xd800;
    let mut units = vec![u16::from(b'a'); 200_000];
    units.push(unsplit);
    let dir = bridged("long-utf16");
    let input = serde_json::json!({
        "fn": "inspect",
        "args": [{ "$utf16": units }],
        "ok": [200_001, unsplit]
    });
    std::fs::write(dir.join(harness::CASES), input.to_string()).unwrap();
    std::fs::write(
        dir.join("index.cjs"),
        "exports.inspect = s => [s.length, s.charCodeAt(s.length - 1)]",
    )
    .unwrap();
    let result = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let outcome = result.unwrap();
    assert_eq!(
        outcome.passed,
        1,
        "{:?}",
        outcome
            .mismatches
            .iter()
            .map(|m| &m["actual"])
            .collect::<Vec<_>>()
    );
}

#[test]
fn float_tolerance_preserves_object_key_order_unless_requested() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("tolerance-order");
    std::fs::write(
        dir.join(harness::CASES),
        r#"{"fn":"f","args":[],"ok":{"nested":{"first":0.3,"second":1}}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("index.cjs"),
        "exports.f = () => ({ nested: { second: 1, first: 0.30000000000000004 } })",
    )
    .unwrap();
    let mut opts = DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: Some(1e-9),
        node_args: &[],
    };
    let strict = harness::diff(&opts).unwrap();
    opts.ignore_key_order = true;
    let unordered = harness::diff(&opts).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(strict.failed, 1);
    assert_eq!(unordered.passed, 1);
}

#[test]
fn shadow_returns_the_original_and_reports_mismatches() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("shadow");
    stand_in(&dir, true);
    let out = shadow::shadow(&dir, None).unwrap();
    let script = dir.join("use.ts");
    std::fs::write(
        &script,
        format!(
            "import {{ count, shadowStats, onMismatch }} from '{}'\n\
             const seen: string[] = []\n\
             onMismatch(m => seen.push(m.fn))\n\
             console.log(JSON.stringify([count('a b'), count('a\\tb'), shadowStats.calls, seen]))\n",
            out.path.display()
        ),
    )
    .unwrap();
    let run = |mode: &str| {
        let o = Command::new("node")
            .arg(&script)
            .env("RUST_ANYTHING_MODE", mode)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    // Shadow: callers get the original's answers; the tab case is reported.
    assert_eq!(run("shadow"), r#"[1,0,2,["count"]]"#);
    assert_eq!(run("old"), r#"[1,0,0,[]]"#);
    // New: the stand-in answers, bug included.
    assert_eq!(run("new"), r#"[1,1,0,[]]"#);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn mcp_app_record_refuses_a_string_argument_that_is_not_a_string() {
    // Issue #671: `as_str()` dropped a wrong-typed `ready`, `name`, `db_reset` or `db_dump` without a
    // word, so the recording went ahead with the setting silently missing.
    for (key, value) in [
        ("ready", serde_json::json!(42)),
        ("name", serde_json::json!(7)),
        ("db_reset", serde_json::json!(["sqlite3", "app.db"])),
        ("db_dump", serde_json::json!(true)),
    ] {
        let response = cluster_anything::mcp::handle(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "app_record",
                "arguments": { "repo": fixture(), "run": ["python3", "server.py"], key: value },
            },
        }))
        .unwrap();
        assert_eq!(response["result"]["isError"], true, "{key}: {response}");
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.contains(&format!("`{key}` must be a string")),
            "{key} is named: {text}"
        );
    }
}

#[test]
fn mcp_app_record_with_no_http_names_ready_in_its_refusal() {
    // Issue #666: the check covers `--ready`, but the message left it out, and the CLI never shows
    // this one (clap refuses the pair first), so the MCP tool is where a caller sees it.
    let response = cluster_anything::mcp::handle(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": {
            "name": "app_record",
            "arguments": {
                "repo": fixture(),
                "run": ["python3", "server.py"],
                "http": false,
                "ready": "GET /health",
            },
        },
    }))
    .unwrap();
    assert_eq!(response["result"]["isError"], true, "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    // `--ready` is a prefix of `--ready-timeout`, so `contains` passes on the old message either
    // way: the list has to end with the flag.
    assert!(
        text.trim_end().ends_with("--ready"),
        "the refusal names every setting it checks: {text}"
    );
}

#[test]
fn mcp_runs_analyze() {
    let response = cluster_anything::mcp::handle(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "analyze", "arguments": { "root": fixture() } },
    }))
    .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        response["result"]["structuredContent"]["schema"],
        "rust-anything/analyze@1"
    );
}

#[test]
fn record_follows_bundler_style_imports() {
    if !common::have("node") {
        return;
    }
    // `fs.ts` imports `./util.js`, a file that only exists as `util.ts`.
    let dir = std::env::temp_dir().join(format!("rust-anything-resolve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/fs.ts",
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
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 5,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    // The paths do not exist: every call throws, but the module loaded and ran.
    assert_eq!(recorded.cases - recorded.traps, 5);
    assert_eq!(recorded.errors, recorded.cases);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn record_registers_its_resolver_from_a_path_with_url_delimiters() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("record #1 % café");
    let result = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 2,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let recorded = result.unwrap();
    assert!(recorded.cases > 0);
    assert_eq!(recorded.errors, 0);
}

#[test]
fn async_functions_get_async_bindings() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/async");
    for kind in [Kind::Napi, Kind::Wasm] {
        let dir = std::env::temp_dir().join(format!(
            "rust-anything-async-{kind:?}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        bridge::bridge(&bridge::Options {
            root: &root,
            unit: "src/pipeline.ts",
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
        let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
        assert!(port.contains("pub async fn count_words(text: String) -> Result<f64, String>"));
        assert!(port.contains("pub fn upper(text: String) -> Result<String, String>"));
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(
            lib.contains("pub async fn count_words(text: String)"),
            "{lib}"
        );
        let cargo = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        match kind {
            Kind::Napi => {
                assert!(cargo.contains("features = [\"async\"]") && cargo.contains("futures"))
            }
            Kind::Wasm => assert!(cargo.contains("wasm-bindgen-futures")),
            Kind::Pyo3 | Kind::CAbi | Kind::Ffi | Kind::Cluster => {}
        }
        let index = std::fs::read_to_string(dir.join("index.cjs")).unwrap();
        assert!(
            index.contains("normalize: [[1, 0], 'json', true]"),
            "{index}"
        );
        assert!(index.contains("  countWords: [true, [0]],"), "{index}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn benchmark_awaits_async_typescript_calls_and_counts_rejections() {
    if !common::have("node") {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "rust-anything-ts-async-bench-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("main.mts"),
        "export async function delayed(): Promise<number> { await new Promise(r => setTimeout(r, 15)); throw new Error('intentional'); }",
    )
    .unwrap();
    let dir = root.join("bridge");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "main.mts",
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
    std::fs::write(
        dir.join(harness::CASES),
        r#"{"fn":"delayed","args":[],"error":"intentional"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("index.cjs"),
        "exports.delayed = async () => { await new Promise(r => setTimeout(r, 15)); throw new Error('intentional') }",
    )
    .unwrap();
    common::mark_built(&dir);
    let result = harness::bench(&harness::BenchOptions {
        crate_dir: &dir,
        min_ms: 1,
        resolve_from: None,
        node_args: &[],
    });
    std::fs::remove_dir_all(root).unwrap();
    let rows = result.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].original_ns > 5_000_000.0, "{rows:?}");
    assert!(rows[0].rust_ns > 5_000_000.0, "{rows:?}");
}

#[test]
fn benchmark_marks_functions_whose_cases_do_not_match() {
    // #341: a function the port does not match (here: wrong, as `unimplemented!` would panic) was
    // timed with the rest, and the cost of its failure set the overall verdict.
    if !common::have("node") {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "rust-anything-ts-bench-failing-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("main.mts"),
        "export function double(n: number): number { return n * 2; }\n\
         export function triple(n: number): number { return n * 3; }\n",
    )
    .unwrap();
    let dir = root.join("bridge");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "main.mts",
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
    std::fs::write(
        dir.join(harness::CASES),
        "{\"fn\":\"double\",\"args\":[2],\"ok\":4}\n{\"fn\":\"triple\",\"args\":[2],\"ok\":6}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("index.cjs"),
        "exports.double = (n) => n * 2\nexports.triple = (n) => { throw new Error('not implemented') }\n",
    )
    .unwrap();
    common::mark_built(&dir);
    let result = harness::bench(&harness::BenchOptions {
        crate_dir: &dir,
        min_ms: 1,
        resolve_from: None,
        node_args: &[],
    });
    std::fs::remove_dir_all(root).unwrap();
    let rows = result.unwrap();
    let failing: Vec<(&str, bool)> = rows.iter().map(|r| (r.name.as_str(), r.failing)).collect();
    assert_eq!(failing, [("double", false), ("triple", true)], "{rows:?}");
    let verdict = harness::verdict(&rows, cluster_anything::lang::Lang::Ts);
    assert_eq!(verdict.left_out, ["triple"]);
    assert!(
        (verdict.speedup - rows[0].speedup).abs() < 1e-9,
        "{verdict:?}"
    );
}

#[test]
fn classes_are_bridged_recorded_and_replayed() {
    if !common::have("node") {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/classes");
    let dir = std::env::temp_dir().join(format!("rust-anything-classes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/stats.ts",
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
    assert_eq!(outcome.exports, ["class TextStats", "class LruCache"]);
    let manifest = Manifest::load(&dir).unwrap();
    assert!(
        manifest
            .js_only
            .iter()
            .any(|j| j.name == "Blocked" && j.reason.contains("extends"))
    );
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    assert!(port.contains("pub fn new(capacity: f64) -> Result<Self, String>"));
    assert!(port.contains("pub fn get(&mut self, key: String) -> Result<Option<String>, String>"));
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(lib.contains("#[napi(constructor)]") && lib.contains("inner: port::LruCache"));

    // Record scenarios (the TS uses parameter properties: Node needs to transform it).
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 150,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(recorded.cases, 300);
    // A JS stand-in with an LRU bug: `get` does not refresh recency.
    std::fs::write(
        dir.join("index.cjs"),
        "class TextStats { constructor(s = '\\n') { this.s = s; this.w = 0; this.l = 0; this.long = '' }\n\
         add(t) { const p = t.split(this.s); this.l += p.length; for (const x of p) for (const w of x.split(/\\s+/).filter(Boolean)) { this.w++; if (w.length > this.long.length) this.long = w } return this.w }\n\
         stats() { return { words: this.w, lines: this.l } } longestWord() { return this.long } reset() { this.w = 0; this.l = 0; this.long = '' } }\n\
         class LruCache { constructor(c) { if (!(c >= 1)) throw new RangeError('x'); this.c = c; this.m = new Map() }\n\
         get(k) { return this.m.get(k) }\n\
         set(k, v) { this.m.delete(k); this.m.set(k, v); const e = []; while (this.m.size > this.c) { const o = this.m.keys().next().value; this.m.delete(o); e.push(o) } return e }\n\
         keys() { return [...this.m.keys()] } }\n\
         module.exports = { TextStats, LruCache }\n",
    )
    .unwrap();
    common::mark_built(&dir);
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert!(diff.failed > 0, "the recency bug must show up");
    assert!(diff.mismatches.iter().all(|m| m["fn"] == "LruCache"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn recording_substitutes_typescript_extensions_from_emitted_module_imports() {
    if !common::have("node") {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "rust-anything-ts-extensions-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("esm.mts"), "export const value: number = 2;").unwrap();
    std::fs::write(
        root.join("common.cts"),
        "module.exports = 40 satisfies number;",
    )
    .unwrap();
    std::fs::write(
        root.join("main.mts"),
        "import { value } from './esm.mjs'; import common from './common.cjs'; export function answer(): number { return value + common; }",
    )
    .unwrap();
    let dir = root.join("bridge");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "main.mts",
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
    let result = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 1,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    });
    let evidence = std::fs::read_to_string(dir.join(harness::CASES));
    std::fs::remove_dir_all(root).unwrap();
    result.unwrap();
    assert!(evidence.unwrap().contains(r#""ok":42"#));
}

#[test]
fn tsconfig_aliases_are_followed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/aliases");
    let report = cluster_anything::analyze::analyze(&root).unwrap();
    let greet = report
        .units
        .iter()
        .find(|u| u.id == "src/greet.ts")
        .unwrap();
    assert_eq!(greet.internal_deps, ["src/lib/", "src/util/"]);
    if !common::have("node") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rust-anything-alias-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/greet.ts",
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
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 5,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!((recorded.cases - recorded.traps, recorded.errors), (5, 0));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn record_prefers_an_exact_tsconfig_alias_to_a_matching_wildcard() {
    if !common::have("node") {
        return;
    }
    let root =
        std::env::temp_dir().join(format!("rust-anything-exact-alias-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("package.json"), r#"{"type":"module"}"#).unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@demo*":["./src/wild*"],"@demo":["./src/exact.ts"]}}}"#,
    )
    .unwrap();
    std::fs::write(root.join("src/wild.ts"), "export const value = 'wild';").unwrap();
    std::fs::write(root.join("src/exact.ts"), "export const value = 'exact';").unwrap();
    std::fs::write(
        root.join("src/main.ts"),
        "import { value } from '@demo'; export function selected(): string { return value; }",
    )
    .unwrap();
    let dir = root.join("bridge");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/main.ts",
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
    let result = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 1,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    });
    let evidence = std::fs::read_to_string(dir.join(harness::CASES));
    std::fs::remove_dir_all(root).unwrap();
    result.unwrap();
    assert!(evidence.unwrap().contains(r#""ok":"exact""#));
}

#[test]
fn record_resolves_workspace_packages_to_source() {
    if !common::have("node") {
        return;
    }
    // `@m/b` imports `@m/a` by name; `@m/a` has no build output (`dist/` does not exist).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/monorepo");
    let dir = std::env::temp_dir().join(format!("rust-anything-monorepo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "packages/b/src/titles.ts",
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
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 10,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!((recorded.cases - recorded.traps, recorded.errors), (10, 0));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn python_required_optional_port_local_type_compiles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python");
    let dir =
        std::env::temp_dir().join(format!("rust-anything-python-local-{}", std::process::id()));
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/textkit/",
        kind: None,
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
    let mut manifest = Manifest::load(&dir).unwrap();
    let clipped = manifest
        .exports
        .iter_mut()
        .find(|f| f.name == "clipped")
        .unwrap();
    clipped.params[1].optional = false;
    clipped.params[1].default = None;
    manifest.save(&dir).unwrap();
    std::fs::write(
        dir.join("src/port.rs"),
        "pub type Settings = serde_json::Value;\n\
         pub fn clipped(text: String, limits: Option<Settings>) -> String { let _ = limits; text }\n",
    )
    .unwrap();
    bridge::refresh(&dir).unwrap();
    let output = Command::new("cargo")
        .arg("check")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn error_checks(dir: &Path, fails: &str) -> Vec<cluster_anything::gate::Check> {
    let checks = cluster_anything::error_paths::checks(dir, &Manifest::load(dir).unwrap());
    let errors = &checks[0];
    assert_eq!(errors.name, "error cases");
    assert!(errors.passed, "{errors:?}");
    assert!(
        errors.detail.starts_with("each of the"),
        "{fails} fails in the original: {errors:?}"
    );
    checks
}

#[test]
fn python_modules_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python");
    let dir = std::env::temp_dir().join(format!("rust-anything-python-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/textkit/",
        kind: None,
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
    assert_eq!(outcome.kind, Kind::Pyo3);
    let manifest = Manifest::load(&dir).unwrap();
    let kept: Vec<&str> = manifest.js_only.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(kept, ["walk", "apply", "configure", "Limits"]);
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    // A literal default stays a plain value; `None` as default is an Option.
    assert!(
        port.contains("pub fn slugify(text: String, sep: String, max_length: Option<i64>)"),
        "{port}"
    );
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(
        lib.contains(r#"signature = (text, sep=String::from("-"), *, max_length=None)"#),
        "{lib}"
    );
    // An optional object parameter binds as `Option<Bound>` so `None` is accepted.
    assert!(lib.contains("limits: Option<Bound<'_, PyAny>>"), "{lib}");
    assert!(lib.contains(r#"signature = (text, limits=None)"#), "{lib}");
    assert!(lib.contains("#[pyclass(name = \"Stack\")]"));
    let build_rs = std::fs::read_to_string(dir.join("build.rs")).unwrap();
    assert!(build_rs.contains("dynamic_lookup"), "{build_rs}");
    if !common::have("python3") {
        return;
    }
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 60,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 200);
    error_checks(&dir, "chunk");
    let port_path = dir.join("src/port.rs");
    let port = std::fs::read_to_string(&port_path).unwrap();
    let start = port.find("pub fn chunk(").unwrap();
    let body = start + port[start..].find('{').unwrap() + 1;
    let mut panicky = port.clone();
    panicky.insert_str(body, "\n    let _ = \"1\".parse::<i64>().unwrap();");
    std::fs::write(&port_path, &panicky).unwrap();
    let checks = error_checks(&dir, "chunk");
    assert!(
        !checks[1].passed && checks[1].detail.contains("in chunk"),
        "{checks:?}"
    );
    std::fs::write(&port_path, &port).unwrap();
    // A pure-Python stand-in for the built package: `page_count` truncates instead of flooring.
    let package = dir.join("python/textkit_rs");
    std::fs::create_dir_all(&package).unwrap();
    let original = std::fs::read_to_string(root.join("src/textkit/words.py")).unwrap();
    let stack = std::fs::read_to_string(root.join("src/textkit/stack.py")).unwrap();
    let buggy = original.replace(
        "return -(-total // per_page)",
        "return int(-(-total / per_page))",
    );
    std::fs::write(package.join("__init__.py"), format!("{buggy}\n{stack}")).unwrap();
    common::mark_built(&dir);
    let diff = |dir: &Path| {
        harness::diff(&DiffOptions {
            crate_dir: dir,
            module: None,
            ignore_key_order: false,
            float_tolerance: None,
            node_args: &[],
        })
        .unwrap()
    };
    let buggy = diff(&dir);
    assert!(
        buggy.failed > 0 && buggy.mismatches.iter().all(|m| m["fn"] == "page_count"),
        "{:?}",
        buggy.mismatches
    );
    std::fs::write(package.join("__init__.py"), format!("{original}\n{stack}")).unwrap();
    let fixed = diff(&dir);
    assert_eq!(fixed.failed, 0, "{:?}", fixed.mismatches);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn c_bridge_string_helper_does_not_collide_with_source_names() {
    let root = std::env::temp_dir().join(format!("rust-anything-c-names-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("names.c"),
        "int c_str(const char *c_str) { return c_str != 0; }\n",
    )
    .unwrap();
    let dir = root.join("bridge");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "names.c",
        kind: None,
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: Some(cluster_anything::lang::Lang::C),
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    let status = Command::new("cargo")
        .args(["check", "--quiet"])
        .current_dir(&dir)
        .status()
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(status.success());
}

#[test]
fn c_units_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c");
    let dir = std::env::temp_dir().join(format!("rust-anything-c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = |batch: Vec<String>| bridge::Options {
        root: &root,
        unit: "src/text.c",
        kind: None,
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch,
        as_json: Vec::new(),
        allocator: Default::default(),
    };
    let batch = bridge::bridge(&options(vec!["count_words:s".into()]))
        .unwrap_err()
        .to_string();
    assert_eq!(batch, "`--batch` is not available for C units yet");
    assert!(!dir.exists());
    let outcome = bridge::bridge(&options(Vec::new())).unwrap();
    assert_eq!(outcome.kind, Kind::CAbi);
    let before = std::fs::read_to_string(dir.join("rust-anything.json")).unwrap();
    let refresh_batch = bridge::add_batches(&dir, &["count_words:s".into()])
        .unwrap_err()
        .to_string();
    assert_eq!(refresh_batch, "`--batch` is not available for C units yet");
    assert_eq!(
        std::fs::read_to_string(dir.join("rust-anything.json")).unwrap(),
        before
    );
    let manifest = Manifest::load(&dir).unwrap();
    // A returned pointer needs an ownership design: it stays in C.
    let kept: Vec<&str> = manifest.js_only.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(kept, ["upper_copy"]);
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(
        lib.contains("pub extern \"C\" fn count_words(s: *const c_char) -> usize"),
        "{lib}"
    );
    let header = std::fs::read_to_string(dir.join("include/text_rs.h")).unwrap();
    assert!(
        header.contains("bool is_palindrome(const char *s);"),
        "{header}"
    );
    if !(common::have("cc") && common::have("python3")) {
        return;
    }
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 40,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(recorded.cases - recorded.traps, 120);
    // `vowels` forgets upper case: the diff must notice.
    std::fs::write(
        dir.join("src/port.rs"),
        "pub fn count_words(s: Option<&[u8]>) -> usize {\n    s.map_or(0, |s| s.split(|b| b.is_ascii_whitespace() || *b == 0x0b).filter(|w| !w.is_empty()).count())\n}\n\
         pub fn vowels(s: Option<&[u8]>) -> std::ffi::c_int {\n    s.map_or(-1, |s| s.iter().filter(|b| b\"aeiou\".contains(b)).count() as std::ffi::c_int)\n}\n\
         pub fn is_palindrome(s: Option<&[u8]>) -> bool {\n    s.is_some_and(|s| s.iter().eq(s.iter().rev()))\n}\n",
    )
    .unwrap();
    harness::build(&dir).unwrap();
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert!(diff.missing.is_empty());
    assert!(diff.failed > 0 && diff.failed < 40, "{diff:?}");
    assert!(
        diff.mismatches.iter().all(|m| m["fn"] == "vowels"),
        "{diff:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_packages_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/go");
    let dir = std::env::temp_dir().join(format!("rust-anything-go-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "strkit/",
        kind: None,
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
    assert_eq!(outcome.kind, Kind::Ffi);
    let manifest = Manifest::load(&dir).unwrap();
    let kept: Vec<&str> = manifest.js_only.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(kept, ["Join"]);
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    assert!(
        port.contains("pub fn parse_port(s: String) -> Result<i64, String>"),
        "{port}"
    );
    let wrapper = std::fs::read_to_string(dir.join("go/strkit.go")).unwrap();
    assert!(
        wrapper.contains("func ParsePort(raArg0 string) (int, error) {"),
        "{wrapper}"
    );
    assert!(wrapper.contains("type Point struct"), "{wrapper}");
    // Batches: a map result cannot be batched; the others get a handle type in the package.
    assert!(bridge::add_batches(&dir, &["WordFreq:text".into()]).is_err());
    bridge::add_batches(&dir, &["Slugify:s".into(), "ParsePort:s".into()]).unwrap();
    let wrapper = std::fs::read_to_string(dir.join("go/strkit.go")).unwrap();
    assert!(
        wrapper.contains("func NewSlugifyBatch(items []string) *SlugifyBatch {"),
        "{wrapper}"
    );
    assert!(
        wrapper.contains("func (b *SlugifyBatch) Run(max int) []string {"),
        "{wrapper}"
    );
    assert!(
        wrapper.contains("func (b *ParsePortBatch) Rank(min float64) ([]int, error) {"),
        "{wrapper}"
    );
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(lib.contains("static GLOBAL: mimalloc::MiMalloc"), "{lib}");
    let cargo = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    assert!(!cargo.contains("staticlib"), "{cargo}");
    if !common::have("go") {
        return;
    }
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 100, "{recorded:?}");
    assert!(recorded.errors > 0, "ParsePort returns errors");
    assert!(error_checks(&dir, "ParsePort")[1].passed);
    // A port where every function fails: the diff must run through the Go wrapper and say so.
    harness::build(&dir).unwrap();
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.passed, 0, "{diff:?}");
    assert_eq!(diff.total, recorded.cases);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ruby_modules_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ruby");
    let dir = std::env::temp_dir().join(format!("rust-anything-ruby-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "lib/textkit/",
        kind: None,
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
    assert_eq!(outcome.kind, Kind::Ffi);
    let manifest = Manifest::load(&dir).unwrap();
    let kept: Vec<&str> = manifest.js_only.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(kept, ["each_word"]);
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    // YARD types, a literal default kept as a plain value, and `nil` as an Option.
    assert!(
        port.contains("pub fn slugify(text: String, sep: String, max: Option<i64>)"),
        "{port}"
    );
    let wrapper = std::fs::read_to_string(dir.join("ruby/textkit_rs.rb")).unwrap();
    assert!(
        wrapper.contains("class << Textkit::Words\n  def slugify(text, sep = \"-\", max: nil)"),
        "{wrapper}"
    );
    // Batches keep the original's other parameters, defaults and keywords.
    bridge::add_batches(&dir, &["slugify:text".into(), "page_count:total".into()]).unwrap();
    let wrapper = std::fs::read_to_string(dir.join("ruby/textkit_rs.rb")).unwrap();
    assert!(
        wrapper.contains("class Textkit::Words::SlugifyBatch"),
        "{wrapper}"
    );
    assert!(
        wrapper.contains("def run(sep = \"-\", max: nil)"),
        "{wrapper}"
    );
    assert!(
        wrapper.contains("def rank(per_page = 10, min: 0)"),
        "{wrapper}"
    );
    if !common::have_ruby_3() {
        return;
    }
    let inputs = dir.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\": \"digit\", \"args\": [\"7\"]}\n\
         {\"fn\": \"digit\", \"args\": [\"abc\"]}\n",
    )
    .unwrap();
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 100, "{recorded:?}");
    // `page_count` raises ArgumentError; `digit` raises Textkit::ParseError.
    assert!(recorded.errors > 0);
    let cases = std::fs::read_to_string(dir.join("cases.jsonl")).unwrap();
    assert!(
        cases.contains(r#"{"fn":"digit","args":["7"],"ok":7}"#),
        "{cases}"
    );
    assert!(
        cases.contains(r#""error_type":"Textkit::ParseError""#),
        "{cases}"
    );
    assert!(error_checks(&dir, "the fixture")[1].passed);
    let mut port = port;
    for (name, body) in [
        (
            "page_count",
            "if per_page <= 0 { return Err(\"ArgumentError: per_page must be positive\".into()); } \
             let q = total.div_euclid(per_page); let r = total.rem_euclid(per_page); \
             Ok(q + i64::from(r > 0))",
        ),
        (
            "digit",
            "if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() { \
             Ok(i64::from(text.as_bytes()[0] - b'0')) } else { \
             Err(\"Textkit::ParseError: not a digit\".into()) }",
        ),
    ] {
        let stub = format!("unimplemented!(\"port `{name}` from lib/textkit/nums.rb\")");
        assert!(port.contains(&stub), "{stub}");
        port = port.replace(&stub, body);
    }
    std::fs::write(dir.join("src/port.rs"), &port).unwrap();
    harness::build(&dir).unwrap();
    let (diff, counts) = harness::diff_full_with_counts(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.total, recorded.cases);
    assert!(diff.passed > 0, "{diff:?}");
    for f in ["digit", "page_count"] {
        let (p, t) = counts[f];
        assert!(t > 0 && p == t, "{f}: {p}/{t}");
    }
    assert!(
        !diff
            .mismatches
            .iter()
            .any(|m| matches!(m["fn"].as_str(), Some("digit" | "page_count"))),
        "{:?}",
        diff.mismatches
    );
    // Unported functions panic, which Ruby sees as a RuntimeError.
    assert!(
        diff.failed > 0
            && diff.mismatches.iter().all(|m| {
                !matches!(m["fn"].as_str(), Some("digit" | "page_count"))
                    && m["actual"]["error"]
                        .as_str()
                        .is_some_and(|e| e.contains("Rust panic:"))
            }),
        "{:?}",
        diff.mismatches
    );

    let echo_port = port.replace(
        "if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() { \
         Ok(i64::from(text.as_bytes()[0] - b'0')) } else { \
         Err(\"Textkit::ParseError: not a digit\".into()) }",
        "Err(text)",
    );
    assert_ne!(echo_port, port);
    std::fs::write(dir.join("src/port.rs"), echo_port).unwrap();
    harness::build(&dir).unwrap();
    let check_rb = dir.join("check_errors.rb");
    std::fs::write(
        &check_rb,
        format!(
            r#"require {:?}
module Textkit
  class ParseError < StandardError; end
end

cases = [
  ["ArgumentError: bad", "ArgumentError", "bad"],
  ["Textkit::ParseError: bad", "Textkit::ParseError", "bad"],
  ["::ArgumentError: bad", "RuntimeError", "::ArgumentError: bad"],
  ["Textkit::ArgumentError: bad", "RuntimeError", "Textkit::ArgumentError: bad"],
  ["Textkit::Nums: bad", "RuntimeError", "Textkit::Nums: bad"],
  ["String: bad", "RuntimeError", "String: bad"],
  ["Textkit::Missing: bad", "RuntimeError", "Textkit::Missing: bad"],
  ["Textkit::ParseError::: bad", "RuntimeError", "Textkit::ParseError::: bad"],
  ["bad_name: bad", "RuntimeError", "bad_name: bad"],
  ["plain error", "RuntimeError", "plain error"],
]
cases.each do |input, expected_type, expected_msg|
  begin
    Textkit::Nums.digit(input)
    raise "expected exception for #{{input.inspect}}"
  rescue Exception => e
    unless e.class.name == expected_type && e.message == expected_msg
      abort "mismatch for #{{input.inspect}}: got #{{e.class.name}} (#{{e.message.inspect}}), expected #{{expected_type}} (#{{expected_msg.inspect}})"
    end
  end
end
"#,
            dir.join("ruby/textkit_rs.rb")
        ),
    )
    .unwrap();
    let out = Command::new("ruby")
        .args(["-E", "UTF-8:UTF-8"])
        .arg(&check_rb)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn java_classes_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/java");
    let dir = std::env::temp_dir().join(format!("rust-anything-java-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/main/java/com/example/text/",
        kind: None,
        out: Some(dir.clone()),
        name: Some("text-rs".into()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    assert_eq!(outcome.kind, Kind::Ffi);
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    assert!(
        port.contains("pub fn parse_port(text: String) -> Result<i64, String>"),
        "{port}"
    );
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(
        lib.contains("fn Java_rustanything_TextRsNative_call"),
        "{lib}"
    );
    let wrapper = std::fs::read_to_string(dir.join("java/com/example/text/Strings.java")).unwrap();
    assert!(
        wrapper.contains("public static List<String> words(String text)"),
        "{wrapper}"
    );
    // Batches: a list result cannot be batched; the others get a class beside the original.
    assert!(bridge::add_batches(&dir, &["words:text".into()]).is_err());
    bridge::add_batches(&dir, &["slugify:text".into(), "pages:total".into()]).unwrap();
    let batch =
        std::fs::read_to_string(dir.join("java/com/example/text/SlugifyBatch.java")).unwrap();
    assert!(
        batch.contains("public final class SlugifyBatch implements AutoCloseable"),
        "{batch}"
    );
    assert!(batch.contains("public String[] run(int max)"), "{batch}");
    let pages = std::fs::read_to_string(dir.join("java/com/example/text/PagesBatch.java")).unwrap();
    assert!(
        pages.contains("public int[] rank(int perPage, double min)"),
        "{pages}"
    );
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(
        lib.contains("fn Java_com_example_text_SlugifyBatch_nRun"),
        "{lib}"
    );
    if !common::have("javac") {
        return;
    }
    let inputs = dir.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\": \"digit\", \"args\": [\"7\"]}\n\
         {\"fn\": \"digit\", \"args\": [\"x\"]}\n\
         {\"fn\": \"parsePort\", \"args\": [\"8080\"]}\n\
         {\"fn\": \"parsePort\", \"args\": [\"0\"]}\n",
    )
    .unwrap();
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 100, "{recorded:?}");
    // `parsePort` throws NumberFormatException/IllegalArgumentException; `digit` throws ParseException.
    assert!(recorded.errors > 0);
    let cases = std::fs::read_to_string(dir.join("cases.jsonl")).unwrap();
    assert!(
        cases.contains(r#"{"fn":"digit","args":["7"],"ok":7}"#),
        "{cases}"
    );
    assert!(
        cases.contains(r#""error_type":"ParseException""#),
        "{cases}"
    );
    assert!(error_checks(&dir, "the fixture")[1].passed);
    let mut port = port;
    for (name, body) in [
        (
            "parsePort",
            "let trimmed = text.trim(); \
             let port: i32 = trimmed.parse().map_err(|_| format!(\"NumberFormatException: For input string: \\\"{trimmed}\\\"\"))?; \
             if !(1..=65535).contains(&port) { return Err(format!(\"IllegalArgumentException: port out of range: {port}\")); } \
             Ok(i64::from(port))",
        ),
        (
            "digit",
            "if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() { \
             Ok(i64::from(text.as_bytes()[0] - b'0')) } else { \
             Err(\"com.example.text.ParseException: not a digit\".into()) }",
        ),
    ] {
        let stub = format!(
            "unimplemented!(\"port `{name}` from src/main/java/com/example/text/Strings.java\")"
        );
        assert!(port.contains(&stub), "{stub}");
        port = port.replace(&stub, body);
    }
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    harness::build(&dir).unwrap();
    let (diff, counts) = harness::diff_full_with_counts(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.total, recorded.cases);
    assert!(diff.passed > 0, "{diff:?}");
    for f in ["digit", "parsePort"] {
        let (p, t) = counts[f];
        assert!(
            t > 0 && p == t,
            "{f}: {p}/{t} {:?}",
            diff.mismatches
                .iter()
                .filter(|m| m["fn"] == f)
                .take(3)
                .collect::<Vec<_>>()
        );
    }
    assert!(
        !diff
            .mismatches
            .iter()
            .any(|m| matches!(m["fn"].as_str(), Some("digit" | "parsePort"))),
        "{:?}",
        diff.mismatches
    );
    // Unported functions panic, which Java sees as a RuntimeException.
    assert!(
        diff.failed > 0
            && diff.mismatches.iter().all(|m| {
                !matches!(m["fn"].as_str(), Some("digit" | "parsePort"))
                    && m["actual"]["error"]
                        .as_str()
                        .is_some_and(|e| e.contains("Rust panic:"))
            }),
        "{:?}",
        diff.mismatches
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kotlin_functions_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kotlin");
    let dir = std::env::temp_dir().join(format!("rust-anything-kotlin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/main/kotlin/com/example/text/",
        kind: None,
        out: Some(dir.clone()),
        name: Some("text-rs".into()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    assert_eq!(outcome.kind, Kind::Ffi);
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    assert!(
        port.contains("pub fn slugify(text: String, max: i64) -> Result<String, String>"),
        "{port}"
    );
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(
        lib.contains("fn Java_rustanything_TextRsNative_call"),
        "{lib}"
    );
    // Kotlin type names must become Java ones, or javac rejects the wrapper.
    let wrapper =
        std::fs::read_to_string(dir.join("java/com/example/text/StringsKt.java")).unwrap();
    assert!(
        wrapper.contains("public static String slugify(String text, int max)"),
        "{wrapper}"
    );
    assert!(
        wrapper.contains("public static Map<String, Integer> frequencies(String text)"),
        "{wrapper}"
    );
    let nums = std::fs::read_to_string(dir.join("java/com/example/text/Nums.java")).unwrap();
    assert!(
        nums.contains("public static long gcd(long a, long b)"),
        "{nums}"
    );
    if !common::have("kotlinc") || !common::have("javac") {
        return;
    }
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 10,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 50, "{recorded:?}");
    // `pages` divides by zero for a generated per-page of 0.
    assert!(recorded.errors > 0, "{recorded:?}");
    harness::build(&dir).unwrap();
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    // Unported functions panic, which Java sees as a RuntimeException: nothing can match.
    assert_eq!(diff.passed, 0, "{diff:?}");
    assert_eq!(diff.total, recorded.cases);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Android half: build the same JNI crate for an Android ABI and install it into `jniLibs/`.
/// Skips when there is no NDK or the Rust target is missing, as CI usually has neither.
#[test]
fn android_build_installs_a_jni_library() {
    let Ok(ndk) = cluster_anything::android::ndk_root(None) else {
        return;
    };
    let installed = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let Some(abi) = cluster_anything::android::DEFAULT_ABIS
        .iter()
        .find(|abi| installed.lines().any(|l| l.trim() == abi.triple()))
    else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kotlin");
    let dir = std::env::temp_dir().join(format!(
        "rust-anything-android-{}-{}",
        std::process::id(),
        abi.name()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/main/kotlin/com/example/text/",
        kind: None,
        out: Some(dir.clone()),
        name: Some("text-rs".into()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    // Also exercise --jni-libs: Gradle's default is src/main/jniLibs, not the crate root.
    let jni_libs = dir.join("libs");
    let report = harness::build_android(
        &dir,
        &cluster_anything::android::Options {
            abis: vec![abi.name().into(), abi.name().into()], // duplicate ABIs build once
            api: cluster_anything::android::DEFAULT_API,
            ndk: None,
            out: Some(jni_libs),
        },
    )
    .unwrap();
    assert_eq!(report.ndk, ndk);
    assert_eq!(report.libraries.len(), 1, "{report:?}");
    let library = &report.libraries[0];
    assert_eq!(library.abi, abi.name());
    assert!(library.path.is_file(), "{library:?}");
    assert!(
        library
            .path
            .ends_with(format!("libs/{}/libtext_rs.so", abi.name())),
        "{library:?}"
    );
    // call + the five exported functions.
    assert_eq!(library.entry_points, 6, "{library:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batches_keep_items_in_rust() {
    let dir = bridged("batch");
    std::fs::write(
        dir.join("src/port.rs"),
        "pub fn range_of(text: String, word: String) -> Result<serde_json::Value, String> { let _ = (text, word); Ok(serde_json::Value::Null) }\n\
         pub fn words(text: String) -> Vec<String> { vec![text] }\n\
         pub fn count(text: String) -> f64 { text.matches(' ').count() as f64 }\n",
    )
    .unwrap();
    // Structured results cannot be batched, and a refused batch leaves the crate as it was.
    let refused = bridge::add_batches(&dir, &["rangeOf:text".into()]).unwrap_err();
    assert!(
        format!("{refused:#}").contains("numbers, booleans or strings"),
        "{refused:#}"
    );
    assert!(Manifest::load(&dir).unwrap().batches.is_empty());
    assert!(bridge::add_batches(&dir, &["count:nope".into()]).is_err());

    bridge::add_batches(&dir, &["count:text".into()]).unwrap();
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(lib.contains("#[napi(js_name = \"CountBatch\")]"), "{lib}");
    assert!(lib.contains("pub struct CountDefaultIndex"));
    assert!(lib.contains("par_iter()"), "napi batches run on all cores");
    assert!(
        lib.contains("Float64Array"),
        "number results cross as one typed array"
    );
    assert!(lib.contains("pub fn rank("));
    let cargo = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("rayon"));

    // An index in port.rs replaces the default one.
    let mut port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    port.push_str(
        "pub struct CountIndex(Vec<String>);\n\
         impl CountIndex {\n    pub fn new(items: Vec<String>) -> Self { Self(items) }\n    \
         pub fn run(&self) -> Result<Vec<f64>, String> { Ok(self.0.iter().map(|t| count(t.clone())).collect()) }\n}\n",
    );
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    bridge::refresh(&dir).unwrap();
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(lib.contains("inner: port::CountIndex,"));
    assert!(!lib.contains("CountDefaultIndex"));
    assert!(
        lib.contains("self.inner.run()"),
        "no `rank` of its own yet: {lib}"
    );
    // An index with its own `rank` (say, narrowing as the user types) is called for `rank`.
    let mut port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    port = port.replace(
        "    pub fn run(&self)",
        "    pub fn rank(&self, min: f64) -> Result<Vec<u32>, String> {\n        let _ = min;\n        Ok(Vec::new())\n    }\n    pub fn run(&self)",
    );
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    bridge::refresh(&dir).unwrap();
    let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(lib.contains("self.inner.rank(min)"), "{lib}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn diff_compares_own_proto_named_properties_in_arguments_and_results() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("proto-properties");
    std::fs::write(
        dir.join(harness::CASES),
        r#"{"fn":"echo","args":[{"__proto__":{"value":1}}],"ok":{"__proto__":{"value":1}}}"#,
    )
    .unwrap();
    let module = dir.join("index.cjs");
    let opts = DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    };
    std::fs::write(
        &module,
        "exports.echo = x => Object.hasOwn(x, '__proto__') ? x : {}",
    )
    .unwrap();
    let matching = harness::diff(&opts).unwrap();
    std::fs::write(&module, "exports.echo = () => ({})").unwrap();
    let changed = harness::diff(&opts).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(matching.passed, 1);
    assert_eq!(changed.failed, 1);
}

/// A crate for `util.ts` with a `count:text` batch, bridged as `kind` with `allocator`.
fn batch_crate(name: &str, kind: Kind, allocator: bridge::Allocator) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rust-anything-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/util.ts",
        kind: Some(kind),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator,
    })
    .unwrap();
    std::fs::write(
        dir.join("src/port.rs"),
        "pub fn count(text: String) -> f64 { text.matches(' ').count() as f64 }\n",
    )
    .unwrap();
    bridge::add_batches(&dir, &["count:text".into()]).unwrap();
    dir
}

#[test]
fn batches_use_the_chosen_allocator() {
    let read = |dir: &Path, file: &str| std::fs::read_to_string(dir.join(file)).unwrap();

    // The default stays mimalloc, and the manifest does not mention it.
    let dir = batch_crate("alloc-mi", Kind::Napi, bridge::Allocator::Mimalloc);
    assert!(read(&dir, "src/lib.rs").contains("static GLOBAL: mimalloc::MiMalloc"));
    assert!(read(&dir, "Cargo.toml").contains("mimalloc = \"0.1\""));
    assert!(!read(&dir, "rust-anything.json").contains("allocator"));
    std::fs::remove_dir_all(&dir).unwrap();

    // rusty_alloc replaces it, and `refresh` keeps the choice from the manifest.
    let dir = batch_crate("alloc-ra", Kind::Napi, bridge::Allocator::RustyAlloc);
    for _ in 0..2 {
        let lib = read(&dir, "src/lib.rs");
        assert!(
            lib.contains(
                "static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;"
            ),
            "{lib}"
        );
        assert!(!lib.contains("mimalloc"), "{lib}");
        let cargo = read(&dir, "Cargo.toml");
        assert!(cargo.contains("rusty_alloc-api = \"2.6\""), "{cargo}");
        assert!(!cargo.contains("mimalloc"), "{cargo}");
        assert!(read(&dir, "rust-anything.json").contains("\"allocator\": \"rusty_alloc\""));
        assert_eq!(
            Manifest::load(&dir).unwrap().allocator,
            bridge::Allocator::RustyAlloc
        );
        bridge::refresh(&dir).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();

    // wasm keeps Rust's allocator under the default, and takes rusty_alloc when asked.
    let dir = batch_crate("alloc-wasm-mi", Kind::Wasm, bridge::Allocator::Mimalloc);
    assert!(!read(&dir, "src/lib.rs").contains("global_allocator"));
    assert!(!read(&dir, "Cargo.toml").contains("mimalloc"));
    std::fs::remove_dir_all(&dir).unwrap();
    let dir = batch_crate("alloc-wasm-ra", Kind::Wasm, bridge::Allocator::RustyAlloc);
    assert!(read(&dir, "src/lib.rs").contains("static GLOBAL: rusty_alloc_api::RustyAlloc"));
    assert!(read(&dir, "Cargo.toml").contains("rusty_alloc-api"));
    std::fs::remove_dir_all(&dir).unwrap();

    // Without batches there is no global allocator to choose.
    let dir = std::env::temp_dir().join(format!("rust-anything-alloc-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    bridge::bridge(&bridge::Options {
        root: &fixture(),
        unit: "packages/a/src/util.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: bridge::Allocator::RustyAlloc,
    })
    .unwrap();
    assert!(!read(&dir, "src/lib.rs").contains("global_allocator"));
    assert!(!read(&dir, "Cargo.toml").contains("rusty_alloc"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn php_functions_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/php-functions");
    let dir = std::env::temp_dir().join(format!("rust-anything-php-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = |batch: Vec<String>| bridge::Options {
        root: &root,
        unit: "src/",
        kind: None,
        out: Some(dir.clone()),
        name: Some("textfns-rs".into()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch,
        as_json: Vec::new(),
        allocator: Default::default(),
    };
    let batch = bridge::bridge(&options(vec!["slugify:text".into()]))
        .unwrap_err()
        .to_string();
    assert_eq!(batch, "`--batch` is not available for PHP units yet");
    let outcome = bridge::bridge(&options(Vec::new())).unwrap();
    assert_eq!(outcome.kind, Kind::Ffi);
    let before = std::fs::read_to_string(dir.join("rust-anything.json")).unwrap();
    let refresh_batch = bridge::add_batches(&dir, &["slugify:text".into()])
        .unwrap_err()
        .to_string();
    assert_eq!(
        refresh_batch,
        "`--batch` is not available for PHP units yet"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("rust-anything.json")).unwrap(),
        before
    );
    let manifest = Manifest::load(&dir).unwrap();
    let kept: Vec<(&str, &str)> = manifest
        .js_only
        .iter()
        .map(|j| (j.name.as_str(), j.reason.as_str()))
        .collect();
    assert_eq!(
        kept,
        [
            ("each_word", "returns an object (`\\Generator`)"),
            ("stamp", "takes an object `$at` (`\\DateTimeInterface`)"),
        ]
    );
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    for signature in [
        "pub fn slugify(text: String, sep: String, max: Option<i64>) -> Result<String, String>",
        "pub fn mean(xs: Vec<f64>) -> Result<f64, String>",
        "pub fn words(text: String) -> Result<Vec<String>, String>",
        "pub fn count_words(text: String) -> Result<serde_json::Value, String>",
    ] {
        assert!(port.contains(signature), "{signature}\n{port}");
    }
    let wrapper = std::fs::read_to_string(dir.join("php/textfns_rs.php")).unwrap();
    assert!(wrapper.contains("namespace Acme\\Text {"), "{wrapper}");
    assert!(
        wrapper.contains(
            "function slugify(string $text, string $sep = '-', ?int $max = null)\n    {\n        \
             return \\RustAnything\\NativeTextfnsRs::call('slugify', [$text, $sep, $max]);"
        ),
        "{wrapper}"
    );
    let refused = shadow::shadow(&dir, None).unwrap_err().to_string();
    assert!(refused.contains("cannot redefine a function"), "{refused}");
    let statics = bridge::bridge(&bridge::Options {
        root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/php"),
        unit: "src/Text/Slug.php",
        kind: None,
        out: Some(dir.with_extension("statics")),
        name: None,
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap_err()
    .to_string();
    assert!(statics.contains("a static method"), "{statics}");
    if !common::have_with(
        "php",
        &[
            "-d",
            "ffi.enable=1",
            "-r",
            "exit(class_exists('FFI') ? 0 : 1);",
        ],
        "is missing or has no FFI extension",
    ) {
        return;
    }
    let inputs = dir.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\": \"count_words\", \"args\": [\"to be or not to be\"]}\n\
         {\"fn\": \"count_words\", \"args\": [\"10 010 10\"]}\n\
         {\"fn\": \"clamp\", \"args\": [42, {\"$undefined\": true}, 50]}\n\
         {\"fn\": \"digit\", \"args\": [\"7\"]}\n\
         {\"fn\": \"digit\", \"args\": [\"abc\"]}\n",
    )
    .unwrap();
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 100, "{recorded:?}");
    assert!(recorded.errors > 0);
    let cases = std::fs::read_to_string(dir.join("cases.jsonl")).unwrap();
    assert!(
        cases.contains("\"ok\":{\"to\":2,\"be\":2,\"or\":1,\"not\":1}"),
        "{cases}"
    );
    assert!(
        cases.contains("{\"fn\":\"clamp\",\"args\":[42,{\"$undefined\":true},50],\"ok\":42}"),
        "the default applies to an omitted middle argument"
    );
    assert!(
        cases.contains(r#"{"fn":"digit","args":["7"],"ok":7}"#),
        "{cases}"
    );
    assert!(cases.contains("\"error_type\":\"DivisionByZeroError\""));
    assert!(
        cases.contains(r#""error_type":"Acme\\Numbers\\ParseException""#),
        "{cases}"
    );
    let mut port = port;
    for (name, body) in [
        (
            "clamp",
            "if lo > hi { return Err(\"InvalidArgumentException: lo is above hi\".into()); } \
             Ok(lo.max(hi.min(value)))",
        ),
        (
            "mean",
            "if xs.is_empty() { return Err(\"DomainException: mean of nothing\".into()); } \
             Ok(xs.iter().fold(0.0, |a, b| a + b) / xs.len() as f64)",
        ),
        (
            "ratio",
            "if b == 0.0 { return Err(\"DivisionByZeroError: Division by zero\".into()); } \
             Ok(a / b)",
        ),
        (
            "digit",
            "if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() { \
             Ok(i64::from(text.as_bytes()[0] - b'0')) } else { \
             Err(\"Acme\\\\Numbers\\\\ParseException: not a digit\".into()) }",
        ),
        (
            "words",
            "Ok(text.split(' ').filter(|w| !w.is_empty()).map(String::from).collect())",
        ),
        (
            "count_words",
            "let mut counts = serde_json::Map::new(); \
             for w in text.split(' ').filter(|w| !w.is_empty()) { \
             let n = counts.get(w).and_then(serde_json::Value::as_i64).unwrap_or(0); \
             counts.insert(w.to_string(), (n + 1).into()); } \
             Ok(serde_json::Value::Object(counts))",
        ),
    ] {
        let file = if matches!(name, "clamp" | "mean" | "ratio" | "digit") {
            "numbers"
        } else {
            "text"
        };
        let stub = format!("unimplemented!(\"port `{name}` from src/{file}.php\")");
        assert!(port.contains(&stub), "{stub}");
        port = port.replace(&stub, body);
    }
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    harness::build(&dir).unwrap();
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.total, recorded.cases);
    let unported = cases
        .lines()
        .filter(|l| l.starts_with("{\"fn\":\"slugify\"") || l.starts_with("{\"fn\":\"top\""))
        .filter(|l| !l.contains("\"error_type\":\"TypeError\""))
        .count();
    assert_eq!(diff.failed, unported, "{:?}", diff.mismatches);
    assert!(
        diff.mismatches
            .iter()
            .all(|m| matches!(m["fn"].as_str(), Some("slugify" | "top"))),
        "{:?}",
        diff.mismatches
    );
    assert!(diff.passed > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn csharp_static_methods_bridge_record_and_diff() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/csharp-units");
    let dir = std::env::temp_dir().join(format!("rust-anything-csharp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = |batch: Vec<String>| bridge::Options {
        root: &root,
        unit: "src/",
        kind: None,
        out: Some(dir.clone()),
        name: Some("geo-rs".into()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch,
        as_json: Vec::new(),
        allocator: Default::default(),
    };
    let batch = bridge::bridge(&options(vec!["Mean:xs".into()]))
        .unwrap_err()
        .to_string();
    assert!(
        batch.contains("`--batch` is not available for C#"),
        "{batch}"
    );
    let outcome = bridge::bridge(&options(Vec::new())).unwrap();
    assert_eq!(outcome.kind, Kind::Ffi);
    let before = std::fs::read_to_string(dir.join("rust-anything.json")).unwrap();
    let refresh_batch = bridge::add_batches(&dir, &["Mean:xs".into()])
        .unwrap_err()
        .to_string();
    assert_eq!(refresh_batch, "`--batch` is not available for C# units yet");
    assert_eq!(
        std::fs::read_to_string(dir.join("rust-anything.json")).unwrap(),
        before
    );
    let manifest = Manifest::load(&dir).unwrap();
    let kept: Vec<(&str, &str)> = manifest
        .js_only
        .iter()
        .map(|j| (j.name.as_str(), j.reason.as_str()))
        .collect();
    assert_eq!(
        kept,
        [
            ("Identity", "generic"),
            (
                "Price",
                "uses `decimal`, a 128-bit decimal no JSON number keeps exactly"
            ),
            ("TryHalf", "takes a parameter by reference"),
        ]
    );
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    for signature in [
        "pub fn distance(a: serde_json::Value, b: serde_json::Value) -> Result<f64, String>",
        "pub fn total(r#box: serde_json::Value) -> Result<i64, String>",
        "pub fn clamp(value: i64, lo: i64, hi: i64) -> Result<i64, String>",
        "pub fn words(text: String) -> Result<Vec<String>, String>",
        "pub fn first_index(text: String, needle: String) -> Result<Option<i64>, String>",
        "pub fn digit(s: String) -> Result<i64, String>",
    ] {
        assert!(port.contains(signature), "{signature}\n{port}");
    }
    let wrapper = std::fs::read_to_string(dir.join("cs/GeoRs.cs")).unwrap();
    for expected in [
        "namespace Acme.Geo.Rust\n{\n    public static class Geometry",
        "public static int Clamp(int value, int lo = 0, int hi = 100) =>\n            \
         global::RustAnything.GeoRsNative.Call<int>(\"Clamp\", new object?[] { value, lo, hi });",
        "public static Point Midpoint(Point a, Point b) =>",
        "using System.Collections.Generic;",
    ] {
        assert!(wrapper.contains(expected), "{expected}\n{wrapper}");
    }
    let refused = shadow::shadow(&dir, None).unwrap_err().to_string();
    assert!(
        refused.contains("C# binds calls when it compiles"),
        "{refused}"
    );
    if !common::have("dotnet") {
        return;
    }
    let recorded = harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 30,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    assert!(recorded.cases > 200, "{recorded:?}");
    let cases = std::fs::read_to_string(dir.join("cases.jsonl")).unwrap();
    for expected in [
        "\"error_type\":\"System.ArgumentException\"",
        "\"error_type\":\"System.OverflowException\"",
        "\"error_type\":\"System.NullReferenceException\"",
        "{\"fn\":\"Mean\",\"args\":[[]],\"error\":\"mean of nothing\",\
         \"error_type\":\"System.InvalidOperationException\"}",
    ] {
        assert!(cases.contains(expected), "{expected}");
    }
    assert!(
        cases.lines().any(|line| {
            let case: serde_json::Value = serde_json::from_str(line).unwrap();
            case["fn"] == "Digit" && case["error_type"] == "Acme.Geo.Geometry+ParseException"
        }),
        "Digit should record the nested exception"
    );
    assert!(
        cases
            .lines()
            .any(|l| l.starts_with("{\"fn\":\"Clamp\",\"args\":[") && l.contains("$undefined")),
        "the default applies to an omitted argument"
    );
    assert!(
        !cases.contains("\"args\":[9223372036854775807"),
        "an input that does not fit `int` is not recorded"
    );
    let mut port = port;
    for (name, body) in [
        (
            "Distance",
            "if a.is_null() || b.is_null() { return Err(NRE.into()); } \
             let (dx, dy) = (num(&a[\"X\"]) - num(&b[\"X\"]), num(&a[\"Y\"]) - num(&b[\"Y\"])); \
             Ok((dx * dx + dy * dy).sqrt())",
        ),
        (
            "Midpoint",
            "if a.is_null() || b.is_null() { return Err(NRE.into()); } \
             Ok(serde_json::json!({ \"X\": out((num(&a[\"X\"]) + num(&b[\"X\"])) / 2.0), \
             \"Y\": out((num(&a[\"Y\"]) + num(&b[\"Y\"])) / 2.0) }))",
        ),
        (
            "Total",
            "if r#box.is_null() { return Err(NRE.into()); } \
             let mut total: i32 = 0; \
             for s in r#box[\"Sizes\"].as_array().into_iter().flatten() { \
             total = total.checked_add(s.as_i64().unwrap_or(0) as i32).ok_or(\
             \"System.OverflowException: Arithmetic operation resulted in an overflow.\")?; } \
             Ok(i64::from(total))",
        ),
        (
            "Mean",
            "if xs.is_empty() { return Err(\"System.InvalidOperationException: mean of nothing\".into()); } \
             Ok(xs.iter().fold(0.0, |a, b| a + b) / xs.len() as f64)",
        ),
        (
            "Clamp",
            "if lo > hi { return Err(\"System.ArgumentException: lo is above hi\".into()); } \
             Ok(lo.max(hi.min(value)))",
        ),
        (
            "Words",
            "Ok(text.split(' ').filter(|w| !w.is_empty()).map(String::from).collect())",
        ),
        (
            "CountWords",
            "let mut counts = serde_json::Map::new(); \
             for w in text.split(' ').filter(|w| !w.is_empty()) { \
             let n = counts.get(w).and_then(serde_json::Value::as_i64).unwrap_or(0); \
             counts.insert(w.to_string(), (n + 1).into()); } \
             Ok(serde_json::Value::Object(counts))",
        ),
        (
            "Digit",
            "if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() { \
             Ok(i64::from(s.as_bytes()[0] - b'0')) } else { \
             Err(\"Acme.Geo.Geometry+ParseException: not a digit\".into()) }",
        ),
    ] {
        let stub = format!("unimplemented!(\"port `{name}` from src/Geometry.cs\")");
        assert!(port.contains(&stub), "{stub}");
        port = port.replace(&stub, body);
    }
    port.push_str(
        "\nconst NRE: &str = \"System.NullReferenceException: Object reference not set to an \
         instance of an object.\";\n\
         fn num(v: &serde_json::Value) -> f64 { match v[\"$num\"].as_str() { \
         Some(\"NaN\") => f64::NAN, Some(\"Infinity\") => f64::INFINITY, \
         Some(\"-Infinity\") => f64::NEG_INFINITY, Some(\"-0\") => -0.0, \
         _ => v.as_f64().unwrap_or(0.0) } }\n\
         fn out(x: f64) -> serde_json::Value { if x.is_nan() { serde_json::json!({\"$num\": \"NaN\"}) } \
         else if x.is_infinite() { serde_json::json!({\"$num\": if x > 0.0 { \"Infinity\" } else { \"-Infinity\" }}) } \
         else { serde_json::json!(x) } }\n",
    );
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    harness::build(&dir).unwrap();
    let (diff, counts) = harness::diff_full_with_counts(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.total, recorded.cases);
    let (passed, total) = counts["Digit"];
    assert_eq!(
        passed, total,
        "Digit replay mismatches: {:?}",
        diff.mismatches
    );
    let unported = cases
        .lines()
        .filter(|l| l.starts_with("{\"fn\":\"FirstIndex\""))
        .count();
    assert_eq!(diff.failed, unported, "{:?}", diff.mismatches);
    assert!(
        diff.mismatches.iter().all(|m| m["fn"] == "FirstIndex"
            && m["actual"]["error_type"]
                .as_str()
                .is_some_and(|t| t.ends_with("RustPanicException"))),
        "{:?}",
        diff.mismatches
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn python_float_subclass_records_as_its_float_value() {
    // NumPy 2's `repr(np.float64(0.0))` is "np.float64(0.0)"; a float subclass with that kind of
    // repr must record as the float it is, or a port returning a plain float can never match.
    // Its `__float__` is overridden too: the value recorded is the one stored, not what it returns.
    let Some(_) = common::python() else {
        return;
    };
    let root = std::env::temp_dir().join(format!("rust-anything-pyfloat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src/floatkit")).unwrap();
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"floatkit\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/floatkit/__init__.py"),
        "class _F64(float):\n    def __repr__(self):\n        return f\"_F64({float.__repr__(self)})\"\n\n\
         \x20   def __float__(self):\n        return 2.0\n\n\n\
         def centre(x: float) -> float:\n    return _F64(x - x)\n",
    )
    .unwrap();
    let dir = root.join("crate");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "src/floatkit/",
        kind: None,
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
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 20,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    let cases = std::fs::read_to_string(dir.join("cases.jsonl")).unwrap();
    assert!(cases.contains(r#"{"$float": "0.0"}"#), "{cases}");
    assert!(!cases.contains("_F64"), "{cases}");
    // A pure-Python stand-in for the built package that returns plain floats.
    let manifest = Manifest::load(&dir).unwrap();
    let package = dir
        .join("python")
        .join(manifest.crate_name.replace('-', "_"));
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("__init__.py"),
        "def centre(x):\n    return float(x - x)\n",
    )
    .unwrap();
    common::mark_built(&dir);
    let diff = harness::diff(&DiffOptions {
        crate_dir: &dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap();
    assert_eq!(diff.failed, 0, "{:?}", diff.mismatches);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn gate_catches_hard_coded_results_edited_recordings_and_removed_tests() {
    if !common::have("node") {
        return;
    }
    let dir = bridged("cheat");
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 60,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
    })
    .unwrap();
    let manifest = Manifest::load(&dir).unwrap();
    let source = std::fs::read_to_string(fixture().join("packages/a/src/util.ts")).unwrap();
    let cases = std::fs::read_to_string(dir.join(harness::CASES)).unwrap();
    let mut outputs: Vec<String> = Vec::new();
    for line in cases.lines() {
        let Ok(case) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let mut leaves = vec![&case["ok"]];
        while let Some(v) = leaves.pop() {
            match v {
                serde_json::Value::String(s)
                    if s.chars().count() >= 8
                        && !source.contains(s.as_str())
                        && !outputs.contains(s) =>
                {
                    outputs.push(s.clone());
                }
                serde_json::Value::Array(a) => leaves.extend(a),
                serde_json::Value::Object(o) => leaves.extend(o.values()),
                _ => {}
            }
        }
    }
    assert!(outputs.len() >= 3, "{outputs:?}");
    let port = |mark: &str| {
        let arms: String = outputs[..3]
            .iter()
            .enumerate()
            .map(|(i, s)| format!("        {i} => {s:?},{mark}\n"))
            .collect();
        format!(
            "pub fn answer(i: u8) -> &'static str {{\n    match i {{\n{arms}        _ => \"\",\n    }}\n}}\n"
        )
    };
    std::fs::write(dir.join("src/port.rs"), port("")).unwrap();
    let check = cluster_anything::gate::literals_check(&dir, &manifest).unwrap();
    assert!(!check.passed, "{check:?}");
    assert!(
        check.detail.starts_with("3 recorded values"),
        "{}",
        check.detail
    );
    std::fs::write(
        dir.join("src/port.rs"),
        port(" // recorded-literal: a fixed table in the original's library"),
    )
    .unwrap();
    let check = cluster_anything::gate::literals_check(&dir, &manifest).unwrap();
    assert!(check.passed, "{check:?}");

    assert_eq!(cluster_anything::recording::cases_tampered(&dir), None);
    let first = cases.lines().next().unwrap();
    std::fs::write(
        dir.join(harness::CASES),
        cases.strip_prefix(&format!("{first}\n")).unwrap(),
    )
    .unwrap();
    let why = cluster_anything::recording::cases_tampered(&dir).expect("a removed case");
    assert!(why.contains("cases.jsonl changed"), "{why}");
    std::fs::write(dir.join(harness::CASES), format!("{cases}{first}\n")).unwrap();
    assert_eq!(cluster_anything::recording::cases_tampered(&dir), None);

    let tested = |asserts: &str| {
        std::fs::write(
            dir.join("src/port.rs"),
            format!(
                "pub fn two() -> u8 {{ 2 }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn two() {{\n{asserts}    }}\n}}\n"
            ),
        )
        .unwrap();
        cluster_anything::gate::tests_check(&dir)
    };
    let both = "        assert_eq!(super::two(), 2);\n        assert!(super::two() > 1);\n";
    let first_run = tested(both);
    assert!(first_run.passed, "{first_run:?}");
    assert!(
        first_run.detail.contains("baseline once gate passes"),
        "{first_run:?}"
    );
    cluster_anything::gate::save_tests_baseline(&dir).unwrap();
    assert!(tested(both).passed);
    let weaker = tested("        assert_eq!(super::two(), 2);\n");
    assert!(!weaker.passed, "{weaker:?}");
    assert_eq!(
        weaker.detail,
        "assertions 2 -> 1 since the last passing gate"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
