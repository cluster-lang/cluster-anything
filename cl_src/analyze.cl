// Analyzer for pure-Cluster cluster-anything (Track 2)

import "common"

fn ca_extract_py_fn(ln: string) -> string:
    // `def name(a, b: int) -> int:`
    t := ca_trim(ln)
    if ca_starts(t, "def ") == 0:
        return ""
    rest := ca_trim(substring(t, 4, string_length(t) - 4))
    lp := ca_find(rest, "(")
    if lp <= 0:
        return ""
    nm := ca_trim(substring(rest, 0, lp))
    if ca_starts(nm, "_") == 1:
        return ""
    return rest

fn ca_extract_ts_fn(ln: string) -> string:
    t := ca_trim(ln)
    if ca_starts(t, "export function ") == 1:
        return ca_trim(substring(t, 16, string_length(t) - 16))
    if ca_starts(t, "export async function ") == 1:
        return ca_trim(substring(t, 22, string_length(t) - 22))
    if ca_starts(t, "function ") == 1:
        return ca_trim(substring(t, 9, string_length(t) - 9))
    return ""

fn ca_extract_go_fn(ln: string) -> string:
    t := ca_trim(ln)
    if ca_starts(t, "func ") == 1:
        rest := ca_trim(substring(t, 5, string_length(t) - 5))
        if ca_starts(rest, "(") == 0 and string_length(rest) > 0:
            b0 := byte_at(rest, 0)
            if b0 >= 65 and b0 <= 90:
                return rest
    return ""

fn ca_extract_file_exports(fp: string, lang: string, &fn_sigs: vector[string]):
    raw := file_read(fp)
    if raw == "":
        return
    lines := ca_split_lines(raw)
    i := 0
    while i < list_size(lines):
        ln := lines[(i)]
        sig := ""
        if lang == "python":
            sig = ca_extract_py_fn(ln)
        elif lang == "typescript" or lang == "javascript":
            sig = ca_extract_ts_fn(ln)
        elif lang == "go":
            sig = ca_extract_go_fn(ln)
        if sig != "":
            list_push(fn_sigs, sig)
        i = i + 1

fn cmd_ca_analyze(&args: vector[string]) -> int:
    root := "."
    json_out := 0
    out_file := ""
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if a == "--json":
            json_out = 1
        elif (a == "-o" or a == "--out") and ai + 1 < list_size(args):
            ai = ai + 1
            out_file = args[(ai)]
        elif a == "--lang" and ai + 1 < list_size(args):
            ai = ai + 1
        elif a == "--whole-app":
            ai = ai
        elif ca_starts(a, "-") == 0:
            root = a
        ai = ai + 1

    if file_exists(root) == 0:
        put "cluster-anything analyze: error: path not found: " + root
        return 1

    files := vector[string]()
    ca_walk_sources(root, files)

    ob := chr(123)
    cb := chr(125)
    total_loc := 0
    total_exports := 0
    units_json := "["
    md := "# cluster-anything analyze report (pure .cl Track 2)\n\nRoot: `" + root + "`\n\n| Unit | Language | LOC | Exports | Readiness | Status |\n|---|---|---:|---:|---:|---|\n"

    fi := 0
    while fi < list_size(files):
        fp := files[(fi)]
        lang := ca_detect_file_lang(fp)
        raw := file_read(fp)
        lines := ca_split_lines(raw)
        loc := list_size(lines)
        total_loc = total_loc + loc
        sigs := vector[string]()
        ca_extract_file_exports(fp, lang, sigs)
        ex_cnt := list_size(sigs)
        total_exports = total_exports + ex_cnt
        score := 90
        status := "ready"
        if ex_cnt == 0:
            score = 40
            status = "keep"
        md = md + "| `" + fp + "` | " + lang + " | " + to_text(loc) + " | " + to_text(ex_cnt) + " | " + to_text(score) + "% | " + status + " |\n"
        if fi > 0:
            units_json = units_json + ","
        units_json = units_json + ob + "\"unit\":\"" + ca_json_escape(fp) + "\",\"language\":\"" + lang + "\",\"loc\":" + to_text(loc) + ",\"exports\":" + to_text(ex_cnt) + ",\"readiness\":" + to_text(score) + ",\"status\":\"" + status + "\"" + cb
        fi = fi + 1
    units_json = units_json + "]"

    result := md
    if json_out == 1:
        result = ob + "\"schema\":\"cluster-anything/analyze@2-cl\",\"root\":\"" + ca_json_escape(root) + "\",\"files\":" + to_text(list_size(files)) + ",\"loc\":" + to_text(total_loc) + ",\"exports\":" + to_text(total_exports) + ",\"units\":" + units_json + cb + "\n"

    if out_file != "":
        file_write(out_file, result)
        put "Wrote analysis report to " + out_file
    else:
        put result
    return 0
