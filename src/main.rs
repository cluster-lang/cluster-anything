use cluster_anything::walk::Canonical;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

/// `println!` that stops quietly when stdout is closed (`cluster-anything ... | head`).
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

macro_rules! say_raw {
    ($($arg:tt)*) => {{
        let _ = write!(std::io::stdout().lock(), $($arg)*);
    }};
}

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use cluster_anything::{
    analyze, app, app_shadow, bridge, drift, front_door, gate, harness, lift, mcp, report, shadow,
};

#[derive(Parser)]
#[command(
    name = "cluster-anything",
    version,
    about = "Rewrite TypeScript/JavaScript, Python, C, Go, Ruby, Java, Kotlin, PHP, C# or PowerShell apps in pure Cluster (.cl), one verified piece at a time",
    after_help = "Loop per unit: analyze -> modules ensure -> bridge -> record -> port src/port.cl -> build -> diff -> shadow -> gate\nOnly the slow part: go --agent claude -- <workload>, then enable/disable and report"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Napi,
    Wasm,
    Cluster,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TargetArg {
    Cluster,
    Rust,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Profile {
    /// Run on this machine.
    Host,
    /// Run on Android: the JNI library for the ABIs in `jniLibs/`, and on a connected device when
    /// replaying.
    Android,
}

#[derive(Subcommand)]
enum Cmd {
    /// 1. Map a repository and write a ranked, ordered migration plan.
    Analyze {
        /// Repository root.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Print the machine-readable report (schema `rust-anything/analyze@1`) instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Write to this file instead of stdout.
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Source language; detected from the repository when omitted.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// Plan a whole-app port: entry points and shape, every dependency (imported or
        /// declared) with its crate, pieces in port order, and decisions for the user.
        #[arg(long)]
        whole_app: bool,
    },
    /// 2. Scaffold a Rust crate with bindings for one unit.
    Bridge {
        /// Repository root.
        root: PathBuf,
        /// Unit id, as `analyze` lists it.
        unit: String,
        /// Target language output: `cluster` (default, emits pure `.cl` + `cl.toml`) or `rust`.
        #[arg(long, value_enum)]
        target: Option<TargetArg>,
        /// TS/JS units: napi or wasm; or `cluster`. Defaults to pure Cluster when `--target cluster`.
        #[arg(long, value_enum)]
        kind: Option<KindArg>,
        /// Crate folder; defaults to `<root>/rust/<name>`.
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Crate name; defaults to `<unit>-rs`.
        #[arg(long)]
        name: Option<String>,
        /// Bridge a unit the plan marks blocked or keep.
        #[arg(long)]
        force: bool,
        /// Keep an export in the original language: `name` or `"name: reason"`. Repeatable.
        #[arg(long)]
        keep: Vec<String>,
        /// Add a batch class: `function:param` runs `function` over many `param` values kept in
        /// Rust, on all cores (what `profile` recommends for leaves called in loops).
        #[arg(long)]
        batch: Vec<String>,
        /// Bridge a type parameter as JSON values (`--as-json T`) when the app only fills it
        /// with data, instead of keeping the generic export in TS. Repeatable.
        #[arg(long, value_name = "TYPE_PARAM")]
        as_json: Vec<String>,
        /// Global allocator for crates with batches: `mimalloc` (C; wasm keeps Rust's default)
        /// or `rusty_alloc` (pure Rust, no C compiler; wasm too). Kept in `rust-anything.json`.
        #[arg(long, value_enum, default_value = "mimalloc")]
        allocator: bridge::Allocator,
    },
    /// 2b. Regenerate the bindings and the language wrapper from the signatures in `port.rs`.
    Refresh {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Add a batch class: `function:param` runs `function` over many `param` values kept in
        /// Rust, on all cores. Repeat for more.
        #[arg(long)]
        batch: Vec<String>,
    },
    /// 3a. Record what the original's functions return on generated and given inputs.
    Record {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Generated cases per function.
        #[arg(long, default_value_t = 200)]
        count: usize,
        /// Extra cases: JSONL of `{"fn": name, "args": [...]}`, plus `"kwargs": {...}` for Python
        /// and Ruby arguments passed by keyword.
        #[arg(long)]
        inputs: Option<PathBuf>,
        /// Import the original from this JS module (e.g. built output) instead of the TS source.
        #[arg(long)]
        module: Option<PathBuf>,
        /// Resolve npm packages from this folder's `node_modules` (when the repo has none installed).
        #[arg(long)]
        resolve_from: Option<PathBuf>,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
        /// Floats match when they differ by at most this times the larger magnitude (absolute
        /// below 1), e.g. 1e-9 for numeric code. Saved with the crate for diff and gate; 0 removes it.
        #[arg(long, allow_negative_numbers = true)]
        float_tolerance: Option<f64>,
        /// Compare objects regardless of key order, now and in every later `diff`, `gate`, `enable`
        /// and `report`. `--no-ignore-key-order` saves the opposite.
        #[arg(long, overrides_with = "no_ignore_key_order")]
        ignore_key_order: bool,
        /// Save "keep the original's key order", undoing an earlier `--ignore-key-order`.
        #[arg(long, overrides_with = "ignore_key_order")]
        no_ignore_key_order: bool,
        /// Also record every call the original's own test suite makes to the unit's functions:
        /// `--from-tests -- npx jest` (TS/JS, any runner) or `-- pytest` (Python).
        #[arg(long)]
        from_tests: bool,
        /// The test command for `--from-tests`, after `--`; it runs in the original's folder.
        #[arg(last = true)]
        test_command: Vec<String>,
        /// Target: this machine, or a connected Android device (for JVM crates).
        #[arg(long, value_enum, default_value_t = Profile::Host)]
        profile: Profile,
        /// Android device serial; picked automatically when only one is connected.
        #[arg(long)]
        device: Option<String>,
        /// Pin the clock and random numbers while recording and diffing (TS/JS with napi,
        /// Python): `Date.now()`, `new Date()` and `Math.random` (`time.time`, `datetime.now`
        /// and `random`) get fixed values, saved in `pinned.json`, and the port reads them from
        /// `src/port/pinned.rs`. Kept for later runs until `--no-pin-clock`.
        #[arg(long, conflicts_with = "no_pin_clock")]
        pin_clock: bool,
        /// Stop pinning the clock and random numbers.
        #[arg(long)]
        no_pin_clock: bool,
    },
    /// 3b. Build the crate's native module for its language (napi-rs `.node` or wasm-bindgen output
    /// for TS/JS, a PyO3 extension for Python, a shared library for the others) or, with
    /// `--profile android`, the JNI library for Android ABIs into `jniLibs/`.
    Build {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Target: this machine, or Android (needs the NDK and the Rust Android targets).
        #[arg(long, value_enum, default_value_t = Profile::Host)]
        profile: Profile,
        /// Android ABI to build; repeatable. Defaults to arm64-v8a, armeabi-v7a and x86_64.
        #[arg(long)]
        abi: Vec<String>,
        /// Android API level the libraries target (at least 26; defaults to 26).
        #[arg(long)]
        api: Option<u32>,
        /// Android NDK root; found from ANDROID_NDK_HOME or the SDK when omitted.
        #[arg(long)]
        ndk: Option<PathBuf>,
        /// Where to install the Android libraries; defaults to `<crate>/jniLibs`.
        #[arg(long)]
        jni_libs: Option<PathBuf>,
    },
    /// 3c. Replay recorded cases against the Rust module.
    Diff {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Target: this machine, or a connected Android device (for JVM crates).
        #[arg(long, value_enum, default_value_t = Profile::Host)]
        profile: Profile,
        /// Android device serial; picked automatically when only one is connected.
        #[arg(long)]
        device: Option<String>,
        /// Android libraries folder to diff; defaults to `<crate>/jniLibs`.
        #[arg(long)]
        jni_libs: Option<PathBuf>,
        /// Test this JS module instead of the crate's `index.cjs`.
        #[arg(long)]
        module: Option<PathBuf>,
        /// Compare objects regardless of key order.
        #[arg(long)]
        ignore_key_order: bool,
        /// Floats match within this tolerance for this run (the one saved by `record` otherwise).
        #[arg(long, allow_negative_numbers = true)]
        float_tolerance: Option<f64>,
        /// Print mismatches as shapes only: where they differ, types, lengths and hashes, never
        /// values or arguments; safe to paste into an issue or hand to another agent.
        #[arg(long)]
        redact: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
    },
    /// 3d. Time the recorded cases on the original and on Rust, bridge included.
    Bench {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Minimum measured time per function and side, in milliseconds.
        #[arg(long, default_value_t = 200)]
        min_ms: u64,
        /// Resolve npm packages the original imports from this folder's `node_modules`.
        #[arg(long)]
        resolve_from: Option<PathBuf>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
    },
    /// 3e. Run fresh inputs from a new seed through the original and the port and report where
    /// they differ: what the recorded cases did not cover.
    Fuzz {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Fresh cases per function (and scenarios per class) in each round.
        #[arg(long, default_value_t = 200)]
        cases: usize,
        /// Seed of the first round; random (and printed) when omitted. Later rounds count up.
        #[arg(long)]
        seed: Option<u64>,
        /// Keep running new rounds until this many seconds have passed (one round otherwise).
        #[arg(long, value_name = "SECS", allow_negative_numbers = true)]
        time: Option<f64>,
        /// Append the mismatching cases (`--keep`) or every fresh case (`--keep=all`) to
        /// `cases.jsonl`, so the next diff and gate check them.
        #[arg(long, value_enum, num_args = 0..=1, require_equals = true, default_missing_value = "mismatches")]
        keep: Option<cluster_anything::fuzz::Keep>,
        /// Resolve npm packages the original imports from this folder's `node_modules`.
        #[arg(long)]
        resolve_from: Option<PathBuf>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
    },
    /// Run a real workload under the language's profiler and say what to port: hot functions,
    /// their callers, and loops to batch. `rust-anything profile <repo> -- node bench.mjs` (also
    /// `python3 x.py`, `go test -bench . ./pkg`, `java ...`, `ruby x.rb`)
    Profile {
        /// Repository root.
        root: PathBuf,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Source language; detected from the repository when omitted.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// The workload, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// The hot-path loop in one command: profile the workload, bridge the top portable function,
    /// record it, hand the port to an agent, then build, diff and gate it, and switch it on only
    /// when everything matches. `rust-anything go --agent claude -- python3 app.py`
    Go {
        /// Repository root, as `profile` takes it.
        #[arg(value_name = "ROOT", conflicts_with = "root")]
        path: Option<PathBuf>,
        /// Repository root.
        #[arg(long)]
        root: Option<PathBuf>,
        /// `claude`, `codex`, or any command that reads a prompt on stdin. Without it, `go` writes
        /// the crate's TASK.md and stops; run it again once `src/port.rs` is ported.
        #[arg(long)]
        agent: Option<String>,
        /// Port this function instead of the profile's pick.
        #[arg(long)]
        function: Option<String>,
        /// Source language; detected from the repository when omitted.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// Generated cases per function, on top of the calls the workload makes.
        #[arg(long, default_value_t = 200)]
        count: usize,
        /// Agent turns: the port, then one more per failing diff or gate (default: 3).
        #[arg(long)]
        rounds: Option<usize>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// The workload, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Switch a ported unit on: one marked block in the original source files rebinds its
    /// functions to the Rust module, for every caller (TS/JS, Python and PowerShell). `disable` removes it.
    Enable {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Switch on only these exported functions (repeatable).
        #[arg(long = "only")]
        only: Vec<String>,
        /// Switch on only the functions whose recorded cases all match; leave the rest in the original.
        #[arg(long, conflicts_with_all = ["only", "force"])]
        partial: bool,
        /// Switch it on even when recorded cases differ.
        #[arg(long)]
        force: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch a unit off: removes exactly the lines `enable` added.
    Disable {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a unit's result for a pull request or README: REPORT.md and card.svg with the
    /// recorded cases matched, the speedup from bench, the fallback rate and the machine.
    Report {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Output folder; defaults to `<crate>/report`.
        #[arg(long, short, value_parser = absolute)]
        out: Option<PathBuf>,
        /// Minimum measured time per function and side, in milliseconds.
        #[arg(long, default_value_t = 200)]
        min_ms: u64,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
        /// Resolve npm packages the original imports from this folder's `node_modules`.
        #[arg(long, value_parser = absolute)]
        resolve_from: Option<PathBuf>,
    },
    /// Remove the build cache every port and bridge shares (CARGO_TARGET_DIR when set, else
    /// rust-anything/target in your cache folder). Ports rebuild on their next build.
    Clean {
        /// Only print the folder and its size.
        #[arg(long)]
        dry_run: bool,
        /// Remove it even when CARGO_TARGET_DIR names it (other cargo projects may build there).
        #[arg(long)]
        force: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// 4. Generate a drop-in module that runs the original and Rust side by side.
    Shadow {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Where to write the module. The default depends on the language:
        /// `<crate>/shadow/<name>.shadow.ts` (TypeScript), `<crate>/shadow/<name>_shadow.py`
        /// (Python), `<crate>/shadow/<name>_shadow.c` (C), `<crate>/go/shadow/<pkg>.go` (Go),
        /// `<crate>/ruby/<lib>_shadow.rb` (Ruby), and a folder, `<crate>/java/`, for Java and
        /// Kotlin. PHP, C# and PowerShell have no shadow module yet and stop with an error.
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// 5. Check the definition of done for a port.
    Gate {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// Extra arguments for node, e.g. `--node-arg=--import=tsx`.
        #[arg(long = "node-arg", allow_hyphen_values = true)]
        node_args: Vec<String>,
    },
    /// 6. Lay out installable packages and a CI workflow for every platform; never publishes.
    Package {
        /// Crate folder made by `bridge`.
        #[arg(default_value = ".", value_parser = absolute)]
        crate_dir: PathBuf,
        /// Package name on npm or PyPI; defaults to the crate name.
        #[arg(long)]
        name: Option<String>,
        /// Package version; defaults to the original package's.
        #[arg(long)]
        version: Option<String>,
        /// Output folder; defaults to `<crate>/package`.
        #[arg(long, value_parser = absolute)]
        out: Option<PathBuf>,
        /// napi: the module to load where no binary fits (defaults to the original file when it
        /// imports nothing).
        #[arg(long)]
        fallback: Option<String>,
        /// CLI front door: a command the package installs (repeat for more); defaults to the
        /// package name without its scope.
        #[arg(long = "bin")]
        bin: Vec<String>,
        /// CLI front door: the original npm package it falls back to, as <name>@<version>;
        /// defaults to the one in the repository's node_modules.
        #[arg(long)]
        original: Option<String>,
        /// List the files, write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Record the whole app's behavior and replay any build against it (CLIs and servers).
    App {
        #[command(subcommand)]
        command: Box<AppCmd>,
    },
    /// Serve every step as MCP tools over stdio.
    Mcp,
    /// Register rust-anything with your coding agents (Claude Code, Codex, Cursor, Gemini CLI,
    /// OpenCode): the MCP server and, where the agent reads skills, the workflow skill. Keeps your
    /// other settings; run it again any time.
    Setup {
        /// Agents to set up (repeatable); every agent found by default.
        #[arg(long = "agent", value_enum)]
        agents: Vec<cluster_anything::setup::Agent>,
        /// Take the rust-anything entries out again.
        #[arg(long)]
        remove: bool,
        /// Show what would change, write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Change settings files in place without saving a `.rust-anything.bak` copy first.
        #[arg(long)]
        no_backup: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Map the port: every unit of the original, the crate that ports it, its cases and last
    /// diff, the whole app's glue, and which recordings the original changed past since they
    /// were made. Commit the map (`--write`) to see upstream changes in it.
    Map {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Also look for crates in this folder (crates kept outside the repository).
        #[arg(long = "crates")]
        crates: Vec<PathBuf>,
        /// Write the map to rust/PORT_MAP.md in the repository instead of printing it.
        #[arg(long, conflicts_with = "json")]
        write: bool,
        /// Exit 1 when the original changed since any port was recorded.
        #[arg(long)]
        check: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check the language runtimes, the agent setup and the MCP server, with the command that
    /// fixes each problem. Exits 1 when something required is missing.
    Doctor {
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show the port rules every agent prompt includes (rust/RULES.md), or add one: behavior the
    /// port must keep exactly, learned from a correction.
    Rules {
        /// Repository root, or a crate folder made by `bridge`.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Append a rule (repeatable); an exact duplicate is skipped.
        #[arg(long = "add", value_name = "TEXT")]
        add: Vec<String>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Scan dependencies against Cluster `std/` & `packages/`, and synthesize missing pure `.cl` modules.
    Modules {
        #[command(subcommand)]
        command: ModulesCmd,
    },
    /// Convert an entire Python, C, C++, or Rust repository into a standalone pure-Cluster project.
    Convert {
        /// Source repository root.
        #[arg(default_value = ".")]
        source: PathBuf,
        /// Destination Cluster project directory.
        #[arg(long = "out", default_value = "./cluster_out")]
        out: PathBuf,
        /// Source language; auto-detected when omitted.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// LLM mode (`mock`, `offline`, `openai`, `anthropic`, `gemini`, `local`).
        #[arg(long)]
        llm_mode: Option<String>,
        /// IR translation pipeline (`hybrid`, `cir`, `llvm`). Default: `hybrid`.
        #[arg(long)]
        ir_mode: Option<String>,
        /// Override Cluster std/ folder.
        #[arg(long)]
        std_dir: Option<PathBuf>,
        /// Override Cluster packages/ registry folder.
        #[arg(long)]
        packages_dir: Option<PathBuf>,
        /// Build final executable with `--static-pure` zero-libc mode.
        #[arg(long)]
        pure_static: bool,
        /// Enforce `--strict-unsafe` capability/pointer checking.
        #[arg(long)]
        strict_unsafe: bool,
        /// Preview migration plan without writing output files.
        #[arg(long)]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ModulesCmd {
    /// Scan a repository's dependencies and classify into Cluster `std`, `packages`, or `missing`.
    Scan {
        /// Repository root.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Source language; detected when omitted.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// Override Cluster std/ folder.
        #[arg(long)]
        std_dir: Option<PathBuf>,
        /// Override Cluster packages/ registry folder.
        #[arg(long)]
        packages_dir: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Synthesize, check (`cl check`), test (`cl <test>`), and register missing pure `.cl` modules.
    Ensure {
        /// Repository root (scans missing modules when `--pkg` is empty).
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Explicit missing module/package name(s) to build (repeatable).
        #[arg(long = "pkg")]
        pkg: Vec<String>,
        /// Source language when scanning a repository.
        #[arg(long, value_enum)]
        lang: Option<cluster_anything::lang::Lang>,
        /// Override Cluster std/ folder.
        #[arg(long)]
        std_dir: Option<PathBuf>,
        /// Override Cluster packages/ registry folder.
        #[arg(long)]
        packages_dir: Option<PathBuf>,
        /// Preview without writing files.
        #[arg(long)]
        dry_run: bool,
        /// Commit newly verified modules into `packages/cl-module-vol-111`.
        #[arg(long)]
        commit: bool,
        /// Push committed volume to git remote (implies `--commit`).
        #[arg(long)]
        push: bool,
        /// Wire newly built packages directly into this Cluster project (`src/vendor/` + `cl.toml`).
        #[arg(long)]
        wire: Option<PathBuf>,
        /// LLM mode (`mock`, `offline`, `openai`, `anthropic`, `gemini`, `local`).
        #[arg(long)]
        llm_mode: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum AppCmd {
    /// Run the original CLI on cases (its own examples, `--inputs`, semantic traps), twice
    /// each, and store them as trycmd files in `<repo>/rust/app-cases/`.
    /// `rust-anything app record . -- python3 cli.py`
    Record {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Extra cases: JSONL of `{"name", "args": [...], "stdin", "env": {...}, "files": {path: text}}`.
        #[arg(long)]
        inputs: Option<PathBuf>,
        /// Normalizer: `timestamps`, `uuids`, `key-order`, or `name=regex` for your own. Repeatable;
        /// saved with the cases.
        #[arg(long)]
        normalize: Vec<String>,
        /// The name the app is invoked by in its docs (found from the command and manifests when omitted).
        #[arg(long)]
        name: Option<String>,
        /// Leave out the semantic-trap inputs.
        #[arg(long)]
        no_traps: bool,
        /// Seconds before a run is killed (default 30).
        #[arg(long)]
        timeout: Option<u64>,
        /// The app is a server: the command starts it, taking its port from PORT or `{port}`;
        /// cases are requests (curl lines in its docs, `--inputs`, traps), kept in `http/`.
        #[arg(long, conflicts_with = "no_http")]
        http: bool,
        /// Drop a saved server recording and record as a CLI again.
        #[arg(long, conflicts_with_all = [
            "http",
            "port",
            "server_args",
            "pace",
            "ready_timeout",
            "ready",
        ])]
        no_http: bool,
        /// A port the server always listens on (implies --http); 0 removes a saved port.
        #[arg(long)]
        port: Option<u16>,
        /// An argument every server start gets after its command, the original's and every
        /// build's, so the Rust binary is started as the original is (`--arg db.json`).
        /// Repeatable; implies --http; saved with the cases.
        #[arg(
            long = "arg",
            value_name = "ARG",
            allow_hyphen_values = true,
            conflicts_with = "no_args"
        )]
        server_args: Vec<String>,
        /// Clear the saved `--arg` server arguments.
        #[arg(long = "no-args", alias = "no-arg", conflicts_with = "server_args")]
        no_args: bool,
        /// A file or folder of the repository the app reads or writes (a project tree, a
        /// database file, a public folder): snapshotted into `files/` (`http/files/` for a
        /// server) and copied into a fresh working directory before every case (CLIs) or start
        /// (servers). A CLI's written files are what differs from it afterwards, and the files
        /// it removed are compared too. Repeatable; saved with the cases.
        #[arg(long, conflicts_with = "no_fresh")]
        fresh: Vec<String>,
        /// Clear the saved `--fresh` paths and remove the saved snapshot.
        #[arg(long, conflicts_with = "fresh")]
        no_fresh: bool,
        /// Milliseconds to wait after each response before the next request, for work a server
        /// does after answering (a file watcher reloading what it just wrote). Implies --http;
        /// saved with the cases and used by replay; 0 removes it.
        #[arg(long, value_name = "MS")]
        pace: Option<u64>,
        /// Seconds to wait for the server to accept connections before giving up (default 60).
        /// Implies --http; saved with the cases and used by replay and the front door; 0 restores
        /// the default.
        #[arg(long, value_name = "SECS")]
        ready_timeout: Option<u64>,
        /// A request that says the server is ready once it answers 2xx, e.g. `GET /health`, for a
        /// framework that opens its port before its routes work. Implies --http; saved with the
        /// cases and used by replay and the front door.
        #[arg(long, value_name = "METHOD PATH")]
        ready: Option<String>,
        /// Numbers in the output match when they differ by at most this times the larger
        /// magnitude (absolute below 1), e.g. 1e-9 for numeric code. Saved with the cases; 0
        /// removes it.
        #[arg(long, allow_negative_numbers = true)]
        float_tolerance: Option<f64>,
        /// A written file of raw floats, compared value by value within --float-tolerance
        /// instead of byte for byte: `PATH=f32le` or `PATH=f64le`. Repeatable; saved with the
        /// cases.
        #[arg(long = "float-file", value_name = "PATH=FORMAT")]
        float_files: Vec<String>,
        /// Record what leaves the process too: `http` runs a local sink that answers every
        /// request (set as HTTP_PROXY, http_proxy and RUST_ANYTHING_HTTP_SINK), `smtp` a local
        /// mail server (SMTP_HOST, SMTP_PORT) recording decoded headers and MIME parts, and
        /// `smtp-raw` the same server recording the raw MIME DATA. Each case stores what reached
        /// them, in order, and replay compares it. Comma-separated or repeated. Saved with the cases.
        #[arg(long, value_name = "KINDS")]
        effects: Vec<String>,
        /// Point one of the app's own settings at a sink: VAR=http-url, VAR=smtp-host,
        /// VAR=smtp-port or VAR=smtp-url (e.g. WEBHOOK_URL=http-url). Implies that effect.
        #[arg(long, value_name = "VAR=KIND")]
        effect_env: Vec<String>,
        /// Canned response for the HTTP effect sink: `METHOD /path=STATUS [BODY|@FILE]`
        /// (e.g. `POST /v1/charges=201 @fixtures/charge.json` or `POST /hooks/*=500`).
        /// Matched in order with `*` wildcards; unmatched requests get `200 {}`. Enables the
        /// outbound HTTP effect (`--effects http`, not `--http` server mode); saved with the cases
        /// so replay sees identical replies. Repeatable.
        #[arg(long, value_name = "SPEC")]
        effect_response: Vec<String>,
        /// A shell command run before each case (CLIs) or each start (servers) that resets the
        /// database to a known state. Cases then run one at a time. It runs in the folder the
        /// case runs in; a script it names by a relative path with a script extension (`reset.py`,
        /// `seed.sh`, `schema.sql`) is the repository's, other relative paths the case folder's.
        #[arg(long, value_name = "COMMAND")]
        db_reset: Option<String>,
        /// A shell command that prints the database's state (e.g. `sqlite3 app.db .dump`), run
        /// after each case or request in the folder the case runs in; its output is recorded
        /// with the effects.
        #[arg(long, value_name = "COMMAND")]
        db_dump: Option<String>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
        /// The command that runs the original, after `--`; paths are relative to the repository.
        /// Taken from the saved cases when omitted.
        #[arg(last = true)]
        run: Vec<String>,
    },
    /// Run a build against `<repo>/rust/app-cases/`, print passed/total, write a report with a
    /// diff per failing case; exits non-zero on any mismatch.
    Replay {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Command line of the build to test (the original, the front door, the final binary);
        /// the original when omitted.
        #[arg(long)]
        build: Option<String>,
        /// Seconds before a run is killed (default: the one saved by `app record`, 30 seconds
        /// unless it was changed).
        #[arg(long)]
        timeout: Option<u64>,
        /// Servers: the port the build always listens on; otherwise it gets a free one through
        /// PORT and `{port}`.
        #[arg(long)]
        port: Option<u16>,
        /// Replay only this case, by the name the report gives it (a library: only this unit).
        /// The fast, repeatable loop for fixing one mismatch.
        #[arg(long)]
        case: Option<String>,
        /// Write the report and print mismatches as shapes only (no outputs, arguments or
        /// request paths).
        #[arg(long)]
        redact: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Servers: put a proxy in front of the original and a build. Each request is answered by
    /// the original; the build gets the same request and its answer is compared. The build's
    /// outbound HTTP and mail go to local sinks and its files to a fresh copy, so no side effect
    /// happens twice. Mismatches are logged to rust/app-cases/shadow/mismatches.jsonl as shapes
    /// only (no values).
    Shadow {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Command line of the build to compare (the front door, the final binary).
        #[arg(long)]
        build: String,
        /// Port the proxy listens on (a free one, printed, when omitted).
        #[arg(long, value_name = "PORT")]
        listen: Option<u16>,
        /// An original that is already running; otherwise the saved command starts it.
        #[arg(long, value_name = "HOST:PORT")]
        upstream: Option<String>,
        /// Stop after this many requests (for tests and CI); runs until Ctrl-C otherwise.
        #[arg(long, value_name = "N")]
        requests: Option<usize>,
        /// Seconds to wait for each answer (default: the one saved by `app record`, 30 seconds
        /// unless it was changed).
        #[arg(long)]
        timeout: Option<u64>,
        /// Append each mismatching request to rust/app-cases/shadow/inputs.jsonl in
        /// `app record --inputs` format, so `app record --inputs` turns it into a case.
        #[arg(long)]
        keep: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Scaffold `<repo>/rust/app`, the Rust binary that owns the CLI's entry point: a clap parser
    /// for the recorded commands and flags, every command running the original until a unit is
    /// wired. Builds it and replays the cases (100% passed, 100% fallback).
    FrontDoor {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Only write the files; skip the build and replay.
        #[arg(long)]
        no_check: bool,
        /// Treat the repository as a library even if it has a `main`: the front door is a Rust
        /// crate with the public API (found by default when there is no main and no server).
        #[arg(long)]
        library: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Hand commands to a unit's `port.rs` (after it passes gate): adds the crate to `rust/app`,
    /// a glue file to write once, the routing and a kill switch
    /// (`RUST_ANYTHING_UNIT_<NAME>=original`), then builds and replays.
    Wire {
        /// Repository root.
        repo: PathBuf,
        /// Unit crate: its folder, its name under `rust/`, or the unit id it was bridged from.
        unit: String,
        /// A command the unit answers. Repeatable; kept from the last wire when omitted.
        #[arg(long = "command")]
        commands: Vec<String>,
        /// Servers: a route the unit answers, axum syntax (`GET /users/{id}`, `/path` for any
        /// method, `*` for everything else). Repeatable; kept from the last wire when omitted.
        #[arg(long = "route")]
        routes: Vec<String>,
        /// Do not run gate on the unit first (it just passed).
        #[arg(long)]
        skip_gate: bool,
        /// Only write the files; skip the build and replay.
        #[arg(long)]
        no_check: bool,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Make `rust/app` a pure Rust app, once replay passes with fallback rate 0 and every unit
    /// passes gate: removes the fallback and the kill switches, turns the units into plain
    /// libraries, runs the lift checklist and replays the pure binary. Checked on a copy first;
    /// the original stays in place.
    Lift {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check that the recording still describes the original and the port still matches:
    /// replays the original against rust/app-cases (cases it no longer matches changed upstream),
    /// lists examples in its docs that no case records, and replays the build. Writes
    /// rust/app-cases/drift-report.md; exits 1 on any change. For CI after a lift.
    Drift {
        /// Repository root.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Build to check; defaults to rust/app, built with cargo, when it exists.
        #[arg(long)]
        build: Option<String>,
        /// Seconds before a run is killed (default: the one saved by `app record`, 30 seconds
        /// unless it was changed).
        #[arg(long)]
        timeout: Option<u64>,
        /// Print the machine-readable report as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// `3 distinct differences in 41 cases:` and a line per difference, most cases first.
fn say_groups(groups: &[cluster_anything::mismatch::Group]) {
    if groups.is_empty() {
        return;
    }
    let cases: usize = groups.iter().map(|g| g.cases).sum();
    say!(
        "{} in {}:",
        counted(groups.len(), "distinct difference"),
        counted(cases, "case")
    );
    for g in groups {
        say!("  {:>4}  {}  {}", g.cases, g.id, g.label());
    }
}

fn say_replay(replay: &app::ReplayOutcome) {
    say!("{}/{} cases passed", replay.passed, replay.total);
    if let Some(f) = &replay.fallback {
        say!(
            "Fallback rate: {:.1}% ({}/{})",
            f.rate * 100.0,
            f.cases,
            f.total
        );
    }
    say_groups(&replay.groups);
    for f in replay.failures.iter().take(20) {
        let fields: Vec<String> = f
            .problems
            .iter()
            .map(|p| {
                p.at.as_ref()
                    .map_or_else(|| p.field.clone(), |at| at.label())
            })
            .collect();
        say!("- {}: {}", f.case, fields.join(", "));
    }
    if replay.failures.len() > 20 {
        say!("- ... and {} more", replay.failures.len() - 20);
    }
    say!("Report: {}", replay.report.display());
}

/// `n` and `word`, with an `s` unless `n` is one.
fn counted(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode> {
    match Cli::parse().command {
        Cmd::Analyze {
            root,
            json,
            out,
            lang,
            whole_app,
        } => {
            // Said here, not under "analyzing X", so the path is named once (#267).
            if !root
                .try_exists()
                .with_context(|| format!("reading {}", root.display()))?
            {
                anyhow::bail!("no folder {}", root.display());
            }
            let mut report = analyze::analyze_opts(&root, lang)
                .with_context(|| format!("analyzing {}", root.display()))?;
            if whole_app {
                report.whole_app = Some(cluster_anything::whole_app::whole_app(&root, &report));
            }
            let text = if json {
                serde_json::to_string_pretty(&report)? + "\n"
            } else {
                let title = root
                    .canonical()
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| root.display().to_string());
                report::markdown(&report, &title)
            };
            match out {
                Some(path) => std::fs::write(&path, text)
                    .with_context(|| format!("writing {}", path.display()))?,
                None => say_raw!("{text}"),
            }
        }
        Cmd::Bridge {
            root,
            unit,
            target,
            kind,
            out,
            name,
            force,
            keep,
            batch,
            as_json,
            allocator,
        } => {
            let resolved_kind = match (target, kind) {
                (Some(TargetArg::Cluster), _) | (None, None) => Some(bridge::Kind::Cluster),
                (Some(TargetArg::Rust), None) => None,
                (_, Some(k)) => Some(match k {
                    KindArg::Napi => bridge::Kind::Napi,
                    KindArg::Wasm => bridge::Kind::Wasm,
                    KindArg::Cluster => bridge::Kind::Cluster,
                }),
            };
            let outcome = bridge::bridge(&bridge::Options {
                root: &root,
                unit: &unit,
                kind: resolved_kind,
                out,
                name,
                force,
                keep,
                lang: None,
                batch,
                as_json,
                allocator,
            })?;
            say!(
                "Created {} ({}) for {}",
                outcome.crate_dir.display(),
                outcome.kind.label(),
                outcome.exports.join(", ")
            );
            for file in &outcome.files {
                say!("  {file}");
            }
            for note in &outcome.notes {
                say!("- {note}");
            }
        }
        Cmd::Record {
            crate_dir,
            count,
            inputs,
            module,
            resolve_from,
            node_args,
            float_tolerance,
            ignore_key_order,
            no_ignore_key_order,
            from_tests,
            test_command,
            profile,
            device,
            pin_clock,
            no_pin_clock,
        } => {
            anyhow::ensure!(
                profile != Profile::Host || device.is_none(),
                "`--device` needs `--profile android`"
            );
            anyhow::ensure!(
                from_tests || test_command.is_empty(),
                "a command after `--` is the test suite for `--from-tests`; add the flag"
            );
            anyhow::ensure!(
                count > 0 || inputs.is_some() || from_tests,
                "`--count 0` records nothing: pass --count 1 or more, or give cases with --inputs or \
                 --from-tests"
            );
            let float_tolerance = float_tolerance
                .map(cluster_anything::tolerance::check)
                .transpose()?;
            let inputs = if from_tests {
                let c = cluster_anything::from_tests::capture(&crate_dir, &test_command)?;
                say!(
                    "Captured {} call(s) from the tests{}:",
                    c.per_function.values().sum::<usize>(),
                    if c.tests_passed {
                        ""
                    } else {
                        " (the test command failed; calls made before that are kept)"
                    }
                );
                for (name, n) in &c.per_function {
                    say!("  {name}: {n}");
                }
                for s in &c.skipped {
                    say!("  not captured: {s}");
                }
                Some(cluster_anything::from_tests::with_own_inputs(
                    &crate_dir,
                    inputs.as_deref(),
                    &c.inputs,
                )?)
            } else {
                inputs
            };
            if let Some(t) = float_tolerance {
                let mut manifest = bridge::Manifest::load(&crate_dir)?;
                manifest.float_tolerance = (t > 0.0).then_some(t);
                manifest.save(&crate_dir)?;
            }
            if ignore_key_order || no_ignore_key_order {
                let mut manifest = bridge::Manifest::load(&crate_dir)?;
                manifest.ignore_key_order = ignore_key_order;
                manifest.save(&crate_dir)?;
            }
            if (pin_clock || no_pin_clock)
                && let Some(helper) = cluster_anything::pin::set(&crate_dir, pin_clock)?
            {
                say!(
                    "Wrote {}: add `mod pinned;` to port.rs and call `pinned::now_ms()` and \
                     `pinned::random()` where the original reads the clock or draws a number",
                    helper.display()
                );
            }
            let opts = harness::RecordOptions {
                crate_dir: &crate_dir,
                count,
                inputs: inputs.as_deref(),
                module: module.as_deref(),
                resolve_from: resolve_from.as_deref(),
                node_args: &node_args,
            };
            let outcome = match profile {
                Profile::Host => harness::record(&opts)?,
                Profile::Android => harness::record_android(&opts, device.as_deref())?,
            };
            say!(
                "Recorded {} ({} threw) in {}",
                counted(outcome.cases, "case"),
                outcome.errors,
                outcome.path.display()
            );
            for (name, n) in &outcome.per_function {
                say!("  {name}: {n}");
            }
            if let Some(pin) = &outcome.pinned {
                say!(
                    "Clock pinned at {} ms (UTC), random numbers from seed {} ({})",
                    pin.now_ms,
                    pin.seed,
                    cluster_anything::pin::FILE
                );
            }
            if !outcome.regex_functions.is_empty() {
                say!(
                    "Regex traps (non-ASCII \\w, \\b and case folding) added for: {}",
                    outcome.regex_functions.join(", ")
                );
            }
            if !outcome.timed_out.is_empty() {
                say!(
                    "Left out {} input(s) the original ran too long on (over the per-case limit, \
                     RUST_ANYTHING_CASE_TIMEOUT seconds, 10 by default). The original does this \
                     itself, so the port need not match it there:",
                    outcome.timed_out.len()
                );
                for c in &outcome.timed_out {
                    say!("  {}({})", c["fn"].as_str().unwrap_or("?"), c["args"]);
                }
            }
            if let Some(line) = outcome
                .coverage
                .as_ref()
                .and_then(cluster_anything::recording::coverage_line)
            {
                say!("Coverage: {line}");
            }
        }
        Cmd::Refresh { crate_dir, batch } => {
            let r = if batch.is_empty() {
                bridge::refresh(&crate_dir)?
            } else {
                bridge::add_batches(&crate_dir, &batch)?
            };
            say!(
                "Regenerated {} for {}",
                r.files.join(", "),
                r.functions.join(", ")
            );
        }
        Cmd::Build {
            crate_dir,
            profile,
            abi,
            api,
            ndk,
            jni_libs,
        } => match profile {
            Profile::Host => {
                if !abi.is_empty() || api.is_some() || jni_libs.is_some() || ndk.is_some() {
                    anyhow::bail!(
                        "`--abi`, `--api`, `--ndk` and `--jni-libs` need `--profile android`"
                    );
                }
                say!("Built {}", harness::build(&crate_dir)?.display());
            }
            Profile::Android => {
                let report = harness::build_android(
                    &crate_dir,
                    &cluster_anything::android::Options {
                        abis: abi,
                        api: api.unwrap_or(cluster_anything::android::DEFAULT_API),
                        ndk,
                        out: jni_libs,
                    },
                )?;
                for library in &report.libraries {
                    say!(
                        "Built {} ({} JNI entry points checked, API {})",
                        library.path.display(),
                        library.entry_points,
                        report.api
                    );
                }
            }
        },
        Cmd::Diff {
            crate_dir,
            profile,
            device,
            jni_libs,
            module,
            ignore_key_order,
            float_tolerance,
            redact,
            json,
            node_args,
        } => {
            // A bad tolerance is refused before anything is read or run, as
            // `record` and `app record` do.
            if let Some(t) = float_tolerance {
                cluster_anything::tolerance::check(t)?;
            }
            // The same missing-folder hint the other commands give before they
            // read the manifest. Otherwise a missing crate reaches the harness
            // and reports "run record first", which cannot work yet.
            let manifest_path = cluster_anything::bridge::Manifest::manifest_file(&crate_dir);
            if !manifest_path.exists() {
                anyhow::bail!(
                    "reading {} (run `cluster-anything bridge` first)",
                    manifest_path.display()
                );
            }
            let opts = harness::DiffOptions {
                crate_dir: &crate_dir,
                module: module.as_deref(),
                ignore_key_order,
                node_args: &node_args,
                float_tolerance,
            };
            let mut d = match profile {
                Profile::Host => {
                    if device.is_some() || jni_libs.is_some() {
                        anyhow::bail!("`--device` and `--jni-libs` need `--profile android`");
                    }
                    harness::diff(&opts)?
                }
                Profile::Android => {
                    harness::diff_android(&opts, device.as_deref(), jni_libs.as_deref())?
                }
            };
            if redact {
                cluster_anything::mismatch::redact_diff(&mut d);
            }
            let stale = cluster_anything::bridge::Manifest::load(&crate_dir)
                .ok()
                .and_then(|m| cluster_anything::recording::stale(&crate_dir, &m));
            if json {
                say!("{}", serde_json::to_string_pretty(&d)?);
            } else {
                if let Some(why) = &stale {
                    say!("Stale recording: {why}");
                }
                if d.accepted > 0 {
                    say!(
                        "{}/{} cases match ({} by {})",
                        d.passed,
                        d.total,
                        d.accepted,
                        cluster_anything::recording::KNOWN_DIFFS
                    );
                } else {
                    say!("{}/{} cases match", d.passed, d.total);
                }
                if let Some(t) = d.trend.as_ref().filter(|t| t.stalled) {
                    let shown: Vec<String> = t.passed.iter().map(ToString::to_string).collect();
                    say!(
                        "Stalled: the last {} changes to port.rs gained no matching case ({} of {}). \
                         Stop and look at the remaining mismatches with a person, or keep these \
                         functions in the original for now.",
                        cluster_anything::recording::STALL_AFTER,
                        shown.join(", "),
                        t.total
                    );
                }
                for e in &d.stale_known {
                    say!(
                        "Known diff no longer happens, remove it from {}: {}({})",
                        cluster_anything::recording::KNOWN_DIFFS,
                        e["fn"].as_str().unwrap_or_default(),
                        e.get("args").unwrap_or(&e["case"])
                    );
                }
                if !d.missing.is_empty() {
                    say!("Missing exports: {}", d.missing.join(", "));
                }
                say_groups(&d.groups);
                for m in &d.mismatches {
                    if m.get("case").is_some() {
                        say!(
                            "- {} (case {})",
                            m["fn"].as_str().unwrap_or_default(),
                            m["case"].as_str().unwrap_or_default()
                        );
                    } else {
                        say!(
                            "- {}({}): expected {}, got {}",
                            m["fn"].as_str().unwrap_or_default(),
                            m["args"]
                                .as_array()
                                .map(|a| a
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join(", "))
                                .unwrap_or_default(),
                            m["expected"],
                            m["actual"]
                        );
                    }
                    if let Ok(at) =
                        serde_json::from_value::<cluster_anything::mismatch::At>(m["at"].clone())
                    {
                        say!("  {}", at.describe());
                    }
                }
            }
            if d.failed > 0 || stale.is_some() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Fuzz {
            crate_dir,
            cases,
            seed,
            time,
            keep,
            resolve_from,
            json,
            node_args,
        } => {
            // `--time 0` means "one round", so zero is a valid value here: the helper rejects it,
            // and a value `Duration` cannot hold is an error rather than a panic.
            let time = time
                .map(|t| {
                    anyhow::ensure!(
                        t.is_finite() && t >= 0.0,
                        "`--time` must be 0 or more seconds (0 runs one round), not {t}"
                    );
                    if t == 0.0 {
                        return Ok(std::time::Duration::ZERO);
                    }
                    cluster_anything::process::seconds(t).context("`--time` is too large")
                })
                .transpose()?;
            let f = cluster_anything::fuzz::fuzz(&cluster_anything::fuzz::FuzzOptions {
                crate_dir: &crate_dir,
                cases,
                seed,
                time,
                keep,
                resolve_from: resolve_from.as_deref(),
                node_args: &node_args,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&f)?);
            } else {
                say!("Seed {} (replay with --seed {})", f.seed, f.seed);
                say!(
                    "{}/{} fresh cases match ({} round{})",
                    f.passed,
                    f.cases,
                    f.rounds,
                    if f.rounds == 1 { "" } else { "s" }
                );
                if !f.missing.is_empty() {
                    say!("Missing exports: {}", f.missing.join(", "));
                }
                for m in &f.mismatches {
                    say!(
                        "- {}({}): expected {}, got {}",
                        m["fn"].as_str().unwrap_or_default(),
                        m["args"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", "))
                            .unwrap_or_default(),
                        m["expected"],
                        m["actual"]
                    );
                }
                if f.kept > 0 {
                    say!(
                        "Kept {} case(s) in {}: the next diff and gate check them",
                        f.kept,
                        f.recording.display()
                    );
                }
            }
            if f.failed > 0 {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Bench {
            crate_dir,
            min_ms,
            resolve_from,
            json,
            node_args,
        } => {
            let rows = harness::bench(&harness::BenchOptions {
                crate_dir: &crate_dir,
                min_ms,
                resolve_from: resolve_from.as_deref(),
                node_args: &node_args,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                say!(
                    "{:<24} {:>6} {:>12} {:>12} {:>12}",
                    "function",
                    "cases",
                    "orig ns/call",
                    "Rust ns/call",
                    "speedup"
                );
                for r in &rows {
                    let mark = if r.failing {
                        "  cases do not match"
                    } else {
                        ""
                    };
                    say!(
                        "{:<24} {:>6} {:>12.0} {:>12.0} {:>12}{mark}",
                        r.name,
                        r.cases,
                        r.original_ns,
                        r.rust_ns,
                        harness::speed_phrase(r.speedup)
                    );
                }
                let lang = bridge::Manifest::load(&crate_dir)
                    .map(|m| m.language)
                    .unwrap_or_default();
                let v = harness::verdict(&rows, lang);
                say!(
                    "\nTimed as callers call it, crossing included. Overall {} (geometric mean); {} of {} functions at least 1.1x faster.",
                    harness::speed_phrase(v.speedup),
                    v.faster.len(),
                    rows.len() - v.left_out.len()
                );
                if !v.left_out.is_empty() {
                    say!(
                        "Left out of the overall: {} (their recorded cases do not all match, so their time is the cost of failing, not of the work; run `diff`).",
                        v.left_out.join(", ")
                    );
                }
                say!("{}", v.advice);
            }
        }
        Cmd::Profile {
            root,
            json,
            lang,
            command,
        } => {
            let report = cluster_anything::profile::profile(&root, &command, lang)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                say!("{}", cluster_anything::profile::markdown(&report));
            }
        }
        Cmd::Go {
            path,
            root,
            agent,
            function,
            lang,
            count,
            rounds,
            json,
            command,
        } => {
            let root = path.or(root).unwrap_or_else(|| PathBuf::from("."));
            let outcome = cluster_anything::go::go(&cluster_anything::go::Options {
                root: &root,
                command: &command,
                lang,
                agent: agent.as_deref().filter(|a| !a.trim().is_empty()),
                function: function.as_deref(),
                count,
                rounds,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                for problem in &outcome.failed_checks {
                    say!("{problem}\n");
                }
                say!("{}", outcome.next);
            }
            use cluster_anything::go::Stage;
            return Ok(match outcome.stage {
                Stage::On | Stage::Passed | Stage::WaitingForPort => ExitCode::SUCCESS,
                Stage::Mismatch | Stage::GateFailed | Stage::Slower => ExitCode::FAILURE,
            });
        }
        Cmd::Enable {
            crate_dir,
            only,
            partial,
            force,
            json,
        } => {
            let diff_opts = harness::DiffOptions {
                crate_dir: &crate_dir,
                module: None,
                ignore_key_order: false,
                node_args: &[],
                float_tolerance: None,
            };
            let on = if partial || (!only.is_empty() && !force) {
                harness::build(&crate_dir)?;
                let (d, counts) = harness::diff_full_with_counts(&diff_opts)?;
                let manifest = bridge::Manifest::load(&crate_dir)?;
                let (selected, skipped) =
                    cluster_anything::enable::select_matching(&manifest, &d, &counts, &only)?;
                cluster_anything::enable::enable_only(&crate_dir, Some(&selected), &skipped)?
            } else if !only.is_empty() {
                cluster_anything::enable::enable_only(&crate_dir, Some(&only), &[])?
            } else {
                if !force {
                    harness::build(&crate_dir)?;
                    let d = harness::diff(&diff_opts)?;
                    if d.failed > 0 || !d.missing.is_empty() {
                        anyhow::bail!(
                            "{}/{} recorded cases match; switch it on once they all do (`rust-anything diff` shows them), or pass --partial / --only / --force",
                            d.passed,
                            d.total
                        );
                    }
                }
                cluster_anything::enable::enable(&crate_dir)?
            };
            if json {
                say!("{}", serde_json::to_string_pretty(&on)?);
            } else {
                say!(
                    "On: {} {} in Rust",
                    on.functions.join(", "),
                    if on.functions.len() == 1 {
                        "runs"
                    } else {
                        "run"
                    }
                );
                for f in &on.files {
                    say!("  {}", f.display());
                }
                for s in &on.skipped {
                    say!("- {s}");
                }
                say!(
                    "{}=original (or RUST_ANYTHING_MODE=old) runs the original for one run; `rust-anything disable {}` removes the block.",
                    on.switch,
                    crate_dir.display()
                );
            }
        }
        Cmd::Disable { crate_dir, json } => {
            let off = cluster_anything::enable::disable(&crate_dir)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&off)?);
            } else if off.files.is_empty() {
                say!("{} was not on; nothing changed", off.crate_name);
            } else {
                say!(
                    "Off: {} {} in the original again",
                    off.functions.join(", "),
                    if off.functions.len() == 1 {
                        "runs"
                    } else {
                        "run"
                    }
                );
                for f in &off.files {
                    say!("  {}", f.display());
                }
            }
        }
        Cmd::Report {
            crate_dir,
            out,
            min_ms,
            json,
            node_args,
            resolve_from,
        } => {
            let card = cluster_anything::card::report(&cluster_anything::card::Options {
                crate_dir: &crate_dir,
                out: out.as_deref(),
                min_ms,
                node_args: &node_args,
                resolve_from: resolve_from.as_deref(),
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&card)?);
            } else {
                say_raw!("{}", cluster_anything::card::markdown(&card));
                say!(
                    "\nWrote {} and {}",
                    card.markdown.display(),
                    card.svg.display()
                );
            }
        }
        Cmd::Clean {
            dry_run,
            force,
            json,
        } => {
            let c = cluster_anything::cache::clean(dry_run, force)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&c)?);
            } else if !c.exists {
                say!("nothing to remove: {} does not exist", c.dir.display());
            } else if c.removed {
                say!(
                    "Removed {} ({})",
                    c.dir.display(),
                    cluster_anything::cache::human(c.bytes)
                );
            } else if c.from_env && !force {
                say!(
                    "{} ({}) is CARGO_TARGET_DIR, which other cargo projects may share; pass --force to remove it",
                    c.dir.display(),
                    cluster_anything::cache::human(c.bytes)
                );
            } else if dry_run {
                say!(
                    "would remove {} ({})",
                    c.dir.display(),
                    cluster_anything::cache::human(c.bytes)
                );
            } else {
                say!(
                    "{} ({})",
                    c.dir.display(),
                    cluster_anything::cache::human(c.bytes)
                );
            }
        }
        Cmd::Shadow { crate_dir, out } => {
            let outcome = shadow::shadow(&crate_dir, out.as_deref())?;
            say!(
                "Wrote {} ({})",
                outcome.path.display(),
                outcome.exports.join(", ")
            );
            if outcome.path.extension().is_some_and(|e| e == "java") {
                say!(
                    "Call the <Class>Shadow classes in place of the originals; compile them with the originals and java/rust-anything. -Drust-anything.mode=old|shadow|new switches at runtime."
                );
            } else if outcome.path.extension().is_some_and(|e| e == "rb") {
                say!(
                    "Require it after the original files. RUST_ANYTHING_MODE=old|shadow|new switches at runtime."
                );
            } else if outcome.path.extension().is_some_and(|e| e == "go") {
                say!(
                    "Import it in place of the original package (require and replace both modules in go.mod). RUST_ANYTHING_MODE=old|shadow|new switches at runtime."
                );
            } else if outcome.path.extension().is_some_and(|e| e == "c") {
                say!(
                    "Compile the original with the -D flags in shadow/flags.txt, build the crate with --features shadow, and link all three."
                );
            } else {
                say!(
                    "Import it in place of the original. RUST_ANYTHING_MODE=old|shadow|new switches at runtime."
                );
            }
        }
        Cmd::Package {
            crate_dir,
            name,
            version,
            out,
            fallback,
            bin,
            original,
            dry_run,
            json,
        } => {
            let outcome = cluster_anything::package::package(&cluster_anything::package::Options {
                crate_dir: &crate_dir,
                name,
                version,
                out,
                dry_run,
                fallback,
                bin,
                original,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say!(
                    "{} {} {}@{} in {}:",
                    if outcome.dry_run {
                        "Would write"
                    } else {
                        "Wrote"
                    },
                    outcome.files.len(),
                    outcome.name,
                    outcome.version,
                    outcome.out.display()
                );
                for file in &outcome.files {
                    say!("  {file}");
                }
                for note in &outcome.notes {
                    say!("{note}");
                }
            }
        }
        Cmd::Gate {
            crate_dir,
            json,
            node_args,
        } => {
            let outcome = gate::gate(&crate_dir, &node_args)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                for check in &outcome.checks {
                    let mark = if check.passed { "pass" } else { "FAIL" };
                    let first = check.detail.lines().next().unwrap_or_default();
                    say!("{mark}  {:<10} {first}", check.name);
                    if !check.passed {
                        for line in check.detail.lines().skip(1) {
                            say!("            {line}");
                        }
                        if let Some(fix) = &check.fix {
                            say!("            fix: {fix}");
                        }
                    }
                }
                say!(
                    "{}",
                    if outcome.passed {
                        "Gate passed."
                    } else {
                        "Gate failed."
                    }
                );
            }
            if !outcome.passed {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::App { command } => return run_app(*command),
        Cmd::Mcp => mcp::serve()?,
        Cmd::Setup {
            agents,
            remove,
            dry_run,
            no_backup,
            json,
        } => {
            let home = cluster_anything::setup::home()?;
            let command = std::env::current_exe()
                .and_then(|p| p.canonical())
                .context("finding the rust-anything executable")?;
            let report = cluster_anything::setup::setup(&cluster_anything::setup::Options {
                home: &home,
                agents,
                command,
                remove,
                dry_run,
                backup: !no_backup,
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", cluster_anything::setup::text(&report));
            }
        }
        Cmd::Map {
            repo,
            crates,
            write,
            check,
            json,
        } => {
            let map = cluster_anything::port_map::map(&repo, &crates)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&map)?);
            } else if write {
                let path = map.root.join(cluster_anything::port_map::MAP_FILE);
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&path, cluster_anything::port_map::markdown(&map))?;
                say!("Wrote {}", path.display());
            } else {
                say_raw!("{}", cluster_anything::port_map::markdown(&map));
            }
            if check && map.changed() > 0 {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Doctor { json } => {
            let report = cluster_anything::doctor::run();
            if json {
                say!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                say_raw!("{}", cluster_anything::doctor::text(&report));
            }
            if !report.ok() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Rules { root, add, json } => {
            let outcome = cluster_anything::rules::add(&root, &add)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                for rule in &outcome.added {
                    say!("Added: {rule}");
                }
                for rule in &outcome.skipped {
                    say!("Already a rule: {rule}");
                }
                if add.is_empty() {
                    if outcome.rules.is_empty() {
                        say!(
                            "No port rules yet in {}. Add one with `rust-anything rules --add \"...\"`.",
                            outcome.file.display()
                        );
                    } else {
                        say!("{}:", outcome.file.display());
                        for rule in &outcome.rules {
                            say!("- {rule}");
                        }
                    }
                } else {
                    say!(
                        "{} has {}.",
                        outcome.file.display(),
                        counted(outcome.rules.len(), "rule")
                    );
                }
            }
        }
        Cmd::Modules { command } => return run_modules(command),
        Cmd::Convert {
            source,
            out,
            lang,
            llm_mode,
            ir_mode,
            std_dir,
            packages_dir,
            pure_static,
            strict_unsafe,
            dry_run,
            json,
        } => {
            return run_convert(
                source,
                out,
                lang,
                llm_mode,
                ir_mode,
                std_dir,
                packages_dir,
                pure_static,
                strict_unsafe,
                dry_run,
                json,
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_modules(command: ModulesCmd) -> Result<ExitCode> {
    use cluster_anything::modules::{
        ResolutionStatus, default_cl_bin, default_packages_dir, default_std_dir, scan_repo,
    };
    match command {
        ModulesCmd::Scan {
            root,
            lang,
            std_dir,
            packages_dir,
            json,
        } => {
            let sd = std_dir.unwrap_or_else(default_std_dir);
            let pd = packages_dir.unwrap_or_else(default_packages_dir);
            let report = scan_repo(&root, lang, &sd, &pd)?;
            if json {
                say!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                say!(
                    "Cluster Modules Scan ({}): {} std, {} packages, {} missing",
                    report.language.name(),
                    report.std_count,
                    report.package_count,
                    report.missing_count
                );
                for e in &report.entries {
                    let st = match e.status {
                        ResolutionStatus::Std => "std",
                        ResolutionStatus::Package => "pkg",
                        ResolutionStatus::Missing => "MISSING",
                    };
                    say!("  [{st:<7}] {:<24} -> {} ({})", e.raw_dep, e.target, e.domain);
                }
            }
        }
        ModulesCmd::Ensure {
            root,
            pkg,
            lang,
            std_dir,
            packages_dir,
            dry_run,
            commit,
            push,
            wire,
            llm_mode,
            json,
        } => {
            let sd = std_dir.unwrap_or_else(default_std_dir);
            let pd = packages_dir.unwrap_or_else(default_packages_dir);
            let cl_bin = default_cl_bin();
            let mut llm_cfg = cluster_anything::llm::LlmConfig::from_env();
            if let Some(m) = llm_mode.as_deref() {
                llm_cfg.provider = match m.to_ascii_lowercase().as_str() {
                    "mock" => cluster_anything::llm::LlmProvider::Mock,
                    "offline" => cluster_anything::llm::LlmProvider::Offline,
                    "openai" => cluster_anything::llm::LlmProvider::OpenAi,
                    "anthropic" => cluster_anything::llm::LlmProvider::Anthropic,
                    "gemini" => cluster_anything::llm::LlmProvider::Gemini,
                    _ => cluster_anything::llm::LlmProvider::LocalOpenAi,
                };
            }
            let scan = scan_repo(&root, lang, &sd, &pd)?;
            let specs: Vec<cluster_anything::modules::MissingTargetSpec> = if pkg.is_empty() {
                scan.entries
                    .into_iter()
                    .filter(|e| e.status == ResolutionStatus::Missing)
                    .map(|e| cluster_anything::modules::MissingTargetSpec {
                        raw_dep: e.raw_dep,
                        source_lang: scan.language,
                        required_symbols: e.required_symbols,
                        call_snippets: Vec::new(),
                    })
                    .collect()
            } else {
                pkg.into_iter()
                    .map(|p| cluster_anything::modules::MissingTargetSpec {
                        raw_dep: p,
                        source_lang: scan.language,
                        ..Default::default()
                    })
                    .collect()
            };
            let report = cluster_anything::modules::ensure_modules_with_ai(
                &specs,
                &pd,
                &cl_bin,
                &llm_cfg,
                wire.as_deref(),
                dry_run,
                commit || push,
                push,
            )?;
            if json {
                say!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                say!(
                    "Built {} missing Cluster module(s) in {} (registry updated: {})",
                    report.built.len(),
                    report.volume_dir.display(),
                    report.registry_updated
                );
                for b in &report.built {
                    say!(
                        "  + {} [{}] -> {} (checked: {}, test_passed: {})",
                        b.package_name,
                        b.domain,
                        b.dir.display(),
                        b.checked,
                        b.test_passed
                    );
                }
                for s in &report.skipped {
                    say!("  = skipped {s}");
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn run_convert(
    source_repo: PathBuf,
    out_dir: PathBuf,
    lang: Option<cluster_anything::lang::Lang>,
    llm_mode: Option<String>,
    ir_mode: Option<String>,
    std_dir: Option<PathBuf>,
    packages_dir: Option<PathBuf>,
    pure_static: bool,
    strict_unsafe: bool,
    dry_run: bool,
    json: bool,
) -> Result<ExitCode> {
    let mut llm_cfg = cluster_anything::llm::LlmConfig::from_env();
    if let Some(m) = llm_mode.as_deref() {
        llm_cfg.provider = match m.to_ascii_lowercase().as_str() {
            "mock" => cluster_anything::llm::LlmProvider::Mock,
            "offline" => cluster_anything::llm::LlmProvider::Offline,
            "openai" => cluster_anything::llm::LlmProvider::OpenAi,
            "anthropic" => cluster_anything::llm::LlmProvider::Anthropic,
            "gemini" => cluster_anything::llm::LlmProvider::Gemini,
            _ => cluster_anything::llm::LlmProvider::LocalOpenAi,
        };
    }
    let parsed_ir_mode = match ir_mode.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("cir") | Some("ast") => cluster_anything::convert::IrMode::Cir,
        Some("llvm") | Some("cl-il") | Some("ir") => cluster_anything::convert::IrMode::Llvm,
        _ => cluster_anything::convert::IrMode::Hybrid,
    };
    let opts = cluster_anything::convert::ConvertOptions {
        source_repo,
        out_dir,
        lang,
        std_dir: std_dir.unwrap_or_else(cluster_anything::modules::default_std_dir),
        packages_dir: packages_dir.unwrap_or_else(cluster_anything::modules::default_packages_dir),
        cl_bin: cluster_anything::modules::default_cl_bin(),
        llm_cfg,
        ir_mode: parsed_ir_mode,
        dry_run,
        verify: false,
        pure_static,
        strict_unsafe,
        max_repairs: 4,
    };
    let report = cluster_anything::convert::convert_repo(&opts)?;
    if json {
        say!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        say!(
            "Converted {} repo -> {} ({} modules, {} waves, check={}, build={})",
            report.language.name(),
            report.out_dir.display(),
            report.modules_converted.len(),
            report.waves_count,
            report.check_passed,
            report.build_passed
        );
        if let Some(bin) = &report.compiled_binary {
            say!("  binary: {}", bin.display());
        }
        if !report.synthesized_packages.is_empty() {
            say!(
                "  synthesized packages: {}",
                report.synthesized_packages.join(", ")
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_app(command: AppCmd) -> Result<ExitCode> {
    match command {
        AppCmd::Record {
            repo,
            inputs,
            normalize,
            name,
            no_traps,
            timeout,
            http,
            no_http,
            port,
            server_args,
            no_args,
            fresh,
            no_fresh,
            pace,
            ready_timeout,
            ready,
            float_tolerance,
            float_files,
            effects,
            effect_env,
            effect_response,
            db_reset,
            db_dump,
            json,
            run,
        } => {
            let effects = cluster_anything::effects::EffectsConfig::from_args_with_responses(
                &effects,
                &effect_env,
                &effect_response,
                &repo,
                db_reset.as_deref(),
                db_dump.as_deref(),
            )?;
            let outcome = app::record(&app::RecordOptions {
                repo: &repo,
                run: &run,
                inputs: inputs.as_deref(),
                normalize: &normalize,
                name: name.as_deref(),
                traps: !no_traps,
                timeout_secs: timeout,
                http: if http {
                    Some(true)
                } else if no_http {
                    Some(false)
                } else {
                    None
                },
                port,
                server_args: if no_args {
                    Some(&[])
                } else if server_args.is_empty() {
                    None
                } else {
                    Some(&server_args)
                },
                fresh: if no_fresh {
                    Some(&[])
                } else if fresh.is_empty() {
                    None
                } else {
                    Some(&fresh)
                },
                pace_ms: pace,
                float_tolerance,
                float_files: &float_files,
                effects,
                ready_secs: ready_timeout,
                ready_request: ready.as_deref(),
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
                return Ok(ExitCode::SUCCESS);
            }
            if outcome.traps_dropped > 0 {
                say!(
                    "Recorded {} in {} ({} from examples, {} from inputs, {} traps, {} dropped)",
                    counted(outcome.cases, "case"),
                    outcome.dir.display(),
                    outcome.examples,
                    outcome.inputs,
                    outcome.traps,
                    counted(outcome.traps_dropped, "trap")
                );
            } else {
                say!(
                    "Recorded {} in {} ({} from examples, {} from inputs, {} traps)",
                    counted(outcome.cases, "case"),
                    outcome.dir.display(),
                    outcome.examples,
                    outcome.inputs,
                    outcome.traps
                );
            }
            for (kind, what) in [
                (
                    app::NoiseKind::Lines,
                    "Lines (a different number of lines between two runs; now `...`, which matches anything: check these first)",
                ),
                (
                    app::NoiseKind::Order,
                    "Order (the same lines in another order between two runs; replay compares them in any order)",
                ),
                (
                    app::NoiseKind::Values,
                    "Values (parts of lines differed between two runs; now `[..]` wildcards)",
                ),
            ] {
                let hits: Vec<String> = outcome
                    .noise
                    .iter()
                    .filter(|n| n.kind == kind)
                    .map(|n| format!("{} ({})", n.case, n.field))
                    .collect();
                if !hits.is_empty() {
                    say!("Noise, {what}: {}", hits.join(", "));
                }
            }
            if !outcome.unstable.is_empty() {
                say!(
                    "Unstable (exit code or files differed between runs; check them): {}",
                    outcome.unstable.join(", ")
                );
            }
            if !outcome.timed_out.is_empty() {
                say!("Timed out, not recorded: {}", outcome.timed_out.join(", "));
            }
            if !outcome.stale.is_empty() {
                say!(
                    "Removed, recorded before but not now: {}",
                    outcome.stale.join(", ")
                );
            }
            if !outcome.kept.is_empty() {
                say!(
                    "Kept, not from a recording (written by hand, or recorded before rust-anything listed its cases; delete them if they no longer apply): {}",
                    outcome.kept.join(", ")
                );
            }
        }
        AppCmd::Replay {
            repo,
            build,
            timeout,
            port,
            case,
            redact,
            json,
        } => {
            let opts = app::ReplayOptions {
                repo: &repo,
                build: build.as_deref(),
                timeout_secs: timeout,
                port,
                case: case.as_deref(),
            };
            let outcome = if redact {
                app::replay_redacted(&opts)?
            } else {
                app::replay(&opts)?
            };
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say_replay(&outcome);
            }
            if !outcome.failures.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        AppCmd::Shadow {
            repo,
            build,
            listen,
            upstream,
            requests,
            timeout,
            keep,
            json,
        } => {
            let progress = |event: app_shadow::Event| match event {
                app_shadow::Event::Listening(addr) if !json => {
                    say!(
                        "Shadowing on http://{addr}: answers come from the original, `{build}` is compared"
                    );
                }
                app_shadow::Event::Mismatch(f) if !json => {
                    let places: Vec<String> = f
                        .problems
                        .iter()
                        .map(|p| {
                            p.at.as_ref()
                                .map_or_else(|| p.field.clone(), |at| at.label())
                        })
                        .collect();
                    say!("- {}: {}", f.case, places.join(", "));
                }
                _ => {}
            };
            let outcome = app_shadow::shadow(&app_shadow::ShadowOptions {
                repo: &repo,
                build: &build,
                listen,
                upstream: upstream.as_deref(),
                requests,
                timeout_secs: timeout,
                keep,
                progress: Some(&progress),
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say!("{}/{} requests matched", outcome.matched, outcome.requests);
                say_groups(&outcome.groups);
                if !outcome.mismatches.is_empty() {
                    say!("Log: {}", outcome.log.display());
                }
                if let Some(inputs) = outcome
                    .inputs
                    .as_ref()
                    .filter(|_| !outcome.mismatches.is_empty())
                {
                    say!(
                        "Kept: {} (`rust-anything app record --inputs {}` makes them cases)",
                        inputs.display(),
                        inputs.display()
                    );
                }
            }
            if !outcome.mismatches.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        AppCmd::FrontDoor {
            repo,
            no_check,
            library,
            json,
        } => {
            let outcome = front_door::front_door(&front_door::FrontDoorOptions {
                repo: &repo,
                library,
                check: !no_check,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say!(
                    "Created {} ({} `{}`), {}",
                    outcome.dir.display(),
                    if outcome.api.is_empty() {
                        "binary"
                    } else {
                        "crate"
                    },
                    outcome.binary,
                    if !outcome.api.is_empty() {
                        format!(
                            "a library; public API: {}",
                            outcome
                                .api
                                .iter()
                                .map(|a| format!(
                                    "{} ({})",
                                    a.unit,
                                    counted(a.exports.len(), "export")
                                ))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    } else if !outcome.routes.is_empty() {
                        format!("requests recorded: {}", outcome.routes.join(", "))
                    } else if outcome.commands.is_empty() {
                        "commands: none (one root command)".to_string()
                    } else {
                        format!("commands: {}", outcome.commands.join(", "))
                    }
                );
                for file in &outcome.files {
                    say!("  {file}");
                }
                if let Some(replay) = &outcome.replay {
                    say_replay(replay);
                }
                if !outcome.api.is_empty() {
                    say!(
                        "Every export is still only in the original. After a unit's crate (from `bridge`) passes gate: rust-anything app wire {} <unit crate>",
                        repo.display()
                    );
                } else if outcome.routes.is_empty() {
                    say!(
                        "Every command runs the original. After a unit passes gate: rust-anything app wire {} <unit> --command <name>",
                        repo.display()
                    );
                } else {
                    say!(
                        "Every request goes to the original. After a unit passes gate: rust-anything app wire {} <unit> --route 'GET /path/{{param}}'",
                        repo.display()
                    );
                }
            }
            if outcome
                .replay
                .as_ref()
                .is_some_and(|r| !r.failures.is_empty())
            {
                return Ok(ExitCode::FAILURE);
            }
        }
        AppCmd::Wire {
            repo,
            unit,
            commands,
            routes,
            skip_gate,
            no_check,
            json,
        } => {
            let outcome = front_door::wire(&front_door::WireOptions {
                repo: &repo,
                unit: &unit,
                commands: &commands,
                routes: &routes,
                skip_gate,
                check: !no_check,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say!(
                    "Wired {} ({}) to {}; {}=original sends it back to the original",
                    outcome.unit,
                    outcome.crate_dir.display(),
                    if outcome.shadow.is_some() {
                        "the public API".to_string()
                    } else if outcome.routes.is_empty() {
                        outcome.commands.join(", ")
                    } else {
                        outcome.routes.join(", ")
                    },
                    outcome.switch
                );
                if let Some(shadow) = &outcome.shadow {
                    say!(
                        "The original package imports {} in place of the unit until the lift.",
                        shadow.display()
                    );
                    if shadow.extension().is_some_and(|e| e == "c") {
                        say!(
                            "C switches at build time: compile without the -D flags in shadow/flags.txt to send it back."
                        );
                    }
                }
                if outcome.glue_pending {
                    say!(
                        "Write the glue in {}, then run this again.",
                        outcome.glue.display()
                    );
                }
                if let Some(replay) = &outcome.replay {
                    say_replay(replay);
                }
            }
            if outcome
                .replay
                .as_ref()
                .is_some_and(|r| !r.failures.is_empty())
            {
                return Ok(ExitCode::FAILURE);
            }
        }
        AppCmd::Lift { repo, json } => {
            let outcome = lift::lift(&lift::LiftOptions { repo: &repo })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                for item in &outcome.checklist {
                    let mark = match item.mark {
                        lift::Mark::Pass => "pass",
                        lift::Mark::Warn => "warn",
                        lift::Mark::Fail => "FAIL",
                        lift::Mark::Skip => "skip",
                    };
                    let mut lines = item.detail.lines();
                    say!(
                        "{mark}  {:<24} {}",
                        item.name,
                        lines.next().unwrap_or_default()
                    );
                    if item.mark == lift::Mark::Fail {
                        for line in lines {
                            say!("      {line}");
                        }
                    }
                }
                if outcome.lifted {
                    say!(
                        "Lifted: {} is a pure Rust app ({}). Removed {} generated files; the original is untouched.",
                        repo.join(front_door::APP_DIR).display(),
                        outcome
                            .binary
                            .as_ref()
                            .map(|b| b.display().to_string())
                            .unwrap_or_default(),
                        outcome.removed.len()
                    );
                } else {
                    say!("Not lifted:");
                    for b in &outcome.blockers {
                        say!("- {b}");
                    }
                    if let Some(stage) = &outcome.stage {
                        say!("The lifted copy is in {} for a look.", stage.display());
                    }
                }
            }
            if !outcome.lifted {
                return Ok(ExitCode::FAILURE);
            }
        }
        AppCmd::Drift {
            repo,
            build,
            timeout,
            json,
        } => {
            let outcome = drift::drift(&drift::DriftOptions {
                repo: &repo,
                build: build.as_deref(),
                timeout_secs: timeout,
            })?;
            if json {
                say!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                say!(
                    "{} cases; build: {}",
                    outcome.cases,
                    outcome
                        .build
                        .as_ref()
                        .map(|b| b.join(" "))
                        .unwrap_or_else(|| "none".to_string())
                );
                for (title, list) in [
                    ("Changed upstream", &outcome.changed),
                    ("Port failures", &outcome.failing),
                ] {
                    if !list.is_empty() {
                        say!("{title}:");
                        for d in list {
                            say!("- {}: {} ({})", d.case, d.fields.join(", "), d.verdict);
                        }
                    }
                }
                if !outcome.new.is_empty() {
                    say!("New examples, not recorded:");
                    for n in &outcome.new {
                        say!("- {n}");
                    }
                }
                if !outcome.drifted {
                    say!("No drift.");
                }
                say!("Report: {}", outcome.report.display());
            }
            if outcome.drifted {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A path argument made absolute: the tools run compilers and cargo from scratch folders, where
/// a relative crate path points nowhere.
fn absolute(arg: &str) -> Result<PathBuf, String> {
    std::path::absolute(arg).map_err(|e| e.to_string())
}
