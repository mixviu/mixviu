// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>
//! The names other languages give to what Mix has, for `mix what` and
//! `mix apropos`: `list_dir` is `ls` here, `trim_end` is `rtrim`.

/// Other name → the Mix builtins or keywords to show, the closest first.
/// Keys are spelled as [`plain`] leaves them: small letters and digits only.
/// A name that differs from Mix's only in case or in `_` (`readFile`,
/// `startswith`) needs no entry.
const OTHER_NAMES: &[(&str, &[&str])] = &[
    // Files and folders
    ("listdir", &["ls", "glob"]),
    ("listfiles", &["ls", "glob"]),
    ("readdir", &["ls", "glob"]),
    ("scandir", &["ls", "glob"]),
    ("fileexists", &["exists", "is_file"]),
    ("pathexists", &["exists"]),
    ("rm", &["remove"]),
    ("unlink", &["remove"]),
    ("deletefile", &["remove"]),
    ("removefile", &["remove"]),
    ("rmdir", &["remove_dir"]),
    ("rmtree", &["remove_dir"]),
    ("makedir", &["mkdir"]),
    ("makedirs", &["mkdir"]),
    ("createdir", &["mkdir"]),
    ("mv", &["rename"]),
    ("move", &["rename"]),
    ("movefile", &["rename"]),
    ("cp", &["copy", "copy_tree"]),
    ("copyfile", &["copy"]),
    ("getcwd", &["cwd"]),
    ("pwd", &["cwd"]),
    ("currentdir", &["cwd"]),
    ("filegetcontents", &["read_file"]),
    ("readfilesync", &["read_file"]),
    ("readtext", &["read_file"]),
    ("slurp", &["read_file"]),
    ("fileputcontents", &["write_file"]),
    ("writefilesync", &["write_file"]),
    ("writetext", &["write_file"]),
    ("joinpath", &["path_join"]),
    ("splitext", &["extname", "path_parts"]),
    ("filesize", &["stat"]),
    // Text
    ("trimend", &["rtrim"]),
    ("trimright", &["rtrim"]),
    ("rstrip", &["rtrim"]),
    ("chomp", &["rtrim"]),
    ("trimstart", &["ltrim"]),
    ("trimleft", &["ltrim"]),
    ("lstrip", &["ltrim"]),
    ("tolower", &["lower"]),
    ("tolowercase", &["lower"]),
    ("lowercase", &["lower"]),
    ("strtolower", &["lower"]),
    ("toupper", &["upper"]),
    ("touppercase", &["upper"]),
    ("uppercase", &["upper"]),
    ("strtoupper", &["upper"]),
    ("hasprefix", &["starts_with"]),
    ("hassuffix", &["ends_with"]),
    ("substring", &["substr"]),
    ("padstart", &["lpad"]),
    ("padleft", &["lpad"]),
    ("rjust", &["lpad"]),
    ("padend", &["rpad"]),
    ("padright", &["rpad"]),
    ("ljust", &["rpad"]),
    ("gsub", &["re_replace", "replace"]),
    ("resub", &["re_replace"]),
    ("pregreplace", &["re_replace"]),
    ("pregmatch", &["re_match"]),
    ("replaceall", &["replace", "re_replace"]),
    ("strlen", &["len"]),
    ("charcodeat", &["ord"]),
    ("codepointat", &["ord"]),
    ("fromcharcode", &["chr"]),
    ("explode", &["split"]),
    ("implode", &["join"]),
    ("parseint", &["to_number"]),
    ("parsefloat", &["to_number"]),
    ("atoi", &["to_number"]),
    ("int", &["to_number", "trunc"]),
    ("float", &["to_number"]),
    ("str", &["to_string"]),
    ("typeof", &["type"]),
    // Lists and maps
    ("append", &["push", "concat"]),
    ("unshift", &["concat"]),
    ("prepend", &["concat"]),
    ("includes", &["contains"]),
    ("containskey", &["has_key"]),
    ("hasownproperty", &["has_key"]),
    ("sorted", &["sort", "sort_by"]),
    ("reversed", &["reverse"]),
    ("uniq", &["unique"]),
    ("dedup", &["unique"]),
    ("distinct", &["unique"]),
    ("fold", &["reduce"]),
    ("foldl", &["reduce"]),
    ("some", &["any"]),
    ("every", &["all"]),
    ("objectassign", &["merge"]),
    // Numbers
    ("ceiling", &["ceil"]),
    ("rand", &["random"]),
    ("randint", &["random"]),
    // Programs and the system
    ("system", &["run", "run_argv"]),
    ("popen", &["run_argv", "run_stream"]),
    ("subprocess", &["run_argv"]),
    ("shellexec", &["run", "run_argv"]),
    ("getenv", &["env"]),
    ("environ", &["env"]),
    ("setenv", &["export"]),
    ("putenv", &["export"]),
    ("argv", &["args"]),
    ("getpid", &["pid"]),
    ("getuid", &["uid"]),
    ("usleep", &["sleep"]),
    // Input and output
    ("println", &["print"]),
    ("echo", &["print"]),
    ("puts", &["print"]),
    ("consolelog", &["print"]),
    ("input", &["readline"]),
    ("gets", &["readline"]),
    // Time
    ("now", &["time", "now_iso"]),
    ("timestamp", &["time", "now_iso"]),
    ("strftime", &["date_format"]),
    ("formatdate", &["date_format"]),
    ("strptime", &["date_parse"]),
    ("strtotime", &["date_parse"]),
    ("parsedate", &["date_parse"]),
    // Data and the web
    ("jsondecode", &["json_parse"]),
    ("jsonloads", &["json_parse"]),
    ("parsejson", &["json_parse"]),
    ("fromjson", &["json_parse"]),
    ("jsondumps", &["json_encode"]),
    ("jsonstringify", &["json_encode"]),
    ("stringify", &["json_encode"]),
    ("tojson", &["json_encode"]),
    ("btoa", &["base64_encode"]),
    ("b64encode", &["base64_encode"]),
    ("atob", &["base64_decode"]),
    ("b64decode", &["base64_decode"]),
    ("encodeuricomponent", &["url_encode"]),
    ("decodeuricomponent", &["url_decode"]),
    ("md5", &["hash_md5"]),
    ("sha1", &["hash_sha1"]),
    ("sha256", &["hash_sha256"]),
    ("fetch", &["http_get"]),
    ("curl", &["http_get", "http_request"]),
    ("wget", &["http_get_file", "http_get"]),
    ("urlopen", &["http_get"]),
    // The language itself
    ("throw", &["raise"]),
    ("except", &["catch"]),
    ("switch", &["select"]),
    ("case", &["select", "when"]),
    ("match", &["select", "re_match"]),
    ("foreach", &["for"]),
    ("def", &["function"]),
    ("func", &["function"]),
    ("lambda", &["fn"]),
    ("null", &["nil"]),
    ("none", &["nil"]),
    ("undefined", &["nil"]),
    ("import", &["require"]),
    ("include", &["require"]),
];

