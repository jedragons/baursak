# Change Log

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](http://keepachangelog.com/)
and this project adheres to [Semantic Versioning](http://semver.org/).

## Unreleased

## 0.1.1

### Changed

- Make README.md shorter and extract docs from it.

### Added

- Automatic publishing to crates.io

## 0.1.0

First public release of the `baursak` crate and the `bk` executable.

### Changed

- Workspace runs identify projects with colored `[//project:task]` labels on command echoes and parallel output.
- Shared `depends` tasks run once per invocation with equivalent arguments and environment, even with `--rerun`. Explicit Lua `run()` calls remain separate.
- Task definitions reject unknown fields and leave the caller's Lua table intact.
- `bk --definitions` runs the cached native build before generating LuaLS definitions, without evaluating the regular taskfile.
- Lua, native modules and tasks share the taskfile root as the process working directory. Replace `working_dir` with `sh(cmd, {cwd = "sub"})` for individual commands.
- Dotenv files, cache inputs and outputs, and watch patterns accept both strings and `fs.path()` values.

### Added

- Install prebuilt `bk` binaries from GitHub Releases with `cargo binstall baursak`.
- Embed tasks in Rust with `Runner`. List public tasks, select a taskfile, run named and default tasks, and bypass cache hits.
- Print the package version with `bk --version` or `bk -V`.
- Group projects with `baursak/workspace.lua`. Run qualified tasks or globs and inspect projects with `bk --members` and `bk --list --all`.
- Declare required tools with `tool()`. Run `bk --doctor` to check availability, versions and installation hints.
- Load Lua 5.5 C modules with `require` from `baursak/native/` or `.baursak/native/`. An optional `native/build.lua` returns one task to run with normal caching before taskfile evaluation.
- `bk --definitions` writes LuaLS text from native modules’ optional `baursak_meta()` functions to `meta/native/<module>.lua`.
- Use `watch.on_reload(handle, changed)` to keep a shell or Lua task running while dependencies rebuild, then send a message or restart it.
- Start concurrent children with `sh(command, {async=true})` or `run(name, args, {async=true})`. Use the returned handle to wait, stop, restart or send messages.
- Set `cache.depfile` to a Make-style file written by a shell or Lua action to track and watch discovered prerequisites alongside `cache.inputs`.
- Read and write JSON with `json.decode` and `json.encode`. Use `json.null` for null values and `json.array()` for empty arrays.
- Use `fs` and `fs.path()` for task-relative file operations, path composition, directory traversal and globbing. Pass paths directly to `sh` argument lists, working directories and redirections.
- Use `--explain` for cache decisions and `--timings` for task durations including dependencies. Both write to stderr and work in watch mode.
- `sh(command, options)` returns a result table and supports command-specific working directories, environment overrides, timeouts, input, output capture and redirection. Use `check = false` to handle failures in Lua.
- Watch tasks with `-w` / `--watch`. Cache inputs, outputs and dependencies are tracked automatically. Use `watch` for extra globs and restart options.
- Task argument records with string defaults or `optional = true`, plus positional arguments in Lua `run()` calls. Required arguments must come first.
- Declared argument lists now reject duplicate declarations, missing required values, unknown names, duplicate assignments and excess positions. Omitting `args` keeps calls permissive. An empty list accepts no arguments.
- Tasks load an optional `.env` beside their taskfile. Select a different file with `dotenv("path")`, override it per task with `dotenv = "path"`, or disable loading with `dotenv = false`. Existing environment variables take precedence.
- Opt-in shell and Lua task caching with file and environment inputs, output verification, and `-r`/`--rerun` for forced runs across dependencies.
- Loading Lua task definition files
- Basic shell tasks
- Basic function tasks
- Task dependencies with parallel execution
- LuaLS definition file generation
- `sh` function that runs command in shell
- `run` function that runs task with specified arguments
- `is_plat` function that checks if current platform matches one of the arguments
- `has_cmd` and `assert_cmd` for checking if command is available
- Discovery of parent configs
- Support for `baursak.lua`, `.baursak.lua`, `baursak/tasks.lua`, `.baursak/tasks.lua`
- Shell commands are printed before execution
- Errors and diagnostics
- `sh` accepts a list of arguments and runs the program directly, without a shell
- Commands terminated by a signal are reported as failures
- Shell commands run in a detected shell: `SHELL`, then `BAURSAK_SHELL`, then `sh`/`bash`/`zsh` in `PATH`, then conventional locations
- On Windows, Git Bash, MSYS2 and Cygwin are preferred, with PowerShell and cmd as a last resort
- `io.popen` and `os.execute` run commands in the detected shell, in the taskfile root
- Lua modules can be `require`-d from `baursak/` and `.baursak/` directories (and the taskfile's own directory) across the current and ancestor directories
- Private tasks via `private = true` or a leading `_` in the task name (`private = false` overrides `_`): hidden from `--list`, skipped as the default task, and only callable via `depends` or `run()`
- Task descriptions in `--list`, defined via the `description` task field or `---` Lua doc comments directly above `task(...)` (first non-empty line, aligned with `#`)
- `--dump` flag to print the current baursak file
- Quiet tasks (`quiet = true`) suppressing `$ ...` command echoing in shell tasks and `sh()` calls
- Task aliases via `alias("name", "target")` (supporting forward references, e.g. defining a default first task aliasing a later task, and `---` doc comments) and `aliases` on tasks (string or table of strings)
