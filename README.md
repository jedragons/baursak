# Baursak - Tasty tasks written in Lua

Example `baursak.lua`:

```lua
-- Shell tasks
task("hello", [[echo "Hello world!"]])

-- Function tasks
task("bye", function(args)
    print("Bye, World!")
end)

-- Arguments and dependencies supported too!
task("run", {
    run = function(args)
        sh({"cargo", "run", args.name})
    end,
    depends = { "hello" },
    args = { { name = "name", default = "baursak" } },
})
```

# Installation

```
cargo install --locked --git https://github.com/n0emo/baursak
```

# Usage

```
$ bk --help
Usage: bk [OPTIONS] [TASK] [ARGS]...

Arguments:
  [TASK]
  [ARGS]...

Options:
  -d, --directory <DIRECTORY>  [default: .]
  -f, --file <FILE>
  -r, --rerun                  Run cached tasks and their dependencies again
      --explain                Explain cache decisions on stderr
      --timings                Show task durations including dependencies on stderr
  -w, --watch                  Watch for changes and rerun the task
  -h, --help                   Print help

Commands:
      --list
      --definitions
      --dump
```

# Paths and native modules

Lua, native code and tasks run from the taskfile root, even when you start
`bk` in a subdirectory. For `baursak/tasks.lua` or `.baursak/tasks.lua` the
root is the directory containing that folder. Use `sh(cmd, {cwd = "sub"})`
for one command. Dotenv paths stay relative to the defining script.
Native `getenv` sees only the process environment.

Use `require("raylib")` with a trusted Lua 5.5 module exporting
`luaopen_raylib` in `baursak/native/` or `.baursak/native/`. Lua files take
precedence. Use `.so` on Unix (macOS also accepts `.dylib`) or `.dll` on
Windows. Resolve Lua symbols from `bk` (on Windows, link against an import
library for `bk.exe`).

A prebuilt module needs no setup. If present, `baursak/native/build.lua`
(or its hidden counterpart) returns one task. Baursak checks it before
evaluating the taskfile, including for `--list`, even if no module is used.
For example, on Linux with Lua 5.5 headers on the include path:

```lua
-- baursak/native/build.lua
local src, out = "baursak/native/raylib.c", "baursak/native/raylib.so"
return {
    cache = { inputs = {src}, outputs = {out} },
    run = function() sh({"cc", "-shared", "-fPIC", src, "-o", out}) end,
}
```

As with `sh`, declare external inputs and outputs for cached tasks.

# License

MIT, see [LICENSE](./LICENSE)
