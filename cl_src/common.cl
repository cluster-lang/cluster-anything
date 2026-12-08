// Shared utilities for self-hosted cluster-anything (Track 2, pure .cl)

fn ca_find_from(s: string, sub: string, start: int) -> int:
    ls := string_length(s)
    lsub := string_length(sub)
    if lsub == 0:
        return start
    if start < 0 or start + lsub > ls:
        return -1
    i := start
    limit := ls - lsub
    first_c := char_at(sub, 0)
    while i <= limit:
        if char_at(s, i) == first_c:
            if substring(s, i, lsub) == sub:
                return i
        i = i + 1
    return -1

fn ca_find(s: string, sub: string) -> int:
    return ca_find_from(s, sub, 0)

fn ca_starts(s: string, pfx: string) -> int:
    lp := string_length(pfx)
    if lp > string_length(s):
        return 0
    if substring(s, 0, lp) == pfx:
        return 1
    return 0

fn ca_ends(s: string, sfx: string) -> int:
    ls := string_length(s)
    lx := string_length(sfx)
    if lx > ls:
        return 0
    if substring(s, ls - lx, lx) == sfx:
        return 1
    return 0

fn ca_trim(s: string) -> string:
    ls := string_length(s)
    a := 0
    while a < ls:
        c := char_at(s, a)
        if c != " " and c != "\t" and c != "\r" and c != "\n":
            break
        a = a + 1
    b := ls
    while b > a:
        c2 := char_at(s, b - 1)
        if c2 != " " and c2 != "\t" and c2 != "\r" and c2 != "\n":
            break
        b = b - 1
    if b <= a:
        return ""
    return substring(s, a, b - a)

fn ca_replace_all(s: string, old_s: string, new_s: string) -> string:
    lold := string_length(old_s)
    if lold == 0:
        return s
    res := ""
    pos := 0
    ls := string_length(s)
    while pos < ls:
        idx := ca_find_from(s, old_s, pos)
        if idx < 0:
            res = res + substring(s, pos, ls - pos)
            break
        if idx > pos:
            res = res + substring(s, pos, idx - pos)
        res = res + new_s
        pos = idx + lold
    return res

fn ca_split_lines(s: string) -> vector[string]:
    res := vector[string]()
    ls := string_length(s)
    start := 0
    i := 0
    while i < ls:
        if char_at(s, i) == "\n":
            ln := ""
            if i > start:
                ln = substring(s, start, i - start)
            if ca_ends(ln, "\r") == 1:
                ln = substring(ln, 0, string_length(ln) - 1)
            list_push(res, ln)
            start = i + 1
        i = i + 1
    if start < ls:
        ln2 := substring(s, start, ls - start)
        if ca_ends(ln2, "\r") == 1:
            ln2 = substring(ln2, 0, string_length(ln2) - 1)
        list_push(res, ln2)
    return res

fn ca_split_char(s: string, sep: string) -> vector[string]:
    res := vector[string]()
    ls := string_length(s)
    start := 0
    i := 0
    while i < ls:
        if char_at(s, i) == sep:
            part := ""
            if i > start:
                part = substring(s, start, i - start)
            list_push(res, part)
            start = i + 1
        i = i + 1
    if start <= ls:
        part2 := ""
        if ls > start:
            part2 = substring(s, start, ls - start)
        list_push(res, part2)
    return res

fn ca_vec_has(&v: vector[string], item: string) -> int:
    i := 0
    n := list_size(v)
    while i < n:
        if v[(i)] == item:
            return 1
        i = i + 1
    return 0

fn ca_path_join(a: string, b: string) -> string:
    if a == "" or a == ".":
        return b
    if ca_ends(a, "/") == 1:
        return a + b
    return a + "/" + b

fn ca_rfind_char(s: string, ch: string) -> int:
    i := string_length(s) - 1
    while i >= 0:
        if char_at(s, i) == ch:
            return i
        i = i - 1
    return -1

fn ca_path_basename(p: string) -> string:
    idx := ca_rfind_char(p, "/")
    if idx < 0:
        return p
    return substring(p, idx + 1, string_length(p) - idx - 1)

fn ca_path_stem(p: string) -> string:
    bn := ca_path_basename(p)
    dot := ca_rfind_char(bn, ".")
    if dot <= 0:
        return bn
    return substring(bn, 0, dot)

