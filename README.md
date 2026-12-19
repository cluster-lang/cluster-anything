# Cluster Anything (`v2.0` — Hybrid CIR Transpiler & AI Missing-Module Engine)

Convert **Python, C, C++, Rust, TypeScript/JavaScript, Go, Ruby, Java, Kotlin, PHP, C#, and PowerShell** applications into **pure, memory-safe Cluster (`.cl`)** — one verified unit at a time **or** as a whole repository via `cluster-anything convert` through our **Universal Shared High-Level Migration IR (`CIR`)**.

## Quick Start

```sh
# 1. Convert an entire repository (Python, C, C++, or Rust) via Shared High-Level CIR
#    Automatically resolves std/, AI-synthesizes missing packages, wires cl.toml, builds & repairs!
cluster-anything convert /path/to/legacy-repo --out ./cluster_app
# Or invoke directly from `cl`:
cl convert /path/to/legacy-repo --out ./cluster_app

# 2. Inspect a repository and detect missing std/ & packages/ symbols
cluster-anything modules scan /path/to/repo

# 3. Synthesize, test (`cl check` + `cl run`), register in packages/, and wire directly into a project
cluster-anything modules ensure /path/to/repo --wire ./cluster_app

# 4. Incremental FFI-verified migration loop (bridge -> record -> build -> diff -> gate)
cluster-anything analyze /path/to/repo
cluster-anything bridge /path/to/repo/module.py --out ./port_unit --target cluster
cluster-anything record ./port_unit
cluster-anything build ./port_unit
cluster-anything diff ./port_unit
cluster-anything gate ./port_unit
```

## Architecture (`15-Part Hybrid CIR + AI Architecture`)

- **Shared High-Level Migration IR ([src/cir.rs](src/cir.rs)) & Unified Emitter ([src/emit_cl.rs](src/emit_cl.rs)):**
  - Deep language frontends ([src/lang/](src/lang/), [src/transpile/](src/transpile/)) extract call sites and lower Python, C, C++, and Rust ASTs wave-by-wave into **one canonical High-Level IR (`CIR`)** (`model`, `enum`, `contract`, `impl`, `fn`, typed statements/expressions, ownership `&`/`&mut`), then emit idiomatic `.cl` + `cl.toml` via one shared backend.
- **Symbol-Level Missing-Module Detector & AI Synthesizer ([src/modules.rs](src/modules.rs), [src/llm.rs](src/llm.rs)):**
  - Scans imports + called APIs against Cluster `std/*.cl` and `packages/module-index/index/registry.json`.
  - When a module or symbol is missing, invokes the configured AI model (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, local OpenAI-compatible `CLUSTER_ANYTHING_LLM_URL`, or `--llm-mode mock|offline`), synthesizes `src/<mod>.cl` + `tests/test_<mod>.cl`, iterates with `cl check` & `cl run` repair up to pass, registers in `packages/cl-module-vol-111`, and wires directly into `src/vendor/` + `cl.toml`.
- **Self-Hosted Track 2 Binary ([cl_src/](cl_src/)):**
  - `bin/cluster-anything-cl` provides a standalone pure-`.cl` CLI (`analyze`, `convert`, `modules`, `bridge`, `build`, `record`, `diff`, `gate`, `map`, `doctor`) compiled with `cl`.
- **MCP Server (`cluster-anything mcp`):**
  - Exposes JSON-RPC 2.0 tools including `modules_scan`, `modules_ensure`, `convert_repo`, `repair_cl_build`, `analyze`, `bridge`, `record`, `diff`, and `gate`.

## License & Attribution

Dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).  
See [NOTICE](NOTICE) for upstream attribution (`erkamyaman/rust-anything` v5.0.1).

