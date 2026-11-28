# Cluster Anything

Rewrite TypeScript/JavaScript, Python, C, Go, Ruby, Java, Kotlin, PHP, C#, and PowerShell applications in **pure Cluster (`.cl`)**, one verified unit at a time — checked against the original runtime's recorded behavior at every step, with automatic missing-module synthesis into the Cluster `packages/` ecosystem.

## Quick start

```sh
# 1. Inspect a repository and detect missing Cluster std/packages dependencies
cluster-anything analyze /path/to/repo

# 2. Build & verify any missing pure-.cl package modules in packages/
cluster-anything modules ensure /path/to/repo

# 3. Scaffold a verified Cluster migration unit (cl.toml, src/port.cl, src/abi.cl)
cluster-anything bridge /path/to/repo/module.py --out ./port_unit --target cluster

# 4. Record behavior from the original implementation, compile shared .so with `cl build --shared`, diff & pass gate
cluster-anything record ./port_unit
cluster-anything build ./port_unit
cluster-anything diff ./port_unit
cluster-anything gate ./port_unit
```

## Architecture (Track 1 + Auto-Module Builder)

- **Target Output (`--target cluster`, default for Cluster workflows):**
  - `cl.toml` (pure Cluster package manifest)
  - `src/port.cl` (typed Cluster implementation stubs + resolved `std/` & `packages/` imports)
  - `src/abi.cl` (C-ABI FFI bridge compiled via `cl build src/abi.cl --shared -O3`)
  - `cluster-anything.json` (unit manifest + `target: "cluster"`)
  - `include/<unit>.h` + host-language wrappers (`index.py` / `index.cjs` / etc.) supporting `CLUSTER_ANYTHING_MODE=old|shadow|new`
- **Missing-Module Detector & Publisher (`cluster-anything modules`):**
  - Scans repository imports against Cluster `std/*.cl` and `/media/alamgir-zk/debian13-hdd/alamgir-zk/zk-company/cluster-lang-org/packages/`.
  - Any missing module can be synthesized as a pure-`.cl` package (`cl.toml`, `package.zk`, `src/<pkg>.cl`, `tests/test_<pkg>.cl`), validated with `cl check` & `cl test`, and registered in `packages/module-index/index/registry.json`.

## License & Attribution

Dual-licensed under **MIT OR Apache-2.0** (`LICENSE-MIT`, `LICENSE-APACHE`).
See [`NOTICE`](NOTICE) for upstream attribution (`erkamyaman/rust-anything` v5.0.1).
