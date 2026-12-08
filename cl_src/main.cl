// cluster-anything Track 2: Pure Cluster (.cl) self-hosted CLI (zero Rust/Cargo dependency)

import "common"
import "analyze"
import "modules"
import "bridge"
import "runner"

fn ca_print_help():
    put "cluster-anything 0.5.0-cl (Self-hosted Track 2 in pure Cluster .cl)"
    put ""
    put "USAGE:"
    put "  cluster-anything <COMMAND> [OPTIONS]"
    put ""
    put "COMMANDS:"
    put "  analyze [root] [--json] [-o out]           Scan repository & rank units"
    put "  convert [src] --out [dir] [--lang L]       Convert repo to compiled pure Cluster project"
    put "  modules <scan|ensure> [root] [--pkg <p>]   Resolve std/ & synthesize missing .cl modules"
    put "  bridge <root> <unit> [--target cluster]    Scaffold pure .cl port + ABI + C header"
    put "  build [dir]                                Check & build shared library via `cl build --shared`"
    put "  record [dir] [--inputs file]               Record test cases into cases.jsonl"
    put "  diff [dir] [--json]                        Verify port against recorded cases"
    put "  gate [dir] [--json]                        Check definition-of-done criteria"
    put "  map [repo] [--write] [--json]              Generate PORT_MAP.md"
    put "  doctor [--json]                            Check toolchain health"
    put "  version | help                             Show version or help"

fn main():
    argc := sys_argc()
    if argc < 1:
        ca_print_help()
        sys_exit(0)
    cmd := sys_arg(0)
    args := vector[string]()
    ai := 1
    while ai < argc:
        list_push(args, sys_arg(ai))
        ai = ai + 1

    if cmd == "-h" or cmd == "--help" or cmd == "help":
        ca_print_help()
        sys_exit(0)
    if cmd == "-v" or cmd == "--version" or cmd == "version":
        put "cluster-anything 0.5.0-cl (pure .cl self-hosted)"
        sys_exit(0)
    if cmd == "analyze":
        sys_exit(cmd_ca_analyze(args))
    if cmd == "convert":
        sys_exit(cmd_ca_convert(args))
    if cmd == "modules":
        sys_exit(cmd_ca_modules(args))
    if cmd == "bridge":
        sys_exit(cmd_ca_bridge(args))
    if cmd == "build":
        sys_exit(cmd_ca_build(args))
    if cmd == "record":
        sys_exit(cmd_ca_record(args))
    if cmd == "diff":
        sys_exit(cmd_ca_diff(args))
    if cmd == "gate":
        sys_exit(cmd_ca_gate(args))
    if cmd == "map":
        sys_exit(cmd_ca_map(args))
    if cmd == "doctor":
        sys_exit(cmd_ca_doctor(args))

    put "cluster-anything: unknown command '" + cmd + "' (try --help)"
    sys_exit(2)
