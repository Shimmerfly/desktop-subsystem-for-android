//! The compositor's use of the local API for tasks: it watches the guest's tasks, asks the
//! guest to end a task whose window the user closed, and passes on the pointer and key input in
//! the task windows.
//!
//! None of these parts names a window, so all run against the in-memory transport in tests.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::compositor::resize_queue::{DrawnFrames, ResizeQueue};
use dsa_host_core::compositor::task_watch::{follow_tasks, next_batch, send_request, TaskFeed};
use dsa_host_core::compositor::window_tasks::WindowTasks;
use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::input::InputEvent;
use dsa_host_core::input_relay::InputRelay;
use dsa_host_core::tasks::TaskRequest;
use dsa_transport::Connector;

use super::hosts::ManagerEvent;
use super::log::{note, trace_stage, CompositorLogger};
use dsa_host_core::resize_trace::{millis, REQUEST_END_STAGE, REQUEST_STAGE};

/// The build the compositor names itself by on the local API.
const BUILD: &str = "dsa-wm";

/// How long the compositor waits for the service to answer.
const ANSWER: Duration = Duration::from_secs(2);

/// How long the watch waits before trying the service again.
const RETRY: Duration = Duration::from_millis(500);

/// How often the watch looks at `stop` while no task changes.
const POLL: Duration = Duration::from_millis(200);

/// How long the input waits before trying the service again. Input that arrives meanwhile
/// is dropped rather than held, so a press is never delivered long after it happened.
const INPUT_RETRY: Duration = Duration::from_millis(500);

/// Watches the guest's tasks until `stop` is set, handing every change to `deliver`.
///
/// Each new watch begins with [`ManagerEvent::Sync`], so the windows match the tasks there are
/// then. When the service cannot be reached, [`ManagerEvent::Lost`] is delivered once, and the
/// watch tries again. It ends early when `deliver` returns false.
pub fn watch(
    mut connector: Box<dyn Connector>,
    mut deliver: impl FnMut(ManagerEvent) -> bool,
    stop: Arc<AtomicBool>,
    logger: Option<Arc<CompositorLogger>>,
) {
    follow_tasks(
        || {
            HostApiClient::connect(&mut *connector, BUILD, ANSWER)
                .and_then(|client| client.watch_tasks())
                .map_err(|error| error.to_string())
        },
        |feed| {
            deliver(match feed {
                TaskFeed::Sync(tasks) => ManagerEvent::Sync(tasks),
                TaskFeed::Task(event) => ManagerEvent::Task(event),
                TaskFeed::Lost => ManagerEvent::Lost,
            })
        },
        &stop,
        RETRY,
        POLL,
        &|line| note(logger.as_deref(), line),
    );
}

/// Sends each request to the guest until `requests` closes. A close that does not reach
/// the guest is handed to `deliver` as [`ManagerEvent::CloseFailed`], so its window opens again.
///
/// Requests that queued up while the last one was on its way are folded together first
/// ([`ResizeQueue`]): during a live resize only each task's latest size is sent, never the
/// sizes it passed through. A size of a drag also waits until the app has drawn the size sent
/// before it (`ResizeQueue`), so an app slower than the drag is never handed a new size before
/// it has drawn the last; the size that ends the drag is never held back.
pub fn serve_requests(
    mut connector: Box<dyn Connector>,
    requests: Receiver<TaskRequest>,
    mut deliver: impl FnMut(ManagerEvent) -> bool,
    drawn: DrawnFrames,
    logger: Option<Arc<CompositorLogger>>,
) {
    let mut client: Option<HostApiClient> = None;
    let mut queue = ResizeQueue::new(drawn);
    loop {
        let before = queue.held().to_vec();
        let Some(incoming) = next_batch(&requests, !before.is_empty()) else {
            break;
        };
        let go = queue.step(incoming, Instant::now());
        for request in queue.held() {
            if let TaskRequest::Resize {
                task_id,
                width,
                height,
                ..
            } = request
            {
                // Once per size held: the next pass carries the same request.
                if !before.contains(request) {
                    trace_stage(
                        logger.as_deref(),
                        *task_id,
                        "wm.request_held",
                        (*width, *height),
                        "waiting for the app to draw the size before",
                    );
                }
            }
        }
        for request in go {
            let started = Instant::now();
            let outcome = send_request(&mut client, &request, || {
                HostApiClient::connect(&mut *connector, BUILD, ANSWER)
                    .map_err(|error| error.to_string())
            });
            if let TaskRequest::Resize {
                task_id,
                width,
                height,
                live,
            } = &request
            {
                // A stage is logged once per size in a row, so the size that ends a drag or
                // reconfigures a task (not live) has a stage of its own: it is most often the
                // size the last live request already asked for, and was left out of the log.
                let stage = if *live {
                    REQUEST_STAGE
                } else {
                    REQUEST_END_STAGE
                };
                trace_stage(
                    logger.as_deref(),
                    *task_id,
                    stage,
                    (*width, *height),
                    &format!(
                        "live={live} sent={} took={}",
                        outcome.is_ok(),
                        millis(started.elapsed())
                    ),
                );
            }
            if let Err(why) = outcome {
                note(
                    logger.as_deref(),
                    &format!("could not ask Android to {}: {why}", request.describe()),
                );
                if let TaskRequest::Close { task_id } = request {
                    if !deliver(ManagerEvent::CloseFailed(task_id)) {
                        return;
                    }
                }
            }
        }
    }
}

/// Passes every pointer and key event from the task windows to the guest until `events`
/// closes.
///
/// The events go on one connection that streams input, so none waits for an answer. When
/// the service cannot be reached, the events are dropped and the connection is tried again
/// after a short wait; a connection that breaks is made again at once, for the same event.
pub fn serve_input(
    connector: Box<dyn Connector>,
    events: Receiver<InputEvent>,
    logger: Option<Arc<CompositorLogger>>,
) {
    serve_window_input(connector, events, WindowTasks::new(), logger)
}

/// [`serve_input`] for a window host's windows, which name the task each window opened for:
/// each event goes to the task its window shows now, as `tasks` says, which is another task
/// once one took the window over after a GPU reset.
pub fn serve_window_input(
    mut connector: Box<dyn Connector>,
    events: Receiver<InputEvent>,
    tasks: WindowTasks,
    logger: Option<Arc<CompositorLogger>>,
) {
    crate::scheduling::raise_this_thread();
    let mut relay = InputRelay::new(INPUT_RETRY);
    while let Ok(event) = events.recv() {
        let event = tasks.input(event);
        let connect = || {
            HostApiClient::connect(&mut *connector, BUILD, ANSWER)
                .and_then(|client| client.stream_input())
                .map_err(|error| error.to_string())
        };
        if let Some(error) = relay.send(&event, Instant::now(), connect) {
            note(
                logger.as_deref(),
                &format!("input cannot reach Android: {error}"),
            );
        }
    }
}
