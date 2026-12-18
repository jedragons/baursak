# Workspaces

The nearest `baursak/workspace.lua` or `.baursak/workspace.lua` defines the workspace.
The file returns a table. Put root tasks in a separate `baursak.lua`.

```lua
return {
    members = {
        "bachelors/*",
        "bachelors/term-*/*",
        "masters/term-*/*",
        "masters/term-*/*/practice-*",
        "!masters/term-1/archive",
    },
    aliases = {
        thesis = "bachelors/thesis",
        programming = "masters/term-1/modern-programming-methods",
    },
}
```

Member globs match directories relative to the root. Use `*` for one path
component and `**` for recursive discovery. An exclusion wins over positive
patterns. Add `!path/**` to exclude descendants too. A nested workspace owns
its members. Discovery skips symlinked directories. Aliases expand the first
component after `//` and must reference a member without shadowing a directory.

## Finding tasks

`bk --members` lists member paths without loading their taskfiles or native
builds. `bk --list` lists the nearest project's public tasks. `bk --list --all`
loads taskfiles, including their usual native build checks.

From inside `modern-programming-methods/practice-4/src`:

| Command | Selection |
| --- | --- |
| `bk report 4` | First public report task from the practice up through the workspace root |
| `bk :test` | Only the enclosing practice |
| `bk ../:report 4` | Only the course |
| `bk //programming/practice-1:db:up` | The task named `db:up` in practice 1 |
| `bk //:check` | The root task |
| `bk -j 2 '//masters/term-1/*:report-all'` | At most two courses at once |

Globs select public tasks defined by matching members. Missing tasks are
skipped. A pattern that finds no tasks fails. Quote patterns in the shell.
The default limit is four concurrent projects per glob. A single qualified
task supports `--watch`. Bulk runs are one-shot.

## Reading task output

Run `bk '//courses/*:test'` to see which project produced each line.

```text
[//courses/math:test] $ cargo test
[//courses/programming:test] $ cargo test
[//courses/math:test] running 4 tests
[//courses/programming:test] running 7 tests
[//courses/graphics:test] [cached]
```

A project keeps one color across tasks and both output streams during a run.
Aliases expand to the project path. Nested calls show the innermost project
once. Redirected streams and `NO_COLOR=1` keep the labels in plain text.

By default, workspace globs and cross-project calls label each line of stdout
and stderr separately. For interactive commands, run a single CLI task or use
`-j 1`. Baursak still labels command echoes, and the program writes directly to
the terminal. A task's `quiet` setting hides command echoes as usual.

## Calling other projects

```lua
task("reports", { depends = { "//masters/**:report-all" } })

task("publish", function()
    run("//programming:report", { num = "4" })
end)
```

Use the same addresses in `depends` and Lua `run()`. Bare dependency names
stay local. Each cross-project dispatch starts a child `bk` in its project
directory. Its Lua state, relative paths, dotenv, native build and cache
belong to that project. Put shared Lua helpers under the root's `baursak/`
and import them with `require()`.

Member tasks use their own caches. A caller that crosses the process boundary
cannot replay the child's cache trace, so it skips saving its own cache entry.
For live builds, declare inputs to watch in the project owning the watcher.
Child watchers and message channels between Lua VMs are not created automatically.

## Tool diagnostics

Run `bk --doctor` at the root for a combined report. Equal results share a
row, and failures identify the affected members. Inside a course or practice,
the same command checks that project alone. Use `bk --doctor //thesis:build`
to follow only the named task's declared requirements and dependencies.
Each project can provide its own `baursak/doctor.lua` for checks before native
modules are built.
