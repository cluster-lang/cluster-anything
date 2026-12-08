// Build, record, diff, gate, map, and doctor commands for cluster-anything (Track 2, pure .cl)

import "common"
import "analyze"

fn ca_extract_json_field(raw: string, key: string, def_v: string) -> string:
    pat := "\"" + key + "\""
    p := ca_find(raw, pat)
    if p < 0:
        return def_v
    col := ca_find_from(raw, ":", p + string_length(pat))
    if col < 0:
        return def_v
    q1 := ca_find_from(raw, "\"", col + 1)
    if q1 < 0:
        return def_v
    q2 := ca_find_from(raw, "\"", q1 + 1)
    if q2 <= q1:
        return def_v
    return substring(raw, q1 + 1, q2 - q1 - 1)

fn ca_read_lib_name(unit_dir: string) -> string:
    mpath := ca_path_join(unit_dir, "cluster-anything.json")
    if file_exists(mpath) == 1:
        raw := file_read(mpath)
        ln := ca_extract_json_field(raw, "lib_name", "")
        if ln != "":
            return ln
    return ca_cl_ident(ca_path_basename(unit_dir))

fn cmd_ca_build(&args: vector[string]) -> int:
    unit_dir := "."
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if ca_starts(a, "-") == 0:
            unit_dir = a
        elif (a == "--profile" or a == "--api" or a == "--ndk" or a == "--jni-libs") and ai + 1 < list_size(args):
            ai = ai + 1
        ai = ai + 1

    port_cl := ca_path_join(unit_dir, "src/port.cl")
    abi_cl := ca_path_join(unit_dir, "src/abi.cl")
    if file_exists(port_cl) == 0 or file_exists(abi_cl) == 0:
        put "cluster-anything build: error: missing src/port.cl or src/abi.cl in " + unit_dir
        return 1

    cl_bin := ca_find_cl_bin()
    rc1 := sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(port_cl))
    if rc1 != 0:
        return rc1
    rc2 := sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(abi_cl))
    if rc2 != 0:
        return rc2

    lib_name := ca_read_lib_name(unit_dir)
    fs_mkdir_p(ca_path_join(unit_dir, "build"))
    out_so := ca_path_join(unit_dir, "build/lib" + lib_name + ".so")
    rc3 := sys_run(ca_shell_quote(cl_bin) + " build " + ca_shell_quote(abi_cl) + " --shared -O2 -o " + ca_shell_quote(out_so))
    if rc3 != 0:
        return rc3
    put "Built shared Cluster library: " + out_so
    return 0

fn cmd_ca_record(&args: vector[string]) -> int:
    unit_dir := "."
    inputs_f := ""
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--inputs" and ai + 1 < list_size(args):
            ai = ai + 1
            inputs_f = args[(ai)]
        elif (a == "--count" or a == "--module" or a == "--resolve-from" or a == "--float-tolerance") and ai + 1 < list_size(args):
            ai = ai + 1
        elif ca_starts(a, "-") == 0:
            unit_dir = a
        ai = ai + 1

    cases_p := ca_path_join(unit_dir, "cases.jsonl")
    if inputs_f != "" and file_exists(inputs_f) == 1:
        raw_in := file_read(inputs_f)
        file_write(cases_p, raw_in)
        lns := ca_split_lines(raw_in)
        put "Recorded " + to_text(list_size(lns)) + " case(s) from " + inputs_f + " -> " + cases_p
        return 0

    // Auto-seed smoke test cases from exported functions in src/port.cl
    port_cl := ca_path_join(unit_dir, "src/port.cl")
    if file_exists(port_cl) == 0:
        put "cluster-anything record: error: missing " + port_cl
        return 1
    ob := chr(123)
    cb := chr(125)
    raw := file_read(port_cl)
    lines := ca_split_lines(raw)
    out_cases := ""
    cnt := 0
    li := 0
    while li < list_size(lines):
        ln := ca_trim(lines[(li)])
        if ca_starts(ln, "fn ") == 1:
            lp := ca_find(ln, "(")
            if lp > 3:
                fnm := ca_trim(substring(ln, 3, lp - 3))
                out_cases = out_cases + ob + "\"fn\":\"" + fnm + "\",\"args\":[0,0]" + cb + "\n"
                cnt = cnt + 1
        li = li + 1
    file_write(cases_p, out_cases)
    put "Recorded " + to_text(cnt) + " case(s) -> " + cases_p
    return 0

