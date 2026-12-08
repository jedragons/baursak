use std::{
    io,
    process::{ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use mlua::{
    AnyUserData, Function, IntoLuaMulti as _, Lua, LuaString, MetaMethod, MultiValue, Result,
    Table, UserData, UserDataMethods, Value, Variadic,
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::Mutex,
};

use crate::{shell, taskfile::Taskfile};

const TONUMBER_KEY: &str = "baursak.tonumber";

const MAX_NUMERAL_LEN: usize = 200;

pub fn wrap(lua: &Lua, globals: &Table) -> Result<()> {
    if let Some(tonumber) = globals.get::<Option<Function>>("tonumber")? {
        lua.set_named_registry_value(TONUMBER_KEY, tonumber)?;
    }

    if let Some(io) = globals.get::<Option<Table>>("io")? {
        io.set("popen", lua.create_async_function(popen)?)?;

        if let Some(original) = io.get::<Option<Function>>("type")? {
            io.set("type", wrap_io_type(lua, original)?)?;
        }
        if let Some(original) = io.get::<Option<Function>>("close")? {
            io.set("close", wrap_io_close(lua, original)?)?;
        }
    }

    if let Some(os) = globals.get::<Option<Table>>("os")? {
        os.set("execute", lua.create_async_function(execute)?)?;
    }

    Ok(())
}

async fn execute(lua: Lua, cmd: Option<LuaString>) -> Result<MultiValue> {
    let Some(cmd) = cmd else {
        return true.into_lua_multi(&lua);
    };
    let cwd = Taskfile::get(&lua).working_dir(&lua);
    let cmd = cmd.to_str()?.to_string();

    let mut command = shell::shell_command(&cmd).await;
    match command.current_dir(cwd).status().await {
        Ok(status) => exec_result(&lua, status),
        Err(e) => io_error(&lua, e),
    }
}

async fn popen(lua: Lua, (prog, mode): (LuaString, Option<LuaString>)) -> Result<MultiValue> {
    let cwd = Taskfile::get(&lua).working_dir(&lua);
    let prog = prog.to_str()?.to_string();
    let readable = match mode.as_ref().map(|m| m.as_bytes()).as_deref() {
        None | Some(b"r") => true,
        Some(b"w") => false,
        Some(_) => {
            return Err(mlua::Error::runtime(
                "bad argument #2 to 'popen' (invalid mode)",
            ));
        }
    };

    let mut command = shell::shell_command(&prog).await;
    command.current_dir(cwd);
    if readable {
        command.stdout(Stdio::piped());
    } else {
        command.stdin(Stdio::piped());
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return io_error(&lua, e),
    };

    let pipe = Pipe {
        reader: child.stdout.take().map(BufReader::new),
        writer: child.stdin.take(),
        child,
    };
    let file = ProcessFile {
        pipe: Arc::new(Mutex::new(pipe)),
        closed: Arc::new(AtomicBool::new(false)),
    };

    lua.create_userdata(file)?.into_lua_multi(&lua)
}

fn wrap_io_type(lua: &Lua, original: Function) -> Result<Function> {
    lua.create_function(move |lua, value: Value| {
        if let Value::UserData(ud) = &value
            && let Ok(file) = ud.borrow::<ProcessFile>()
        {
            let kind = if file.is_closed() {
                "closed file"
            } else {
                "file"
            };
            return kind.into_lua_multi(lua);
        }
        original.call::<MultiValue>(value)
    })
}

fn wrap_io_close(lua: &Lua, original: Function) -> Result<Function> {
    lua.create_async_function(move |lua, args: MultiValue| {
        let original = original.clone();
        async move {
            if let Some(Value::UserData(ud)) = args.front()
                && ud.is::<ProcessFile>()
            {
                let file = ProcessFile::from_userdata(ud)?;
                return file.close(&lua).await;
            }
            original.call::<MultiValue>(args)
        }
    })
}

struct Pipe {
    child: Child,
    reader: Option<BufReader<ChildStdout>>,
    writer: Option<ChildStdin>,
}

#[derive(Clone)]
struct ProcessFile {
    pipe: Arc<Mutex<Pipe>>,
    closed: Arc<AtomicBool>,
}

impl ProcessFile {
    fn from_userdata(ud: &AnyUserData) -> Result<Self> {
        Ok(ud.borrow::<Self>()?.clone())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn open(ud: &AnyUserData) -> Result<Self> {
        let file = Self::from_userdata(ud)?;
        if file.is_closed() {
            return Err(mlua::Error::runtime("attempt to use a closed file"));
        }
        Ok(file)
    }

    async fn close(&self, lua: &Lua) -> Result<MultiValue> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Err(mlua::Error::runtime("attempt to use a closed file"));
        }

        let mut pipe = self.pipe.lock().await;
        pipe.reader.take();
        pipe.writer.take();
        match pipe.child.wait().await {
            Ok(status) => exec_result(lua, status),
            Err(e) => io_error(lua, e),
        }
    }
}

impl UserData for ProcessFile {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_async_function(
            "read",
            |lua, (this, formats): (AnyUserData, MultiValue)| async move {
                let file = ProcessFile::open(&this)?;
                let mut pipe = file.pipe.lock().await;
                read_formats(&lua, &mut pipe, formats.into_iter().collect()).await
            },
        );

        methods.add_function(
            "lines",
            |lua, (this, formats): (AnyUserData, MultiValue)| {
                let file = ProcessFile::open(&this)?;
                let formats: Vec<Value> = formats.into_iter().collect();
                lua.create_async_function(move |lua, ()| {
                    let file = file.clone();
                    let formats = formats.clone();
                    async move {
                        if file.is_closed() {
                            return Err(mlua::Error::runtime("file is already closed"));
                        }
                        let mut pipe = file.pipe.lock().await;
                        let results = read_formats(&lua, &mut pipe, formats).await?;
                        if results.front().is_none_or(Value::is_nil) {
                            if let Some(Value::String(msg)) = results.get(1) {
                                return Err(mlua::Error::runtime(msg.to_string_lossy()));
                            }
                            return Ok(MultiValue::new());
                        }
                        Ok(results)
                    }
                })
            },
        );

        methods.add_async_function(
            "write",
            |lua, (this, args): (AnyUserData, Variadic<Value>)| async move {
                let file = ProcessFile::open(&this)?;
                let mut chunks = Vec::with_capacity(args.len());
                for (i, arg) in args.into_iter().enumerate() {
                    match &arg {
                        Value::String(s) => chunks.push(s.as_bytes().to_vec()),
                        Value::Integer(_) | Value::Number(_) => {
                            let s = lua.coerce_string(arg)?.expect("numbers coerce to strings");
                            chunks.push(s.as_bytes().to_vec());
                        }
                        other => {
                            return Err(mlua::Error::runtime(format!(
                                "bad argument #{} to 'write' (string expected, got {})",
                                i + 1,
                                other.type_name()
                            )));
                        }
                    }
                }

                let mut pipe = file.pipe.lock().await;
                let Some(writer) = pipe.writer.as_mut() else {
                    return bad_file_descriptor(&lua);
                };
                for chunk in chunks {
                    if let Err(e) = writer.write_all(&chunk).await {
                        return io_error(&lua, e);
                    }
                }
                Value::UserData(this).into_lua_multi(&lua)
            },
        );

        methods.add_async_function("flush", |lua, this: AnyUserData| async move {
            let file = ProcessFile::open(&this)?;
            let mut pipe = file.pipe.lock().await;
            if let Some(writer) = pipe.writer.as_mut()
                && let Err(e) = writer.flush().await
            {
                return io_error(&lua, e);
            }
            true.into_lua_multi(&lua)
        });

        methods.add_async_function("close", |lua, this: AnyUserData| async move {
            ProcessFile::from_userdata(&this)?.close(&lua).await
        });

        methods.add_function("seek", |lua, (this, _): (AnyUserData, MultiValue)| {
            ProcessFile::open(&this)?;
            (Value::Nil, "Illegal seek", 29).into_lua_multi(lua)
        });

        methods.add_function("setvbuf", |lua, (this, _): (AnyUserData, MultiValue)| {
            ProcessFile::open(&this)?;
            true.into_lua_multi(lua)
        });

        methods.add_async_meta_function(
            MetaMethod::Close,
            |lua, (this, _): (AnyUserData, MultiValue)| async move {
                let file = ProcessFile::from_userdata(&this)?;
                if !file.is_closed() {
                    file.close(&lua).await?;
                }
                Ok(())
            },
        );

        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(if this.is_closed() {
                "file (closed)".to_string()
            } else {
                format!("file ({:p})", Arc::as_ptr(&this.pipe))
            })
        });
    }
}