/// A name without the marks that languages differ in: `read_file`, `readFile`
/// and `READ-FILE` are all `readfile`.
fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// What Mix calls `name`, out of the builtin and keyword names `mix_names`.
/// Empty for a phrase, and for a name nobody knows. A dotted name is looked up
/// whole first and then without its first part, and so on: `os.path.join` is
/// `path_join`, not `join`.
pub(crate) fn in_mix(name: &str, mix_names: &[&'static str]) -> Vec<&'static str> {
    let name = name.trim().trim_end_matches("()");
    if name.contains(char::is_whitespace) {
        return Vec::new();
    }
    let starts = std::iter::once(0).chain(name.match_indices(['.', ':']).map(|(at, _)| at + 1));
    for spelling in starts.map(|at| plain(&name[at..])) {
        if spelling.is_empty() {
            continue;
        }
        if let Some((_, found)) = OTHER_NAMES.iter().find(|(key, _)| *key == spelling) {
            return found.to_vec();
        }
        let same: Vec<&'static str> = mix_names
            .iter()
            .copied()
            .filter(|mix_name| plain(mix_name) == spelling)
            .collect();
        if !same.is_empty() {
            return same;
        }
    }
    Vec::new()
}

#[cfg(test)]
pub(crate) fn entries() -> &'static [(&'static str, &'static [&'static str])] {
    OTHER_NAMES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_whole_before_its_last_part() {
        let names = ["join", "path_join", "ls", "glob", "log", "print", "floor"];
        for (other, want) in [
            ("path.join", vec!["path_join"]),
            ("os.path.join", vec!["path_join"]),
            ("str::join", vec!["join"]),
            ("os.listdir", vec!["ls", "glob"]),
            ("console.log", vec!["print"]),
            ("Math.floor", vec!["floor"]),
            ("PathJoin", vec!["path_join"]),
            ("readdir()", vec!["ls", "glob"]),
            ("list dir", vec![]),
            ("...", vec![]),
            ("", vec![]),
        ] {
            assert_eq!(in_mix(other, &names), want, "{other}");
        }
    }
}
