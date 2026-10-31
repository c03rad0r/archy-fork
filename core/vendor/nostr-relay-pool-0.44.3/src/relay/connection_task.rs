// Copyright (c) 2023-2025 Rust Nostr Developers
// Distributed under the MIT software license

//! Native connection-task ownership only; not a pool-wide shutdown receipt.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use async_utility::task;
use tokio::task::JoinHandle;

#[derive(Debug, Default)]
struct State {
    enabled: bool,
    spawned: bool,
    closed: bool,
    failed: bool,
    handle: Option<JoinHandle<()>>,
}

impl State {
    // Only consume a handle after polling its actual completion. In particular,
    // `running == false`, status, notification queues and disconnect are not joins.
    fn poll_join(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), task::Error>> {
        if let Some(handle) = self.handle.as_mut() {
            match Pin::new(handle).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => {
                    self.failed |= result.is_err();
                    self.handle = None;
                }
            }
        }
        Poll::Ready(if self.failed { Err(task::Error::JoinError) } else { Ok(()) })
    }
}

#[derive(Debug, Default)]
pub(super) struct ConnectionTask {
    state: Mutex<State>,
    // Serialize waiters, not producers. A cancelled waiter releases this lock
    // without taking/dropping the stored JoinHandle or losing its failure.
    join_gate: tokio::sync::Mutex<()>,
}

impl ConnectionTask {
    // Opt in before the first spawn. Do not retrofit ownership onto an already
    // detached task, and leave the SDK's ordinary reconnect/wake behavior alone.
    pub(super) fn enable(&self) -> bool {
        let mut state = self.state.lock().expect("connection owner poisoned");
        if state.spawned || state.closed { return false; }
        state.enabled = true;
        true
    }

    pub(super) fn spawn<F>(&self, future: F) -> bool
    where F: Future<Output = ()> + Send + 'static {
        let mut state = self.state.lock().expect("connection owner poisoned");
        if state.closed || state.failed { return false; }
        if !state.enabled {
            state.spawned = true;
            // Existing, explicitly UNOWNED SDK mode. It cannot issue a join receipt.
            drop(task::spawn(future));
            return true;
        }
        // Dedicated one-shot mode: one generation, including its reconnect loop.
        // No wake/restart generation can overwrite even a completed handle.
        if state.spawned { return false; }
        state.spawned = true;
        // Preserve async-utility's runtime selection; don't substitute tokio::spawn.
        let task::JoinHandle::Tokio(handle) = task::spawn(future);
        state.handle = Some(handle);
        true
    }

    pub(super) fn close(&self) {
        self.state.lock().expect("connection owner poisoned").closed = true;
    }

    pub(super) async fn close_and_join(&self) -> Result<(), task::Error> {
        self.close();
        let _waiter = self.join_gate.lock().await;
        if !self.state.lock().expect("connection owner poisoned").enabled {
            return Err(task::Error::JoinError);
        }
        poll_fn(|cx| self.state.lock().expect("connection owner poisoned").poll_join(cx)).await
    }
}

#[cfg(test)]
#[path = "connection_task_tests.rs"]
mod tests;
