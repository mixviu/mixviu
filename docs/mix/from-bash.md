# From Bash, Python or JavaScript

In a `.mix` file, write `name(args)` for a Mix call. Find a function with
`mix builtins CATEGORY --brief` (try `string`, `list`, `io` or `system`).
Read its full contract with `mix builtins NAME`.

| Bash, Python or JavaScript | Mix |
|---|---|
| `x=1`, `x = 1`, `let x = 1` | `$x = 1`. Read it as `$x`; a bare word is a string. |
| `"$name"`, `f"{name}"`, template literals | `"${name}"` for a variable, `"hi " .. env("USER")` for an expression. Single quotes are raw. |
| `a + b` for text | `$a .. $b`. Mix `+` adds when both operands parse as numbers. |
| `None`, `null`, `undefined` | `nil` |
| `for i in {1..15}; do …; done` | `for $i = 1 to 15 … end` or `for each $i in range(1, 15) … end`. Both ends are included. |
| Python `range(n)` | `range(0, $n - 1)` when `$n > 0`, otherwise `[]`. A numeric loop can use `for $i = 0 to $n - 1 … end`. |
| `if cond:`, `if (cond) { … }` | `if $cond then … elif $other then … else … end`. `while $cond … end` uses no `do`. |
| `yes if cond else no`, `cond ? yes : no` | `$cond ? $yes : $no` or `if $cond then $yes else $no end` |
| `def f(x):`, `function f(x) { … }` | `fn f($x) … end` or `fn f($x) = $x + 1` for one expression. |
| `try { … } catch (e) { … }` | `try … catch $msg, $err … end`. The first binding is text, the second a map. |
| Dict or object literal | `{name: "Ada"}` or `{"name": "Ada"}`. Read with `$m.name` or `$m["name"]`. Text and lists take numeric indices from zero. |
| `s.strip()`, `s.trim()` | `trim($s)`. See `mix builtins string --brief` for Mix names. |
| `str(x)`, `int(x)`, `len(x)` | `to_string($x)`, `trunc(to_number($x))`, `len($x)` |
| `"$@"`, `sys.argv[1:]`, `process.argv.slice(2)` | `args()` contains script arguments. `$1` is the first. |
| `cat file`, `open(path).read()`, `readFile(path)` | `read_file($path)` returns text or raises. Test first with `is_file($path)`. |
| `os.listdir(path)` | `ls($path)` returns names. Use `glob(pattern)` for matching paths. |
| `awk '…' file`, `sed 's/a/b/g' file` | `split($text, ",")` for delimited fields, `re_replace($text, "a", "b")` for substitutions. To invoke the tools, use `run_argv(["awk", …])` or `run_argv(["sed", …])`. |
| `subprocess.run(["tool", "arg"])`, `tool arg` | `$r = run_argv(["tool", "arg"])`. Read `$r.stdout` or `$r.exit_code`. `run()` takes a shell string and returns text. |
| Shell pipeline as a value or a line starting with a pipe | For Mix data, pass values to functions such as `filter($items, $predicate)`. To capture shell output, use `run_rc` as shown below. |
| `print(a, b)`, `console.log(a, b)` | `print $a, $b` joins with a space. For one expression, use `print($x)`. |

For a shell pipeline, put the entire pipeline in a string.

```mix
$r = run_rc("a | b")
print($r.stdout)
```

See `mix man gotchas` for executable examples and `mix man syntax` for grammar.
