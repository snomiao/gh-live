//! The snapshot+stream join loop.
//!
//! Lane G. `run(transport, wake, clock, out, cfg)` from spec 2.3: owns the debounce, settle, poll, reconnect and
//! termination logic, and builds its own current-thread tokio runtime (the wake source is a channel so tests script
//! it without a network; time is tokio's, so tests pause it). `spawn_stream` feeds the channel from the hub.
//! The skeleton has the signatures; `run` falls back before printing anything.

use crate::compat::types::{Clock, Config, Fallback, Reason, Res, Transport, WakeMsg};
use crate::hubstream::Hub;
use std::io::Write;
use tokio::sync::mpsc;

/// Run a follow or watch to its end and return the exit code (0 ok, 1 failure, 2 Ctrl-C, 8 pending, 124 timeout).
/// `Err(Fallback)` only before the first byte is printed, so the caller can exec gh instead.
/// Skeleton stub: `Fallback(Todo)`.
pub fn run(transport: &dyn Transport, wake: mpsc::Receiver<WakeMsg>, clock: &dyn Clock, out: &mut dyn Write, cfg: Config) -> Res<i32> {
    let _ = (transport, wake, clock, out, cfg);
    Err(Fallback(Reason::Todo("live::join::run")))
}

/// Connect to the hub (`hubstream::session_with`, `touch = true`) from inside a tokio runtime and forward its frames
/// as `WakeMsg`s: `Hello`, `Event`, and `Closed` when the connection ends or is unauthorized. Lane G may change this
/// signature (for example to take reconnect `since` commands back from `run`). Skeleton stub: a channel that is
/// already closed, which `run` must treat as "hub unavailable".
pub fn spawn_stream(hub: Hub, since: u64) -> mpsc::Receiver<WakeMsg> {
    let _ = (hub, since);
    let (_tx, rx) = mpsc::channel(1);
    rx
}
