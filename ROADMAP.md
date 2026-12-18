# Roadmap

## Done

- [x] Tasks defined in Lua (shell and function tasks)
- [x] Task arguments and dependencies, run in parallel
- [x] Sandboxed Lua runtime
- [x] Builtin helpers: running commands, calling tasks, platform and command checks
- [x] Config discovery in parent directories
- [x] Editor support via generated LuaLS definitions
- [x] Proper error handling
- [x] Make working directory configurable per task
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

## Next

- [ ] Write documentation for common use cases
- [ ] Run shared dependencies once per invocation for equivalent arguments and context
- [ ] JSON encoding and decoding
- [ ] Cache diagnostics and task timings
- [ ] Discover dependencies dynamically via depfiles
- [ ] Clean up stale generated outputs
- [ ] Background processes and hot reload

## Future

- [ ] Run multiple tasks in one invocation
- [ ] Test on all supported OSes
- [ ] Shell completions
- [ ] Prefix output of parallel tasks with the task name
- [ ] Make shell configurable globally and per task
- [ ] Call tasks from parent configs
- [ ] Variadic arguments
- [ ] Generate API documentation using lua-language-server
- [ ] Host documentation
- [ ] `--dry-run` flag that shows what would run without executing it
- [ ] Support shebangs in tasks
- [ ] Interactive fuzzy task picker
- [ ] Run tasks by glob pattern
- [ ] Task templates
- [ ] Task confirmation prompt
