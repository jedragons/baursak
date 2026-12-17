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
    process::{ChildStdin, ChildStdout},
    sync::Mutex,
};

use crate::{
    dotenv::EnvironmentAdditions,
    shell,
    taskfile::Taskfile,
    watch::process::{self, Child},
};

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
        os.set(
            "getenv",
            lua.create_function(|lua, name: String| {
                EnvironmentAdditions::current(lua)?
                    .get(&name)
                    .map(|value| lua.create_string(value.as_encoded_bytes()))
                    .transpose()
            })?,
        )?;
        os.set("execute", lua.create_async_function(execute)?)?;
    }

    Ok(())
}

async fn execute(lua: Lua, cmd: Option<LuaString>) -> Result<MultiValue> {
    let Some(cmd) = cmd else {
        return true.into_lua_multi(&lua);
    };
    let cwd = Taskfile::get(&lua).working_dir(&lua);
    let mut command = shell::shell_command(&cmd.to_str()?, &EnvironmentAdditions::current(&lua)?);
    command.current_dir(cwd);
    let mut child = match process::spawn(command) {
        Ok(child) => child,
        Err(e) => return io_error(&lua, e),
    };
    match child.wait().await {
        Ok(status) => exec_result(&lua, status),
        Err(e) => io_error(&lua, e),
    }
}

