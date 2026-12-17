//! Poll children alongside the owning Lua coroutine. Keeping their futures
//! here preserves the parent's cache lock, wait graph and watch session.
//! Lua only holds weak references so a saved handle cannot retain the VM.
use std::{
    cell::RefCell,
    sync::{Arc, Mutex, Weak},
    task::Poll,
};

use futures::{future::BoxFuture, future::poll_fn};
use mlua::{Error, Lua, Result, UserData, UserDataMethods, Value};
use tokio::{io::AsyncWriteExt, process::ChildStdin, sync::mpsc};

use crate::{cache::Scope, watch::process};

pub type Inbox = mpsc::UnboundedReceiver<Vec<u8>>;
type Action = Box<dyn Fn(Option<Inbox>) -> BoxFuture<'static, Result<Value>> + Send + Sync>;

tokio::task_local! {
    static FAMILY: RefCell<Family>;
}

#[derive(Default)]
struct Family {
    children: Vec<Arc<Mutex<Job>>>,
    inbox: Option<Inbox>,
}

struct Job {
    action: Action,
    messages: Option<mpsc::UnboundedSender<Vec<u8>>>,
    future: Option<BoxFuture<'static, Result<Value>>>,
    result: Option<Result<Value>>,
    observed: bool,
    exit_pending: bool,
}

#[derive(Clone)]
pub struct Handle(Weak<Mutex<Job>>);

impl Job {
    fn start(&mut self, pipe: bool) {
        let inbox = pipe.then(|| {
            let (sender, receiver) = mpsc::unbounded_channel();
            self.messages = Some(sender);
            receiver
        });

        self.future = Some(Box::pin(process::managed((self.action)(inbox))));
        self.result = None;
        self.observed = false;
        self.exit_pending = false;
    }
}

pub fn start(
    pipe: bool,
    action: impl Fn(Option<Inbox>) -> BoxFuture<'static, Result<Value>> + Send + Sync + 'static,
) -> Handle {
    let mut job = Job {
        action: Box::new(action),
        messages: None,
        future: None,
        result: None,
        observed: false,
        exit_pending: false,
    };
    job.start(pipe);

    let job = Arc::new(Mutex::new(job));
    let handle = Handle(Arc::downgrade(&job));
    FAMILY.with(|family| family.borrow_mut().children.push(job));
    handle
}

impl Handle {
    fn job(&self) -> Result<Arc<Mutex<Job>>> {
        self.0
            .upgrade()
            .ok_or_else(|| Error::runtime("task handle expired"))
    }

    pub fn running(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|job| job.lock().unwrap().result.is_none())
    }

    pub async fn wait(&self) -> Result<Value> {
        let job = self.job()?;
        poll_fn(|_| {
            let mut job = job.lock().unwrap();
            let Some(result) = job.result.clone() else {
                if job.future.is_none() {
                    return Poll::Ready(Err(Error::runtime("cannot wait on own task")));
                }
                return Poll::Pending;
            };
            job.observed = true;
            job.exit_pending = false;
            Poll::Ready(result)
        })
        .await
    }

    pub async fn stop(&self) -> Result<()> {
        let job = self.job()?;
        let future = {
            let mut job = job.lock().unwrap();
            if job.result.is_some() {
                return Ok(());
            }
            let future = job
                .future
                .take()
                .ok_or_else(|| Error::runtime("cannot stop own task"))?;
            job.result = Some(Ok(Value::Nil));
            future
        };

        drop(future);
        Scope::record(None);
        process::reap().await?;
        Ok(())
    }

    pub async fn restart(&self) -> Result<()> {
        self.stop().await?;
        Scope::record(None);
        let job = self.job()?;
        let mut job = job.lock().unwrap();
        let pipe = job.messages.is_some();
        job.start(pipe);
        Ok(())
    }
}

impl UserData for Handle {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("is_running", |_, this, ()| Ok(this.running()));
        methods.add_async_method("wait", |_, this, ()| async move { this.wait().await });
        methods.add_async_method("stop", |_, this, ()| async move { this.stop().await });
        methods.add_async_method("restart", |_, this, ()| async move { this.restart().await });
        methods.add_method("send", |_, this, message: mlua::LuaString| {
            let job = this.job()?;
            let job = job.lock().unwrap();
            let sender = job
                .messages
                .as_ref()
                .ok_or_else(|| Error::runtime("send requires stdin='pipe'"))?;
            sender
                .send(message.as_bytes().to_vec())
                .map_err(|_| Error::runtime("task is no longer receiving messages"))
        });
    }
}

pub async fn receive(lua: Lua, (): ()) -> Result<Option<mlua::LuaString>> {
    // Runtime messages and exit ordering are not part of a cache key.
    Scope::record(None);
    poll_fn(|cx| {
        FAMILY.with(|family| {
            let mut family = family.borrow_mut();
            // Latch completion across the last is_running() check. A wait
            // consumes that child's notification, so it cannot hide a later message.
            let mut running = false;
            let mut exited = false;
            for child in &family.children {
                let mut child = child.lock().unwrap();
                running |= child.result.is_none();
                exited |= std::mem::take(&mut child.exit_pending);
            }
            if exited {
                return Poll::Ready(Ok(None));
            }

            if let Some(inbox) = &mut family.inbox {
                return inbox
                    .poll_recv(cx)
                    .map(|message| message.map(|bytes| lua.create_string(bytes)).transpose());
            }
            if running {
                Poll::Pending
            } else {
                Poll::Ready(Err(Error::runtime(
                    "receive requires a sender or running child",
                )))
            }
        })
    })
    .await
}

pub async fn forward(mut inbox: Inbox, mut stdin: ChildStdin) {
    while let Some(bytes) = inbox.recv().await {
        Scope::record(None);
        if stdin.write_all(&bytes).await.is_err() {
            break;
        }
    }
}

pub async fn scope<T>(inbox: Option<Inbox>, action: impl Future<Output = Result<T>>) -> Result<T> {
    let family = Family {
        inbox,
        ..Family::default()
    };
    let result = FAMILY
        .scope(RefCell::new(family), async {
            tokio::pin!(action);
            let mut output = None;
            poll_fn(|cx| {
                if output.is_none()
                    && let Poll::Ready(value) = action.as_mut().poll(cx)
                {
                    output = Some(value?);
                }

                let children = FAMILY.with(|family| family.borrow().children.clone());
                let mut running = false;
                for child in children {
                    let future = child.lock().unwrap().future.take();
                    if let Some(mut future) = future {
                        match future.as_mut().poll(cx) {
                            Poll::Pending => {
                                child.lock().unwrap().future = Some(future);
                                running = true;
                            }
                            Poll::Ready(result) => {
                                let mut job = child.lock().unwrap();
                                job.result = Some(result);
                                job.exit_pending = true;
                                cx.waker().wake_by_ref();
                            }
                        }
                    }

                    let job = child.lock().unwrap();
                    if output.is_some()
                        && !job.observed
                        && let Some(Err(error)) = &job.result
                    {
                        return Poll::Ready(Err(error.clone()));
                    }
                }

                if !running && let Some(value) = output.take() {
                    return Poll::Ready(Ok(value));
                }
                Poll::Pending
            })
            .await
        })
        .await;

    // A caller can catch this error and keep running indefinitely.
    if result.is_err() {
        process::reap().await?;
    }
    result
}
