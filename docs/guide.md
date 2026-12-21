# Baursak guide

## Checking tools

Run `bk --doctor` to check every declared tool. It reports all failures and
exits nonzero if any check fails. Install hints are printed as text. Baursak
never installs tools or changes PATH. Ordinary tasks (including a task named
`doctor`) and `--list` validate declarations without running checks.

```lua
tool("ninja")
tool("typst", {
    version = ">=0.15.0",
    install = {
        linux = "https://github.com/typst/typst/releases",
        macos = "brew install typst",
        windows = "winget install Typst.Typst",
    },
})
tool("wasm target", {
    check = function()
        local result = sh({"rustup", "target", "list", "--installed"}, {capture = true})
        return result.stdout:find("wasm32-unknown-unknown", 1, true) ~= nil
    end,
    install = "rustup target add wasm32-unknown-unknown",
})

task("docs", { tools = {"typst"}, run = "typst compile book.typ" })
```

By default, `tool` looks up the executable on PATH. With a Cargo-style
SemVer requirement, it runs `--version` directly (10 second timeout) and
reads the first whitespace-separated SemVer token like `1.2.3` or `v1.2.3`
from stdout, then stderr. Use `=1.2.3` for an exact match. A custom `check`
replaces the PATH lookup, must return a boolean and cannot specify `version`.
Use a single string for a shared install hint or URL.

`bk --doctor docs` loads the ordinary taskfile and checks only tools named
by that task and its declared dependencies, following aliases. Declare each
tool once. Task `tools` accepts a name or list of names. Dynamic `run()`
calls are outside this filter.

Doctor skips native builds. Top-level Lua still runs, so if your taskfile
imports a native module, put declarations in `baursak/doctor.lua` (or
`.baursak/doctor.lua`). At the same root, unfiltered `bk --doctor` loads
that file alone, even without a taskfile. Add `require("doctor")` to
`baursak.lua` to share declarations with tasks. For filtered checks, defer
native imports to task actions. Use `-f` to choose a file explicitly.

## Paths and native modules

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

Run `bk --definitions` in a trusted project to generate LuaLS annotations.
It runs the cached native build in the selected directory, then scans both
native directories. The regular taskfile is neither required nor evaluated.
If a module table exposes `raylib.baursak_meta()`,
Baursak calls it with no arguments and writes its UTF-8 text verbatim to
`meta/native/raylib.lua`. Include `---@meta` in the text. A nested module
such as `game.fx` produces `meta/native/game.fx.lua`. Missing hooks are
skipped and errors produce warnings. Ordinary task runs never generate
annotations.

A prebuilt module needs no setup. If present, `baursak/native/build.lua`
(or its hidden counterpart) returns one task. Baursak checks it before
evaluating the taskfile, including for `--list`, except in `--doctor` mode.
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

## Embedding in Rust

Use a Tokio runtime with I/O and timers enabled. Add Baursak
and Tokio to your project, then define a `hello` task in `baursak.lua`.

```sh
cargo add baursak
cargo add tokio --features macros,rt-multi-thread
```

```lua
task("hello", function() print("Hello, world!") end)
```

```rust
use baursak::Runner;

#[tokio::main]
async fn main() -> Result<(), baursak::Error> {
    let runner = Runner::new(".");
    for task in runner.tasks().await? {
        println!("{}", task.name);
    }
    runner.run("hello", &[]).await
}
```

Each call loads trusted Lua code in-process and inherits the host's output.
Calls run one at a time and restore the process working directory afterward.
Other threads see the directory change, so use absolute paths in host code.
The host owns Ctrl+C handling. Use `Runner::workspace_binary` with a matching
`bk` executable for globs and cross-project calls. Loading native modules
requires the host to export the Lua API, as `bk` does in `build.rs`.