async fn read_formats(lua: &Lua, pipe: &mut Pipe, formats: Vec<Value>) -> Result<MultiValue> {
    let Some(reader) = pipe.reader.as_mut() else {
        return bad_file_descriptor(lua);
    };

    let formats = if formats.is_empty() {
        vec![Value::String(lua.create_string("l")?)]
    } else {
        formats
    };

    let mut results = MultiValue::new();
    for (i, format) in formats.iter().enumerate() {
        let result = match format {
            Value::Integer(n) => read_count(lua, reader, *n as u64).await,
            Value::Number(n) => {
                if n.fract() != 0.0 || *n < i64::MIN as f64 || *n >= 2f64.powi(63) {
                    return Err(mlua::Error::runtime(format!(
                        "bad argument #{} to 'read' (number has no integer representation)",
                        i + 1
                    )));
                }
                read_count(lua, reader, *n as i64 as u64).await
            }
            Value::String(s) => {
                let bytes = s.as_bytes();
                let format = bytes.strip_prefix(b"*").unwrap_or(&bytes);
                match format.first() {
                    Some(b'n') => read_number(lua, reader).await,
                    Some(b'l') => read_line(lua, reader, false).await,
                    Some(b'L') => read_line(lua, reader, true).await,
                    Some(b'a') => read_all(lua, reader).await,
                    _ => return Err(invalid_format(i)),
                }
            }
            _ => return Err(invalid_format(i)),
        };

        match result {
            Ok(value) => {
                let stop = value.is_nil();
                results.push_back(value);
                if stop {
                    break;
                }
            }
            Err(ReadError::Io(e)) => return io_error(lua, e),
            Err(ReadError::Lua(e)) => return Err(e),
        }
    }

    Ok(results)
}

