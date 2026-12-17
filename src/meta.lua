---@meta

---@class TaskCache
---@field inputs? string[] Relative file globs. Prefix exclusions with !.
---@field outputs? string[] Files to verify before skipping the task.
---@field env? string[] Exact environment variable names.
---@field hash? "auto"|"content" Defaults to "auto".

---@class TaskArgument
---@field name string
---@field optional? boolean If true, omitted values are nil. Cannot be combined with a default.
---@field default? string Used when omitted, including when the default is an empty string.

---@class TaskWatch
---@field patterns? string[] Relative globs that force execution on change.
---@field force_restart? boolean Stop a busy invocation on change. Defaults to true.
---@field restart_on_exit? boolean|integer Restart a root shell task on any exit or one exit code. Defaults to false.

---@class Task
---@field watch? string[]|TaskWatch Extra triggers and restart options for --watch.
---@field dotenv? string|false Replace the taskfile default with one file or disable loading.
---@field cache? TaskCache Shell command or Lua function. Requires inputs or env.
---@field run string|function|nil
---@field description string|nil
---@field aliases string|string[]|nil
---@field depends string[]|nil
---@field args? (string|TaskArgument)[] Required arguments come first. Omit for unrestricted calls, or use {} to accept none.
---@field working_dir string|nil
---@field public private boolean|nil
---@field quiet boolean|nil
local Task = {}

---Select a required file relative to the defining taskfile. The last call applies
---to all tasks, even those defined earlier. Without a call, .env is optional.
---Taskfile-level reads use the selection in effect at the time of the read.
---Inherited variables always win, including empty values.
---@param path string
function dotenv(path) end

---Define a new task
---@param name string
---@param definition string|Task|function
function task(name, definition) end

---Define an alias for another task
---@param name string
---@param target string
function alias(name, target) end

---@class ShFile
---@field file string Relative paths resolve from the command's working directory.
---@field append? boolean Append instead of truncating. Only for output files.

---@class ShOptions
---@field cwd? string Relative to the task's working directory.
---@field env? table<string, string|false> Set a variable or remove it with false.
---@field inherit_env? boolean Inherit the process and dotenv environment. Defaults to true.
---@field check? boolean Raise on failure. Defaults to true. Invalid options always raise.
---@field timeout? number Positive seconds, including fractions. Stops the process tree.
---@field input? string Bytes to send to stdin. Cannot be combined with stdin.
---@field capture? boolean Capture both output streams. Cannot be combined with stdout or stderr.
---@field stdin? "inherit"|"null"|ShFile
---@field stdout? "inherit"|"null"|"capture"|ShFile
---@field stderr? "inherit"|"null"|"capture"|"stdout"|ShFile

---@class ShResult
---@field ok boolean
---@field code? integer Exit code when available.
---@field stdout? string Captured bytes, including trailing newlines.
---@field stderr? string Captured bytes when captured separately.
---@field error? string Failure message when check is false.
---@field timed_out boolean

---Run a shell string or execute an argument list directly. Streams default to inherit.
---@param command string|string[]
---@param options? ShOptions
---@return ShResult
function sh(command, options) end

---Run another task
---
---Example:
---
---```lua
---task("x", {
---  run = [[echo "Hello, ${name}!"]],
---  args = { "name" },
---})
---
---task("y", function()
---  run("x", { name = "World" })
---end)
---```
---
---@param name string
---@param args? table<string|integer, string> Argument names or one-based positions.
function run(name, args) end

---Checks if current platform is in the list of arguments
---
---Example:
---
---```lua
---if is_plat("unix") then
---  -- do UNIX stuff
---elseif is_plat("windows") then
--- -- do Windows stuff
---end
---```
---
---@param ... string
---@return boolean
function is_plat(...) end

---Check if the program is available in PATH
---@param ... string
---@return boolean
function has_cmd(...) end

---Check if the program is available in PATH and raises an error if it does not
---@param ... string
function assert_cmd(...) end
