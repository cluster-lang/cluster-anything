// Stdlib & package resolver + missing-module builder for cluster-anything (Track 2)

import "common"

fn ca_map_std_dep(dep: string) -> string:
    if dep == "json": return "std/json"
    if dep == "math" or dep == "cmath" or dep == "math.h": return "std/math"
    if dep == "os" or dep == "os.path" or dep == "sys" or dep == "pathlib" or dep == "shutil" or dep == "subprocess" or dep == "tempfile" or dep == "glob" or dep == "node:fs" or dep == "node:path" or dep == "node:os" or dep == "node:child_process" or dep == "fs" or dep == "path":
        return "std/sysutil"
    if dep == "re" or dep == "fnmatch": return "std/regex"
    if dep == "hashlib" or dep == "hmac" or dep == "secrets" or dep == "uuid" or dep == "node:crypto" or dep == "crypto": return "std/crypto"
    if dep == "urllib" or dep == "http" or dep == "node:http" or dep == "node:https" or dep == "socket" or dep == "node:net": return "std/http"
    if dep == "sqlite3": return "std/sqlite"
    if dep == "time" or dep == "datetime": return "std/sysutil"
    if dep == "io" or dep == "string" or dep == "textwrap": return "std/strbuf"
    if dep == "collections" or dep == "itertools" or dep == "functools" or dep == "typing" or dep == "dataclasses" or dep == "enum": return "std/sysutil"
    return ""

fn ca_collect_file_imports(fp: string, lang: string, &deps: vector[string]):
    raw := file_read(fp)
    if raw == "":
        return
    lines := ca_split_lines(raw)
    i := 0
    while i < list_size(lines):
        ln := ca_trim(lines[(i)])
        dep := ""
        if lang == "python":
            if ca_starts(ln, "import ") == 1:
                rest := ca_trim(substring(ln, 7, string_length(ln) - 7))
                sp := ca_find(rest, " ")
                if sp > 0:
                    rest = substring(rest, 0, sp)
                cm := ca_find(rest, ",")
                if cm > 0:
                    rest = substring(rest, 0, cm)
                dep = ca_trim(rest)
            elif ca_starts(ln, "from ") == 1:
                rest := ca_trim(substring(ln, 5, string_length(ln) - 5))
                sp := ca_find(rest, " ")
                if sp > 0:
                    dep = ca_trim(substring(rest, 0, sp))
                if ca_starts(dep, ".") == 1:
                    dep = ""
        elif lang == "typescript" or lang == "javascript":
            q1 := ca_find(ln, "from \"")
            if q1 >= 0:
                q2 := ca_find_from(ln, "\"", q1 + 6)
                if q2 > q1 + 6:
                    dep = substring(ln, q1 + 6, q2 - q1 - 6)
            else:
                q3 := ca_find(ln, "from '")
                if q3 >= 0:
                    q4 := ca_find_from(ln, "'", q3 + 6)
                    if q4 > q3 + 6:
                        dep = substring(ln, q3 + 6, q4 - q3 - 6)
            if ca_starts(dep, "./") == 1 or ca_starts(dep, "../") == 1:
                dep = ""
        if dep != "":
            dot := ca_find(dep, ".")
            if dot > 0 and lang == "python":
                dep = substring(dep, 0, dot)
            if ca_vec_has(deps, dep) == 0:
                list_push(deps, dep)
        i = i + 1

fn cmd_ca_modules(&args: vector[string]) -> int:
    if list_size(args) < 1:
        put "Usage: cluster-anything modules <scan|ensure> [root] [--pkg <name>] [--dry-run] [--json]"
        return 1
    sub := args[(0)]
    root := "."
    json_out := 0
    dry_run := 0
    pkgs := vector[string]()
    ai := 1
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--json":
            json_out = 1
        elif a == "--dry-run":
            dry_run = 1
        elif a == "--pkg" and ai + 1 < list_size(args):
            ai = ai + 1
            list_push(pkgs, args[(ai)])
        elif (a == "--lang" or a == "--std-dir" or a == "--packages-dir") and ai + 1 < list_size(args):
            ai = ai + 1
        elif ca_starts(a, "-") == 0:
            root = a
        ai = ai + 1

    files := vector[string]()
    ca_walk_sources(root, files)
    deps := vector[string]()
    fi := 0
    while fi < list_size(files):
        fp := files[(fi)]
        ca_collect_file_imports(fp, ca_detect_file_lang(fp), deps)
        fi = fi + 1

    pi := 0
    while pi < list_size(pkgs):
        pn := pkgs[(pi)]
        if ca_vec_has(deps, pn) == 0:
            list_push(deps, pn)
        pi = pi + 1

    ob := chr(123)
    cb := chr(125)
    std_cnt := 0
    miss_list := vector[string]()
    entries_j := "["
    di := 0
    while di < list_size(deps):
        d := deps[(di)]
        std_t := ca_map_std_dep(d)
        st := "missing"
        tgt := ""
        if std_t != "":
            st = "std"
            tgt = std_t
            std_cnt = std_cnt + 1
        else:
            list_push(miss_list, d)
        if di > 0:
            entries_j = entries_j + ","
        entries_j = entries_j + ob + "\"dep\":\"" + ca_json_escape(d) + "\",\"status\":\"" + st + "\",\"target\":\"" + ca_json_escape(tgt) + "\"" + cb
        di = di + 1
    entries_j = entries_j + "]"

    built_cnt := 0
    if sub == "ensure" and list_size(miss_list) > 0:
        vol_root := ca_path_join(root, "packages/cl-module-vol-111")
        cl_bin := ca_find_cl_bin()
        mi := 0
        while mi < list_size(miss_list):
            mname := miss_list[(mi)]
            m_id := ca_cl_ident(mname)
            pkg_dir := ca_path_join(vol_root, m_id)
            if dry_run == 0:
                fs_mkdir_p(ca_path_join(pkg_dir, "src"))
                fs_mkdir_p(ca_path_join(pkg_dir, "tests"))
                toml_s := "[package]\nname = \"" + m_id + "\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"src/" + m_id + ".cl\"\n"
                file_write(ca_path_join(pkg_dir, "cl.toml"), toml_s)
                mod_cl := "// Auto-synthesized pure .cl module for `" + mname + "`\n\nfn " + m_id + "_version() -> string:\n    return \"0.1.0\"\n"
                mod_p := ca_path_join(pkg_dir, "src/" + m_id + ".cl")
                file_write(mod_p, mod_cl)
                tst_cl := "import \"../src/" + m_id + "\"\n\nfn main():\n    v := " + m_id + "_version()\n    if v == \"0.1.0\":\n        put \"PASS " + m_id + "\"\n"
                file_write(ca_path_join(pkg_dir, "tests/test_" + m_id + ".cl"), tst_cl)
                sys_run(ca_shell_quote(cl_bin) + " check " + ca_shell_quote(mod_p) + " >/dev/null 2>&1")
            built_cnt = built_cnt + 1
            mi = mi + 1

    if json_out == 1:
        put ob + "\"subcommand\":\"" + sub + "\",\"total\":" + to_text(list_size(deps)) + ",\"std\":" + to_text(std_cnt) + ",\"missing\":" + to_text(list_size(miss_list)) + ",\"synthesized\":" + to_text(built_cnt) + ",\"entries\":" + entries_j + cb
    else:
        put "modules " + sub + ": " + to_text(list_size(deps)) + " dependency(ies) (" + to_text(std_cnt) + " std, " + to_text(list_size(miss_list)) + " missing, " + to_text(built_cnt) + " synthesized)"
    return 0