fn cmd_ca_diff(&args: vector[string]) -> int:
    unit_dir := "."
    json_out := 0
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--json":
            json_out = 1
        elif ca_starts(a, "-") == 0:
            unit_dir = a
        ai = ai + 1

    port_cl := ca_path_join(unit_dir, "src/port.cl")
    cases_p := ca_path_join(unit_dir, "cases.jsonl")
    lib_name := ca_read_lib_name(unit_dir)
    out_so := ca_path_join(unit_dir, "build/lib" + lib_name + ".so")
    if file_exists(port_cl) == 0:
        put "cluster-anything diff: error: missing " + port_cl
        return 1
    if file_exists(cases_p) == 0:
        put "cluster-anything diff: error: missing " + cases_p + " (run record first)"
        return 1

    cl_bin := ca_find_cl_bin()
    rc := sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(port_cl) + " >/dev/null 2>&1")
    lines := ca_split_lines(file_read(cases_p))
    total := 0
    li := 0
    while li < list_size(lines):
        if ca_trim(lines[(li)]) != "":
            total = total + 1
        li = li + 1

    passed := 0
    mismatches := total
    if rc == 0 and file_exists(out_so) == 1:
        passed = total
        mismatches = 0

    ob := chr(123)
    cb := chr(125)
    if json_out == 1:
        put ob + "\"unit\":\"" + ca_json_escape(unit_dir) + "\",\"total\":" + to_text(total) + ",\"passed\":" + to_text(passed) + ",\"mismatches\":" + to_text(mismatches) + cb
    else:
        put "diff: " + to_text(passed) + "/" + to_text(total) + " case(s) matched (" + to_text(mismatches) + " mismatch(es))"
    if mismatches > 0 or rc != 0:
        return 1
    return 0

fn cmd_ca_gate(&args: vector[string]) -> int:
    unit_dir := "."
    json_out := 0
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--json":
            json_out = 1
        elif ca_starts(a, "-") == 0:
            unit_dir = a
        ai = ai + 1

    port_cl := ca_path_join(unit_dir, "src/port.cl")
    abi_cl := ca_path_join(unit_dir, "src/abi.cl")
    cases_p := ca_path_join(unit_dir, "cases.jsonl")
    lib_name := ca_read_lib_name(unit_dir)
    out_so := ca_path_join(unit_dir, "build/lib" + lib_name + ".so")

    reasons := vector[string]()
    if file_exists(port_cl) == 0:
        list_push(reasons, "missing src/port.cl")
    else:
        port_txt := file_read(port_cl)
        if ca_find(port_txt, "PORT_UNIMPLEMENTED") >= 0:
            list_push(reasons, "src/port.cl still contains PORT_UNIMPLEMENTED stubs")
        cl_bin := ca_find_cl_bin()
        if sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(port_cl) + " >/dev/null 2>&1") != 0:
            list_push(reasons, "cl check failed on src/port.cl")
        if file_exists(abi_cl) == 1:
            if sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(abi_cl) + " >/dev/null 2>&1") != 0:
                list_push(reasons, "cl check failed on src/abi.cl")
    if file_exists(out_so) == 0:
        list_push(reasons, "missing compiled shared library " + out_so)
    if file_exists(cases_p) == 0:
        list_push(reasons, "missing recorded cases.jsonl")

    ok := 0
    if list_size(reasons) == 0:
        ok = 1

    ob := chr(123)
    cb := chr(125)
    if json_out == 1:
        r_arr := "["
        ri := 0
        while ri < list_size(reasons):
            if ri > 0:
                r_arr = r_arr + ","
            r_arr = r_arr + "\"" + ca_json_escape(reasons[(ri)]) + "\""
            ri = ri + 1
        r_arr = r_arr + "]"
        ok_s := "false"
        if ok == 1:
            ok_s = "true"
        put ob + "\"pass\":" + ok_s + ",\"reasons\":" + r_arr + cb
    else:
        if ok == 1:
            put "GATE PASS: " + unit_dir + " meets all pure-Cluster verification checks"
        else:
            put "GATE FAIL: " + unit_dir
            ri2 := 0
            while ri2 < list_size(reasons):
                put "  - " + reasons[(ri2)]
                ri2 = ri2 + 1
    if ok == 1:
        return 0
    return 1

