# Baursak

A tasty task runner with embedded Lua 5.5. Define tasks in `baursak.lua` and run
them with `bk`. Baursak supports parallel dependencies, caching, watch mode and
multi-project workspaces.

## Install

```sh
cargo binstall baursak
```

You can also download `bk` from [GitHub Releases](https://github.com/jedragons/baursak/releases)
or build it with `cargo install --locked baursak`.

## Example

Save this as `baursak.lua` in a Rust project.

```lua
-- Simple shell tasks
task("test", "cargo test")

-- Lua tasks
task("check", {
    depends = { "test" },
    run = function()
        sh({ "cargo", "clippy" })
    end,
})
```

```sh
bk --list
bk check
```

## Documentation

- [Examples](examples/)
- [Guide](docs/guide.md)
- [Workspaces](docs/workspaces.md)
- [Rust API](https://docs.rs/baursak)

## License

[MIT license](LICENSE)