async fn popen(lua: Lua, (prog, mode): (LuaString, Option<LuaString>)) -> Result<MultiValue> {
    let cwd = Taskfile::get(&lua).working_dir(&lua);
    let readable = match mode.as_ref().map(|m| m.as_bytes()).as_deref() {
        None | Some(b"r") => true,
        Some(b"w") => false,
        Some(_) => {
            return Err(mlua::Error::runtime(
                "bad argument #2 to 'popen' (invalid mode)",
            ));
        }
    };

    let mut command = shell::shell_command(&prog.to_str()?, &EnvironmentAdditions::current(&lua)?);
    command.current_dir(cwd);
    if readable {
        command.stdout(Stdio::piped());
    } else {
        command.stdin(Stdio::piped());
    }

    let mut child = match process::spawn(command) {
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
                && let Some(file) = ud.borrow::<ProcessFile>().ok().map(|f| f.clone())
            {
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
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn ensure_open(&self) -> Result<()> {
        if self.is_closed() {
            return Err(mlua::Error::runtime("attempt to use a closed file"));
        }
        Ok(())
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
        methods.add_async_method("read", |lua, this, formats: MultiValue| async move {
            this.ensure_open()?;
            let mut pipe = this.pipe.lock().await;
            read_formats(&lua, &mut pipe, formats.into_iter().collect()).await
        });

        methods.add_method("lines", |lua, this, formats: MultiValue| {
            this.ensure_open()?;
            let file = this.clone();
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
        });

        methods.add_async_function(
            "write",
            |lua, (this, args): (AnyUserData, Variadic<Value>)| async move {
                let file = this.borrow::<ProcessFile>()?.clone();
                file.ensure_open()?;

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

        methods.add_async_method("flush", |lua, this, ()| async move {
            this.ensure_open()?;
            let mut pipe = this.pipe.lock().await;
            if let Some(writer) = pipe.writer.as_mut()
                && let Err(e) = writer.flush().await
            {
                return io_error(&lua, e);
            }
            true.into_lua_multi(&lua)
        });

        methods.add_async_method(
            "close",
            |lua, this, ()| async move { this.close(&lua).await },
        );

        methods.add_method("seek", |lua, this, _: MultiValue| {
            this.ensure_open()?;
            (Value::Nil, "Illegal seek", 29).into_lua_multi(lua)
        });

        methods.add_method("setvbuf", |lua, this, _: MultiValue| {
            this.ensure_open()?;
            true.into_lua_multi(lua)
        });

        methods.add_async_meta_method(MetaMethod::Close, |lua, this, _: MultiValue| async move {
            if !this.is_closed() {
                this.close(&lua).await?;
            }
            Ok(())
        });

        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(if this.is_closed() {
                "file (closed)".to_owned()
            } else {
                format!("file ({:p})", Arc::as_ptr(&this.pipe))
            })
        });
    }
}

type Reader = BufReader<ChildStdout>;

enum ReadFormat {
    Number,
    Line { keep_newline: bool },
    All,
    Count(u64),
}

fn parse_format(format: &Value, index: usize) -> Result<ReadFormat> {
    let invalid = || {
        mlua::Error::runtime(format!(
            "bad argument #{} to 'read' (invalid format)",
            index + 1
        ))
    };

    match format {
        Value::Integer(n) => Ok(ReadFormat::Count(*n as u64)),
        Value::Number(n) => {
            if n.fract() != 0.0 || *n < i64::MIN as f64 || *n >= 2f64.powi(63) {
                return Err(mlua::Error::runtime(format!(
                    "bad argument #{} to 'read' (number has no integer representation)",
                    index + 1
                )));
            }
            Ok(ReadFormat::Count(*n as i64 as u64))
        }
        Value::String(s) => {
            let bytes = s.as_bytes();
            let spec = bytes.strip_prefix(b"*").unwrap_or(&bytes);
            match spec.first() {
                Some(b'n') => Ok(ReadFormat::Number),
                Some(b'l') => Ok(ReadFormat::Line {
                    keep_newline: false,
                }),
                Some(b'L') => Ok(ReadFormat::Line { keep_newline: true }),
                Some(b'a') => Ok(ReadFormat::All),
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

async fn read_formats(lua: &Lua, pipe: &mut Pipe, formats: Vec<Value>) -> Result<MultiValue> {
    let Some(reader) = pipe.reader.as_mut() else {
        return bad_file_descriptor(lua);
    };

    let parsed = if formats.is_empty() {
        vec![ReadFormat::Line {
            keep_newline: false,
        }]
    } else {
        formats
            .iter()
            .enumerate()
            .map(|(i, f)| parse_format(f, i))
            .collect::<Result<Vec<_>>>()?
    };

    let mut results = MultiValue::new();
    for format in parsed {
        let value = match format {
            ReadFormat::Number => match read_numeral(reader).await {
                Ok(Some(buf)) => {
                    let tonumber: Function = lua.named_registry_value(TONUMBER_KEY)?;
                    tonumber.call::<Value>(lua.create_string(&buf)?)?
                }
                Ok(None) => Value::Nil,
                Err(e) => return io_error(lua, e),
            },
            format => {
                let bytes = match format {
                    ReadFormat::Line { keep_newline } => read_line(reader, keep_newline).await,
                    ReadFormat::All => read_all(reader).await.map(Some),
                    ReadFormat::Count(n) => read_count(reader, n).await,
                    ReadFormat::Number => unreachable!(),
                };
                match bytes {
                    Ok(Some(buf)) => Value::String(lua.create_string(&buf)?),
                    Ok(None) => Value::Nil,
                    Err(e) => return io_error(lua, e),
                }
            }
        };

        let is_nil = value.is_nil();
        results.push_back(value);
        if is_nil {
            break;
        }
    }

    Ok(results)
}

async fn read_line(reader: &mut Reader, keep_newline: bool) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    if reader.read_until(b'\n', &mut buf).await? == 0 {
        return Ok(None);
    }
    if !keep_newline && buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(Some(buf))
}

async fn read_all(reader: &mut Reader) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).await?;
    Ok(buf)
}

async fn read_count(reader: &mut Reader, count: u64) -> io::Result<Option<Vec<u8>>> {
    if count == 0 {
        let at_eof = reader.fill_buf().await?.is_empty();
        return Ok((!at_eof).then(Vec::new));
    }

    let mut buf = Vec::new();
    (&mut *reader).take(count).read_to_end(&mut buf).await?;
    Ok((!buf.is_empty()).then_some(buf))
}

async fn read_numeral(reader: &mut Reader) -> io::Result<Option<Vec<u8>>> {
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

    Ok((numeral.buf.len() < MAX_NUMERAL_LEN).then_some(numeral.buf))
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
    let message = message
        .rsplit_once(" (os error ")
        .map_or(message.as_str(), |(m, _)| m);
    (Value::Nil, message, errno).into_lua_multi(lua)
}

fn bad_file_descriptor(lua: &Lua) -> Result<MultiValue> {
    (Value::Nil, "Bad file descriptor", 9).into_lua_multi(lua)
}
