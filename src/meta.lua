---@meta

---@class TaskCache
---@field inputs? PathLike[] Relative file globs. Prefix exclusions with !.
---@field depfile? PathLike Make-style dependency file refreshed by the action. Relative paths use the taskfile root. Keep discovery inputs in inputs.
---@field outputs? PathLike[] Files to verify before skipping the task.
---@field env? string[] Exact environment variable names.
---@field hash? "auto"|"content" Defaults to "auto".

---@class TaskArgument
---@field name string
---@field optional? boolean If true, omitted values are nil. Cannot be combined with a default.
---@field default? string Used when omitted, including when the default is an empty string.

---@class TaskWatch
---@field patterns? PathLike[] Relative globs that force execution on change.
---@field force_restart? boolean Stop a busy invocation on change. Defaults to true.
---@field on_reload? fun(handle: TaskHandle, changed: table<string, boolean>) Keep the root running during rebuilds. Keys are canonical task names with changed output contents, or executed tasks without outputs. Incompatible with force_restart.
---@field restart_on_exit? boolean|integer Restart a root shell task on any exit or one exit code. Defaults to false.

---@class Task
---@field watch? PathLike[]|TaskWatch Extra triggers and restart options for --watch.
---@field dotenv? PathLike|false Replace the taskfile default with one file or disable loading.
---@field cache? TaskCache Shell command or Lua function. Requires inputs, env or depfile.
---@field run string|function|nil
---@field description string|nil
---@field aliases string|string[]|nil
---@field depends string[]|nil
---@field tools? string|string[] Declared tool names for bk --doctor <task>.
---@field args? (string|TaskArgument)[] Required arguments come first. Omit for unrestricted calls, or use {} to accept none.
---@field public private boolean|nil
---@field quiet boolean|nil
local Task = {}

---Select a required file relative to the defining taskfile. The last call applies
---to all tasks, even those defined earlier. Without a call, .env is optional.
---Taskfile-level reads use the selection in effect at the time of the read.
---Inherited variables always win, including empty values.
---@param path PathLike
function dotenv(path) end

---@class ToolInstall
---@field linux? string
---@field macos? string
---@field windows? string

---@class ToolOptions
---@field version? string Cargo-style SemVer requirement for --version.
---@field install? string|ToolInstall Hint printed on failure.
---@field check? fun():boolean Replaces PATH lookup. Cannot be combined with version.

---Declare a tool to check only with bk --doctor.
---@param name string
---@param options? ToolOptions
function tool(name, options) end

---Define a new task. Unknown fields raise an error. The definition table is left intact.
---@param name string
---@param definition string|Task|function
function task(name, definition) end

---Define an alias for another task
---@param name string
---@param target string
function alias(name, target) end

---@class ShFile
---@field file PathLike Relative paths resolve from the command's working directory.
---@field append? boolean Append instead of truncating. Only for output files.

---An asynchronous child belongs to its caller. Returning joins outstanding
---children and raises any child errors not observed with wait().
---@class TaskHandle
local TaskHandle = {}

---@return boolean
function TaskHandle:is_running() end

---Raises on failure unless sh used check=false. Stopped tasks return nil.
---@return ShResult? result Only sh returns a result table.
function TaskHandle:wait() end

---Cancel the task and its children.
function TaskHandle:stop() end

---Stop and start again with the same arguments.
function TaskHandle:restart() end

---Queue raw bytes for shell stdin or one message for a Lua task.
---@param message string No newline is added.
function TaskHandle:send(message) end

---Suspend until a message arrives or a child exits.
---@return string? message nil on child exit. Recheck is_running().
function receive() end

---@class ShOptions
---@field async? boolean Return a TaskHandle immediately. Defaults to false.
---@field cwd? PathLike Relative to the taskfile root.
---@field env? table<string, string|false> Set a variable or remove it with false.
---@field inherit_env? boolean Inherit the process and dotenv environment. Defaults to true.
---@field check? boolean Raise on failure. Defaults to true. Invalid options always raise.
---@field timeout? number Positive seconds, including fractions. Stops the process tree.
---@field input? string Bytes to send to stdin. Cannot be combined with stdin.
---@field capture? boolean Capture both output streams. Cannot be combined with stdout or stderr.
---@field stdin? "inherit"|"null"|"pipe"|ShFile Use "pipe" with async=true for send().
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
---@param command string|PathLike[]
---@param options? ShOptions
---@return ShResult|TaskHandle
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
---@param options? {async?: boolean} Set async=true to start a child.
---@return TaskHandle? handle Only returned for asynchronous calls.
function run(name, args, options) end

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

