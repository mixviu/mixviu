# From Bash, Python or JavaScript

In a `.mix` file, call a function with parentheses, as in `len("hello")`.
List functions with `mix builtins string --brief` (also try the list, io
and system categories). Read a function's full contract with `mix builtins len`.

| Bash, Python or JavaScript | Mix |
|---|---|
| `x=1`, `x = 1`, `let x = 1` | `$x = 1; print($x)`. A bare word is a string. |
| `"$name"`, `f"{name}"`, template literals | `$name = "Ada"; print("Hi ${name}")` for a variable, `"Hi " .. "Ada"` for concatenation. Single quotes are raw. |
| `a + b` for text | `"a" .. "b"`. Mix adds with plus when both operands parse as numbers. |
| `None`, `null`, `undefined` | `nil` |
| `for i in {1..15}; do …; done` | `for $i = 1 to 15; print($i); end` or `for each $i in range(1, 15); print($i); end`. Both ends are included. |
| Python `range(4)` | `range(0, 3)`. For a variable count, use `$n = 4; if $n > 0 then range(0, $n - 1) else [] end`. |
| `if cond:`, `if (cond) { … }` | `if true then print("yes"); elif false then print("maybe"); else print("no"); end`. A while loop is written `while false; print("loop body"); end`. |
| `case $x in a) …;; *) …;; esac` | `$x = "b"; select $x when "a" then print("one") otherwise print("other") end` |
| `[ -f data.txt ]`, `[[ -z $x ]]`, `[ $x = 1 ]` | `if is_file("data.txt") then print("found") end` or `$x = ""; if $x == "" then print("empty") end`. Do not put a condition in brackets: they make a list, and a list with anything in it counts as true. |
| `yes if cond else no`, `cond ? yes : no` | `true ? "yes" : "no"` or `if true then "yes" else "no" end` |
| `def f(x):`, `function f(x) { … }` | `fn f($x); return $x + 1; end` or `fn f($x) = $x + 1` for one expression. |
| `try { … } catch (e) { … }` | `try; print("ok"); catch $msg, $err; print($msg); end`. The first binding is text, the second a map. |
| Dict or object literal | `$m = {name: "Ada"}; print($m.name)` or `$m = {"name": "Ada"}; print($m["name"])`. Text and lists take numeric indices from zero. |
| `s.strip()`, `s.trim()`, `s.split(",")`, `s.length` | `trim(" hello ")`, `split("a,b", ",")`, `len("hello")`. Mix has no type-specific methods. Dot calls can resolve to functions, and maps can hold callable fields. |
| `str(x)`, `int(x)`, `len(x)` | `to_string(42)`, `trunc(to_number("3.7"))`, `len([1, 2, 3])` |
| `"$@"`, `sys.argv[1:]`, `process.argv.slice(2)` | `print(args())` shows all script arguments. `print($1)` shows the first. |
| `cat file`, `open(path).read()`, `readFile(path)` | `read_file("data.txt")` returns text or raises. Check first with `is_file("data.txt")`. |
| `os.listdir(path)` | `ls(".")` returns names. Use `glob("*.txt")` for matching paths. |
| `rm FILE`, `os.remove(path)`, `fs.unlinkSync(path)` | `remove("tmp.txt")` deletes a file or symlink and is a no-op when missing (unlike rm, os.remove and fs.unlinkSync, which fail). To fail on a missing path while still unlinking a dangling symlink, guard with `if not exists("tmp.txt", {follow_symlinks: false}) then raise("E_MISSING", "missing") end; remove("tmp.txt")`. Raises if the path is a directory. |
| `rm -f FILE` | `remove("tmp.txt")` deletes a file or symlink, is a no-op when missing, and raises if the path is a directory. |
| `rm -r DIR`, `rm -rf DIR`, `shutil.rmtree(path)` | `remove_dir("tmp_dir")` deletes a directory and its contents recursively. Unlike rm -r and shutil.rmtree (which fail on a missing path), it is a no-op when missing (like rm -rf). Unlike rm -r and rm -rf (which delete a plain file), remove_dir raises on a plain file. On a symlink to a directory, it unlinks the symlink and leaves the target directory and its contents untouched. |
| `awk '…' file`, `sed 's/a/b/g' file` | `split("a,b", ",")` for fields, `re_replace("a cat", "cat", "dog")` for substitutions. To invoke the tools, use `run_argv(["awk", "BEGIN { print 1 }"]).stdout` or `run_argv(["sed", "s/cat/dog/g"], {stdin: "a cat\n"}).stdout`. |
| `subprocess.run(["cat", "data.txt"])`, `cat data.txt` | `print(run_argv(["cat"], {stdin: "hi"}).stdout)` shows captured output from supplied input. `print(run_argv(["cat", "data.txt"]).exit_code)` shows the exit status. `print(run("cat data.txt"))` shows text returned by a shell command. |
| `cat <<EOF`, `prog <<< text` | `print(run_argv(["cat"], {stdin: "one\ntwo\n"}).stdout)` gives a program its input. `write_file("note.md", "one\ntwo\n")` writes a file. A shell line refuses both Bash forms. A Mix heredoc is a value: see the strings page. |
| Shell pipeline as a value or a line starting with a pipe | For Mix data, pass values to functions such as `filter([1, 2, 3], fn($x) = $x > 1)`. To capture shell output, use the example below. |
| `print(a, b)`, `console.log(a, b)` | `print "hello", "Ada"` joins with a space. For one expression, use `print("hello")`. |

For a shell pipeline, put the entire pipeline in a string.

```mix
$r = run_rc("ls | head -n 2")
print($r.stdout)
```

See `mix man gotchas` for executable examples and `mix man syntax` for grammar.
