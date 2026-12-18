# Roadmap

## Done

- [x] Tasks defined in Lua (shell and function tasks)
- [x] Task arguments and dependencies, run in parallel
- [x] Embedded Lua 5.5 runtime for trusted taskfiles
- [x] Builtin helpers: running commands, calling tasks, platform and command checks
- [x] Config discovery in parent directories
- [x] Editor support via generated LuaLS definitions
- [x] Proper error handling
- [x] Taskfile-relative paths and per-command working directories
- [x] Find Git Bash on Windows, falling back to PowerShell and cmd
- [x] Allow `require`-ing Lua modules from baursak directories
- [x] Private tasks
- [x] Show task descriptions in `--list`
- [x] Quiet tasks
- [x] Task aliases
- [x] `--dump` flag that prints the current baursak file
- [x] Local caching for shell and Lua function tasks and `--rerun`
- [x] Optional task arguments and string defaults
- [x] Validate task argument declarations and invocations
- [x] Load variables from `.env` files
- [x] Watch mode: rerun tasks when their inputs change
- [x] Configure command execution with `sh(command, options)`
- [x] Capture command output in Lua
- [x] Builtin filesystem and path helpers
- [x] Workspaces, qualified tasks and project globs
- [x] Run shared dependencies once per invocation for equivalent arguments and context
- [x] JSON encoding and decoding
- [x] Cache diagnostics and task timings
- [x] Discover dependencies dynamically via depfiles
- [x] Background processes and hot reload
- [x] Test on all supported OSes
- [x] Call tasks from parent configs
- [x] Project labels on parallel workspace output
- [x] Tool requirements and `bk --doctor`
- [x] Native Lua modules and cached native builds
- [x] Embeddable Rust library

## Next

- [ ] Write documentation for common use cases
- [ ] Clean up stale generated outputs

## Future

- [ ] Run multiple tasks in one invocation
- [ ] Shell completions
- [ ] Prefix parallel tasks within a single project with the task name
- [ ] Make shell configurable globally and per task
- [ ] Variadic arguments
- [ ] Generate API documentation using lua-language-server
- [ ] Host documentation
- [ ] `--dry-run` flag that shows what would run without executing it
- [ ] Support shebangs in tasks
- [ ] Interactive fuzzy task picker
- [ ] Match individual task names with globs inside one project
- [ ] Task templates
- [ ] Task confirmation prompt
