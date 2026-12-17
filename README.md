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
  -f, --file <FILE>            [default: baursak.lua]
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

# License

MIT, see [LICENSE](./LICENSE)
