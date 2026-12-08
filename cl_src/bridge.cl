// Bridge & port scaffolder for pure-Cluster cluster-anything (Track 2)

import "common"
import "analyze"

fn ca_map_param_type(raw_p: string) -> string:
    t := ca_trim(raw_p)
    if ca_find(t, "float") >= 0 or ca_find(t, "double") >= 0 or ca_find(t, "number") >= 0:
        return "float"
    if ca_find(t, "bool") >= 0:
        return "bool"
    if ca_find(t, "str") >= 0 or ca_find(t, "string") >= 0:
        return "string"
    return "int"

fn ca_default_ret_expr(ret_ty: string) -> string:
    if ret_ty == "float": return "0.0"
    if ret_ty == "bool": return "false"
    if ret_ty == "string": return "\"PORT_UNIMPLEMENTED\""
    return "0"

fn cmd_ca_bridge(&args: vector[string]) -> int:
    root := ""
    unit := ""
    out_dir := ""
    pkg_name := ""
    ai := 0
    while ai < list_size(args):
        a := args[(ai)]
        if (a == "-o" or a == "--out") and ai + 1 < list_size(args):
            ai = ai + 1
            out_dir = args[(ai)]
        elif a == "--name" and ai + 1 < list_size(args):
            ai = ai + 1
            pkg_name = args[(ai)]
        elif (a == "--target" or a == "--kind" or a == "--allocator") and ai + 1 < list_size(args):
            ai = ai + 1
        elif ca_starts(a, "-") == 0:
            if root == "":
                root = a
            elif unit == "":
                unit = a
        ai = ai + 1

    if root == "" or unit == "":
        put "Usage: cluster-anything bridge <root> <unit> [--target cluster] [--out <dir>] [--name <name>]"
        return 1

    unit_path := unit
    if file_exists(unit_path) == 0:
        unit_path = ca_path_join(root, unit)
    if file_exists(unit_path) == 0:
        put "cluster-anything bridge: error: unit not found: " + unit
        return 1

    lang := ca_detect_file_lang(unit_path)
    if lang == "":
        lang = "python"
    stem := ca_cl_ident(ca_path_stem(unit_path))
    if pkg_name == "":
        pkg_name = stem
    lib_name := ca_cl_ident(pkg_name)
    if out_dir == "":
        out_dir = ca_path_join(root, "cl_ports/" + lib_name)

    fs_mkdir_p(ca_path_join(out_dir, "src"))
    fs_mkdir_p(ca_path_join(out_dir, "include"))
    fs_mkdir_p(ca_path_join(out_dir, "build"))

    sigs := vector[string]()
    ca_extract_file_exports(unit_path, lang, sigs)

    ob := chr(123)
    cb := chr(125)
    toml_s := "[package]\nname = \"" + lib_name + "\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"src/port.cl\"\nabi_entry = \"src/abi.cl\"\n\n[dependencies]\n"
    file_write(ca_path_join(out_dir, "cl.toml"), toml_s)

    port_cl := "// Pure Cluster (.cl) port for `" + unit + "` (" + lang + ")\n\n"
    abi_cl := "// Pure Cluster C-ABI bridge for `" + unit + "`\n\nimport \"port\"\n\nexport \"C\" fn cluster_anything_abi_version() -> int:\n    return 1\n\n"
    hdr_s := "#ifndef CLUSTER_ANYTHING_PORT_H\n#define CLUSTER_ANYTHING_PORT_H\n#include <stdint.h>\n#ifdef __cplusplus\nextern \"C\" " + ob + "\n#endif\n\nint64_t cluster_anything_abi_version(void);\n"

    fn_names := vector[string]()
    si := 0
    while si < list_size(sigs):
        raw_sig := sigs[(si)]
        lp := ca_find(raw_sig, "(")
        rp := ca_find_from(raw_sig, ")", lp)
        if lp > 0 and rp >= lp:
            fn_raw := ca_trim(substring(raw_sig, 0, lp))
            fn_cl := ca_cl_ident(fn_raw)
            list_push(fn_names, fn_cl)
            p_inner := ca_trim(substring(raw_sig, lp + 1, rp - lp - 1))
            ret_part := ""
            if rp + 1 < string_length(raw_sig):
                after_rp := ca_trim(substring(raw_sig, rp + 1, string_length(raw_sig) - rp - 1))
                ar_idx := ca_find(after_rp, "->")
                if ar_idx >= 0:
                    ret_part = ca_trim(substring(after_rp, ar_idx + 2, string_length(after_rp) - ar_idx - 2))
            ret_ty := "int"
            if ret_part != "":
                ret_ty = ca_map_param_type(ret_part)
            params_cl := ""
            call_args := ""
            params_c := ""
            if p_inner != "":
                plist := ca_split_char(p_inner, ",")
                pi := 0
                while pi < list_size(plist):
                    p_it := ca_trim(plist[(pi)])
                    if p_it != "" and p_it != "self" and p_it != "cls":
                        col := ca_find(p_it, ":")
                        pnm := ca_cl_ident(p_it)
                        pty := "int"
                        if col > 0:
                            pnm = ca_cl_ident(ca_trim(substring(p_it, 0, col)))
                            pty = ca_map_param_type(ca_trim(substring(p_it, col + 1, string_length(p_it) - col - 1)))
                        if params_cl != "":
                            params_cl = params_cl + ", "
                            call_args = call_args + ", "
                            params_c = params_c + ", "
                        params_cl = params_cl + pnm + ": " + pty
                        call_args = call_args + pnm
                        cty := "int64_t"
                        if pty == "float": cty = "double"
                        elif pty == "string": cty = "const char*"
                        params_c = params_c + cty + " " + pnm
                    pi = pi + 1
            if params_c == "":
                params_c = "void"
            port_cl = port_cl + "fn " + fn_cl + "(" + params_cl + ") -> " + ret_ty + ":\n    // PORT_UNIMPLEMENTED\n    return " + ca_default_ret_expr(ret_ty) + "\n\n"
            abi_cl = abi_cl + "export \"C\" fn ca_wrap_" + fn_cl + "(" + params_cl + ") -> " + ret_ty + ":\n    return " + fn_cl + "(" + call_args + ")\n\n"
            cret := "int64_t"
            if ret_ty == "float": cret = "double"
            elif ret_ty == "string": cret = "const char*"
            hdr_s = hdr_s + cret + " ca_wrap_" + fn_cl + "(" + params_c + ");\n"
        si = si + 1

    hdr_s = hdr_s + "\n#ifdef __cplusplus\n" + cb + "\n#endif\n#endif\n"
    file_write(ca_path_join(out_dir, "src/port.cl"), port_cl)
    file_write(ca_path_join(out_dir, "src/abi.cl"), abi_cl)
    file_write(ca_path_join(out_dir, "include/" + lib_name + ".h"), hdr_s)

    exp_json := "["
    fi2 := 0
    while fi2 < list_size(fn_names):
        if fi2 > 0:
            exp_json = exp_json + ","
        exp_json = exp_json + "\"" + ca_json_escape(fn_names[(fi2)]) + "\""
        fi2 = fi2 + 1
    exp_json = exp_json + "]"
    man_json := ob + "\n  \"schema\": \"cluster-anything/manifest@2-cl\",\n  \"unit\": \"" + ca_json_escape(unit) + "\",\n  \"language\": \"" + lang + "\",\n  \"lib_name\": \"" + lib_name + "\",\n  \"exports\": " + exp_json + "\n" + cb + "\n"
    file_write(ca_path_join(out_dir, "cluster-anything.json"), man_json)

    put "Bridged `" + unit + "` -> " + out_dir + " (" + to_text(list_size(fn_names)) + " export(s), target: cluster .cl)"
    return 0