---@class JsonOptions
---@field pretty? boolean Indent nested values. Defaults to false.

---Use json.null to preserve null fields and array elements.
---@class Json
---@field null lightuserdata
json = {}

---Create an empty array. An unmarked empty table encodes as an object.
---@return any[]
function json.array() end

---Decode a JSON string. Arrays remain arrays when emptied.
---@param text string
---@return any
function json.decode(text) end

---Encode a scalar, a dense one-based array or a string-keyed object.
---Mixed tables, cycles and non-finite numbers raise errors.
---@param value any
---@param options? JsonOptions
---@return string
function json.encode(value, options) end

---@alias PathLike string|Path
---@alias PathIterator fun(): Path?

---@class FileStat
---@field size integer Bytes
---@field modified number Seconds since the Unix epoch
---@field is_file boolean
---@field is_dir boolean
---@field is_symlink boolean

---@class MkdirOptions
---@field parents? boolean Create missing parents.
---@field exist_ok? boolean Accept an existing directory.

---@class CopyOptions
---@field recursive? boolean Required for directories. Links and special files raise errors.

---@class RemoveOptions
---@field recursive? boolean Allow removal of nonempty directories except the working directory and its ancestors.
---@field missing_ok? boolean Ignore missing paths.

---An immutable path. Join components with / and use tostring() for the native spelling.
---Relative paths use the taskfile root when accessed.
---@class Path
---@operator div(PathLike): Path
---@field name string
---@field stem string
---@field extension string Includes the leading dot, or empty if absent.
---@field parent Path
---@field parts string[]
local Path = {}

---@param name string
---@return Path
function Path:with_name(name) end

---An empty string removes the extension.
---@param extension string
---@return Path
function Path:with_extension(extension) end

---Remove the given prefix without accessing the filesystem.
---@param base PathLike
---@return Path
function Path:relative_to(base) end

---@return boolean
function Path:is_absolute() end

---@return Path
function Path:absolute() end

---Resolve an existing path, following symbolic links.
---@return Path
function Path:resolve() end

---Match files relative to this directory. Results include this directory's prefix.
---@param patterns PathLike|PathLike[] Prefix exclusions with !.
---@return PathIterator
function Path:glob(patterns) end

---File operations raise on failure. Paths captured by cached tasks are hashed by
---value. Declare file contents separately in cache.inputs.
fs = {}

---@param path PathLike
---@return Path
function fs.path(path) end

---@return Path
function fs.cwd() end

---Iterate over matching files in sorted traversal order without following symlinks.
---@param patterns PathLike|PathLike[] Relative globs. Prefix exclusions with !.
---@return PathIterator
function fs.glob(patterns) end

---@param path PathLike
---@return boolean
function fs.exists(path) end

---@param path PathLike
---@return boolean
function fs.is_file(path) end

---@param path PathLike
---@return boolean
function fs.is_dir(path) end

---@param path PathLike
---@return boolean
function fs.is_symlink(path) end

---Inspect the entry itself, including symbolic links.
---@param path PathLike
---@return FileStat
function fs.stat(path) end

---@param path PathLike
---@return string bytes
function fs.read(path) end

---@param path PathLike
---@param data string
function fs.write(path, data) end

---@param path PathLike
---@param data string
function fs.append(path, data) end

---@param path PathLike
function fs.touch(path) end

---@param path PathLike
---@param options? MkdirOptions
function fs.mkdir(path, options) end

---@param source PathLike
---@param destination PathLike
---@param options? CopyOptions
function fs.copy(source, destination, options) end

---@param source PathLike
---@param destination PathLike
function fs.rename(source, destination) end

---@param path PathLike
---@param options? RemoveOptions
function fs.remove(path, options) end

---Iterate over immediate children in name order.
---@param path PathLike
---@return PathIterator
function fs.list(path) end

---Iterate over descendants in sorted depth-first order without following symlinks.
---@param path PathLike
---@return PathIterator
function fs.walk(path) end

Path.exists = fs.exists
Path.is_file = fs.is_file
Path.is_dir = fs.is_dir
Path.is_symlink = fs.is_symlink
Path.stat = fs.stat
Path.read = fs.read
Path.write = fs.write
Path.append = fs.append
Path.touch = fs.touch
Path.mkdir = fs.mkdir
Path.copy = fs.copy
Path.rename = fs.rename
Path.remove = fs.remove
Path.list = fs.list
Path.walk = fs.walk