fn ca_json_escape(s: string) -> string:
    r := ca_replace_all(s, "\\", "\\\\")
    r = ca_replace_all(r, "\"", "\\\"")
    r = ca_replace_all(r, "\n", "\\n")
    r = ca_replace_all(r, "\r", "")
    r = ca_replace_all(r, "\t", "\\t")
    return r

fn ca_shell_quote(s: string) -> string:
    return "'" + ca_replace_all(s, "'", "'\"'\"'") + "'"

fn ca_is_id_ch(ch: string) -> int:
    ok := "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_"
    if ca_find(ok, ch) >= 0:
        return 1
    return 0

fn ca_cl_ident(raw: string) -> string:
    clean := ""
    i := 0
    n := string_length(raw)
    while i < n:
        c := char_at(raw, i)
        if ca_is_id_ch(c) == 1:
            clean = clean + c
        else:
            clean = clean + "_"
        i = i + 1
    while ca_starts(clean, "_") == 1 and string_length(clean) > 1:
        clean = substring(clean, 1, string_length(clean) - 1)
    if clean == "" or clean == "_":
        return "arg"
    b0 := byte_at(clean, 0)
    if b0 >= 48 and b0 <= 57:
        clean = "p_" + clean
    if clean == "fn" or clean == "let" or clean == "if" or clean == "else" or clean == "elif" or clean == "while" or clean == "for" or clean == "in" or clean == "return" or clean == "import" or clean == "model" or clean == "enum" or clean == "match" or clean == "break" or clean == "continue" or clean == "true" or clean == "false" or clean == "and" or clean == "or" or clean == "not" or clean == "self" or clean == "ptr" or clean == "int" or clean == "float" or clean == "string" or clean == "bool":
        return "v_" + clean
    return clean

fn ca_is_ignored_dir(name: string) -> int:
    if name == "." or name == ".." or name == ".git" or name == "node_modules" or name == "target" or name == "__pycache__" or name == ".venv" or name == "venv" or name == "build" or name == "dist" or name == "cl-binary" or name == "cl_ports" or name == "rust":
        return 1
    return 0

fn ca_detect_file_lang(fp: string) -> string:
    if ca_ends(fp, ".py") == 1: return "python"
    if ca_ends(fp, ".ts") == 1 or ca_ends(fp, ".tsx") == 1: return "typescript"
    if ca_ends(fp, ".js") == 1 or ca_ends(fp, ".mjs") == 1 or ca_ends(fp, ".cjs") == 1: return "javascript"
    if ca_ends(fp, ".c") == 1 or ca_ends(fp, ".h") == 1: return "c"
    if ca_ends(fp, ".cpp") == 1 or ca_ends(fp, ".cc") == 1 or ca_ends(fp, ".cxx") == 1 or ca_ends(fp, ".hpp") == 1 or ca_ends(fp, ".hh") == 1 or ca_ends(fp, ".hxx") == 1: return "cpp"
    if ca_ends(fp, ".go") == 1: return "go"
    if ca_ends(fp, ".rb") == 1: return "ruby"
    if ca_ends(fp, ".rs") == 1: return "rust"
    return ""

fn ca_walk_sources(dir: string, &out: vector[string]):
    if fs_is_dir(dir) == 0:
        if file_exists(dir) == 1 and ca_detect_file_lang(dir) != "":
            list_push(out, dir)
        return
    ents := fs_list_dir(dir)
    i := 0
    while i < list_size(ents):
        e := ents[(i)]
        if ca_is_ignored_dir(e) == 0:
            fp := ca_path_join(dir, e)
            if fs_is_dir(fp) == 1:
                ca_walk_sources(fp, out)
            elif ca_detect_file_lang(e) != "":
                list_push(out, fp)
        i = i + 1

fn ca_find_cl_bin() -> string:
    if file_exists("./bin/cl") == 1: return "./bin/cl"
    if file_exists("/media/alamgir-zk/debian13-hdd/alamgir-zk/Cluster-Family/cluster-lang/bin/cl") == 1:
        return "/media/alamgir-zk/debian13-hdd/alamgir-zk/Cluster-Family/cluster-lang/bin/cl"
    return "cl"
