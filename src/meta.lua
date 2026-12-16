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

---@class Task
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

---Define a new task
---@param name string
---@param definition string|Task|function
function task(name, definition) end

---Define an alias for another task
---@param name string
---@param target string
function alias(name, target) end

---@overload fun(command: string[])
---@param command string
function sh(command) end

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