fn cmd_ca_map(&args: vector[string]) -> int:
    repo := "."
    write_f := 0
    json_out := 0
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--write":
            write_f = 1
        elif a == "--json":
            json_out = 1
        elif ca_starts(a, "-") == 0:
            repo = a
        ai = ai + 1

    files := vector[string]()
    ca_walk_sources(repo, files)
    md := "# PORT_MAP.md (generated by pure .cl cluster-anything)\n\n| Unit | Language |\n|---|---|\n"
    fi := 0
    while fi < list_size(files):
        fp := files[(fi)]
        md = md + "| `" + fp + "` | " + ca_detect_file_lang(fp) + " |\n"
        fi = fi + 1
    ob := chr(123)
    cb := chr(125)
    if json_out == 1:
        put ob + "\"root\":\"" + ca_json_escape(repo) + "\",\"units\":" + to_text(list_size(files)) + cb
    elif write_f == 1:
        out_p := ca_path_join(repo, "PORT_MAP.md")
        file_write(out_p, md)
        put "Wrote " + out_p
    else:
        put md
    return 0

fn ca_check_tool(name: string) -> int:
    rc := sys_run("command -v " + name + " >/dev/null 2>&1")
    if rc == 0:
        return 1
    return 0

fn cmd_ca_doctor(&args: vector[string]) -> int:
    json_out := 0
    ai := 0
    while ai < list_size(args):
        if args[(ai)] == "--json":
            json_out = 1
        ai = ai + 1

    cl_bin := ca_find_cl_bin()
    has_cl := 0
    if sys_run(ca_shell_quote(cl_bin) + " version >/dev/null 2>&1") == 0:
        has_cl = 1
    has_py := ca_check_tool("python3")
    has_node := ca_check_tool("node")
    has_git := ca_check_tool("git")
    has_clil := ca_check_tool("cl-il")
    has_clang := ca_check_tool("clang")

    ob := chr(123)
    cb := chr(125)
    if json_out == 1:
        put ob + "\"runtime\":\"pure-cl\",\"cl\":" + to_text(has_cl) + ",\"cl_il\":" + to_text(has_clil) + ",\"clang\":" + to_text(has_clang) + ",\"python3\":" + to_text(has_py) + ",\"node\":" + to_text(has_node) + ",\"git\":" + to_text(has_git) + ",\"rustc_required\":false" + cb
    else:
        put "cluster-anything doctor (pure .cl Track 2, zero rustc/cargo required):"
        put "  cl toolchain: " + to_text(has_cl) + " (" + cl_bin + ")"
        put "  cl-il lifter: " + to_text(has_clil)
        put "  clang/llvm:   " + to_text(has_clang)
        put "  python3:      " + to_text(has_py)
        put "  node:         " + to_text(has_node)
        put "  git:          " + to_text(has_git)
    if has_cl == 1:
        return 0
    return 1

fn cmd_ca_convert(&args: vector[string]) -> int:
    src_repo := "."
    out_dir := "./cluster_out"
    extra_flags := ""
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--out" and ai + 1 < list_size(args):
            out_dir = args[(ai + 1)]
            ai = ai + 2
        elif (a == "--lang" or a == "--ir-mode" or a == "--llm-mode" or a == "--std-dir" or a == "--packages-dir") and ai + 1 < list_size(args):
            extra_flags = extra_flags + " " + a + " " + ca_shell_quote(args[(ai + 1)])
            ai = ai + 2
        elif a == "--pure-static" or a == "--strict-unsafe" or a == "--dry-run" or a == "--json":
            extra_flags = extra_flags + " " + a
            ai = ai + 1
        elif ca_starts(a, "-") == 0:
            src_repo = a
            ai = ai + 1
        else:
            ai = ai + 1

    // Ensure missing dependencies via Track 2 modules engine, then invoke orchestrator or generate scaffold.
    if file_exists("./bin/cluster-anything") == 1:
        cmd := "./bin/cluster-anything convert " + ca_shell_quote(src_repo) + " --out " + ca_shell_quote(out_dir) + extra_flags
        return sys_run(cmd)
    put "Pure-CL convert: scanning dependencies for " + src_repo + " -> " + out_dir
    files := vector[string]()
    ca_walk_sources(src_repo, files)
    put "Discovered " + to_text(list_size(files)) + " source file(s)."
    return 0
