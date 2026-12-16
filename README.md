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
        sh({"cargo", "run", args.name or "baursak"})
    end,
    depends = { "hello" },
    args = { "name" },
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
  -f, --file <FILE>            [default: baursak.lua]
  -r, --rerun                  Run cached tasks and their dependencies again
  -h, --help                   Print help

Commands:
      --list
      --definitions
      --dump
```

# Caching shell tasks

Add `cache` to a task with a string `run` command. For example, this task runs
in `app/` and tracks the files it builds there.

```lua
task("build", {
    working_dir = "app",
    run = "make dist",
    cache = {
        inputs = {"Makefile", "src/**", "!src/generated/**"},
        outputs = {"dist/**"},
        env = {"RUSTFLAGS"},
        hash = "auto",
    },
})

task("lint", {
    run = "stylua --check lua",
    cache = {
        inputs = {"lua/**/*.lua"},
        hash = "content",
    },
})
```

Declare at least one input pattern or environment variable. Use file paths
relative to the task's working directory. `*` matches within a path component,
`**` spans directories, and `!` excludes matches regardless of order. Baursak
tracks regular files, deduplicates overlaps and skips `.baursak/cache/`.
Use `dir/**` for a tree. Avoid symlinks, absolute paths and `..` components.
Each positive output pattern must match a file after a successful run for
Baursak to save the result. Omit outputs for checks that produce no files.

Dependencies run first. A hit prints `[cached] build`, including when invoked
through an alias. Changed arguments, taskfile contents, resolved command,
working directory, platform, shell, declared environment or inputs can force
a run. Missing, added or modified outputs also force a run. Use
`bk -r build` or `bk --rerun build` to bypass hits throughout the dependency
graph and refresh entries after success. Baursak never cleans or restores
outputs. Failed runs and runs that change input metadata leave no entry.

- `"auto"` (default) reuses BLAKE3 hashes when size, modification time and
  available identity and change metadata agree. Metadata changes alone cause
  a recheck. Filesystems that hide changes or have coarse timestamps can
  produce false hits. Use `"content"` to read and hash files on every potential hit.
- Commands inherit the full environment. `env` lists exact names to track,
  including the difference between unset and empty. Declare everything the
  command relies on, including imported Lua files, tool configuration and
  dependency products. Undeclared environment changes, tool upgrades and
  external state can leave results stale. Avoid concurrent edits during a run.
- The taskfile's workspace stores one local entry per canonical task under
  `.baursak/cache/v1/`. Concurrent callers share a lock. Metadata includes
  file paths and hashes. Arguments and environment values enter a digest,
  though commands can still appear in terminal output. Missing or corrupt
  entries cause a run. Lua function tasks cannot declare a cache.

# License

MIT, see [LICENSE](./LICENSE)
