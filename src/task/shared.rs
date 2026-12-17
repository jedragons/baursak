//! A Taskfile lives for one invocation (one watch pass). Only declared
//! dependencies share results. Explicit run() calls still execute each time.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use tokio::sync::Mutex as AsyncMutex;

use super::ResolvedArgs;
use crate::{cache::Call, dotenv::EnvironmentAdditions, errors::RunError, taskfile::Taskfile};

type Slot = Arc<AsyncMutex<Vec<Completed>>>;

#[derive(Default)]
pub(crate) struct Shared {
    tasks: Mutex<HashMap<String, Slot>>,
    waits: Mutex<Vec<(String, String)>>,
}

struct Completed {
    args: ResolvedArgs,
    env: EnvironmentAdditions,
    call: Option<Call>,
}

tokio::task_local! {
    static OWNER: String;
}

impl Shared {
    pub async fn run(
        &self,
        file: &Taskfile,
        name: &str,
        target: String,
        dependency: Option<(ResolvedArgs, EnvironmentAdditions)>,
        action: impl Future<Output = Result<Option<Call>, RunError>>,
    ) -> Result<Option<Call>, RunError> {
        // Acquire by canonical name. Explicit cached Lua calls also take
        // this lock because they compete for the same on-disk entry.
        let slot = self
            .tasks
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default()
            .clone();
        let _edge = self.wait_for(name)?;
        let mut completed = slot.lock().await;

        let Some((args, env)) = dependency else {
            return OWNER.scope(name.to_owned(), action).await;
        };

        if let Some(done) = completed
            .iter()
            .find(|done| done.args == args && done.env == env)
        {
            return Ok(done.call.as_ref().map(|call| call.reuse(file, target)));
        }

        let call = OWNER.scope(name.to_owned(), action).await?;
        completed.push(Completed {
            args,
            env,
            call: call.clone(),
        });
        Ok(call)
    }

    // A stack detects direct recursion but not two parallel Lua actions
    // reaching each other through run() and their declared dependencies.
    fn wait_for(&self, name: &str) -> Result<Option<Edge<'_>>, RunError> {
        let Ok(owner) = OWNER.try_with(Clone::clone) else {
            return Ok(None);
        };

        let mut waits = self.waits.lock().unwrap();
        let mut pending = vec![name];
        let mut seen = HashSet::new();
        while let Some(node) = pending.pop() {
            if node == owner {
                return Err(RunError::DependencyCycle(format!(
                    "{owner} -> {name} -> ... -> {owner}"
                )));
            }
            if seen.insert(node) {
                for (from, to) in waits.iter() {
                    if from == node {
                        pending.push(to);
                    }
                }
            }
        }

        let pair = (owner, name.to_owned());
        waits.push(pair.clone());
        Ok(Some(Edge { shared: self, pair }))
    }
}

struct Edge<'a> {
    shared: &'a Shared,
    pair: (String, String),
}

impl Drop for Edge<'_> {
    fn drop(&mut self) {
        let mut waits = self.shared.waits.lock().unwrap();
        let index = waits.iter().position(|pair| pair == &self.pair).unwrap();
        waits.swap_remove(index);
    }
}