enum ReadError {
    Io(io::Error),
    Lua(mlua::Error),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<mlua::Error> for ReadError {
    fn from(e: mlua::Error) -> Self {
        Self::Lua(e)
    }
}

type Reader = BufReader<ChildStdout>;

fn invalid_format(i: usize) -> mlua::Error {
    mlua::Error::runtime(format!(
        "bad argument #{} to 'read' (invalid format)",
        i + 1
    ))
}

async fn read_line(
    lua: &Lua,
    reader: &mut Reader,
    keep_newline: bool,
) -> std::result::Result<Value, ReadError> {
    let mut buf = Vec::new();
    if reader.read_until(b'\n', &mut buf).await? == 0 {
        return Ok(Value::Nil);
    }
    if !keep_newline && buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(Value::String(lua.create_string(&buf)?))
}

async fn read_all(lua: &Lua, reader: &mut Reader) -> std::result::Result<Value, ReadError> {
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).await?;
    Ok(Value::String(lua.create_string(&buf)?))
}

async fn read_count(
    lua: &Lua,
    reader: &mut Reader,
    count: u64,
) -> std::result::Result<Value, ReadError> {
    if count == 0 {
        let at_eof = reader.fill_buf().await?.is_empty();
        return Ok(if at_eof {
            Value::Nil
        } else {
            Value::String(lua.create_string("")?)
        });
    }

    let mut buf = Vec::new();
    (&mut *reader).take(count).read_to_end(&mut buf).await?;
    if buf.is_empty() {
        return Ok(Value::Nil);
    }
    Ok(Value::String(lua.create_string(&buf)?))
}

async fn read_number(lua: &Lua, reader: &mut Reader) -> std::result::Result<Value, ReadError> {
    let mut numeral = Numeral {
        reader,
        buf: Vec::new(),
    };

    while numeral
        .peek()
        .await?
        .is_some_and(|c| c.is_ascii_whitespace())
    {
        numeral.reader.consume(1);
    }

    numeral.accept(b"-+").await?;
    let mut count = 0;
    let mut hex = false;
    if numeral.accept(b"00").await? {
        if numeral.accept(b"xX").await? {
            hex = true;
        } else {
            count = 1;
        }
    }
    count += numeral.digits(hex).await?;
    if numeral.accept(b"..").await? {
        count += numeral.digits(hex).await?;
    }
    if count > 0 && numeral.accept(if hex { b"pP" } else { b"eE" }).await? {
        numeral.accept(b"-+").await?;
        numeral.digits(false).await?;
    }

    if numeral.buf.len() >= MAX_NUMERAL_LEN {
        return Ok(Value::Nil);
    }

    let tonumber: Function = lua.named_registry_value(TONUMBER_KEY)?;
    let text = lua.create_string(&numeral.buf)?;
    Ok(tonumber.call::<Value>(text)?)
}

struct Numeral<'a> {
    reader: &'a mut Reader,
    buf: Vec<u8>,
}

impl Numeral<'_> {
    async fn peek(&mut self) -> io::Result<Option<u8>> {
        Ok(self.reader.fill_buf().await?.first().copied())
    }

    async fn accept(&mut self, set: &[u8; 2]) -> io::Result<bool> {
        match self.peek().await? {
            Some(c) if set.contains(&c) && self.buf.len() < MAX_NUMERAL_LEN => {
                self.buf.push(c);
                self.reader.consume(1);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn digits(&mut self, hex: bool) -> io::Result<usize> {
        let mut count = 0;
        while let Some(c) = self.peek().await?
            && (if hex {
                c.is_ascii_hexdigit()
            } else {
                c.is_ascii_digit()
            })
            && self.buf.len() < MAX_NUMERAL_LEN
        {
            self.buf.push(c);
            self.reader.consume(1);
            count += 1;
        }
        Ok(count)
    }
}

fn exec_result(lua: &Lua, status: ExitStatus) -> Result<MultiValue> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return (Value::Nil, "signal", signal).into_lua_multi(lua);
        }
    }

    let code = status.code().unwrap_or(-1);
    let ok = if code == 0 {
        Value::Boolean(true)
    } else {
        Value::Nil
    };
    (ok, "exit", code).into_lua_multi(lua)
}

fn io_error(lua: &Lua, error: io::Error) -> Result<MultiValue> {
    let errno = error.raw_os_error().unwrap_or(0);
    let message = error.to_string();
    let message = match message.rfind(" (os error ") {
        Some(i) => &message[..i],
        None => &message,
    };
    (Value::Nil, message, errno).into_lua_multi(lua)
}

fn bad_file_descriptor(lua: &Lua) -> Result<MultiValue> {
    (Value::Nil, "Bad file descriptor", 9).into_lua_multi(lua)
}
