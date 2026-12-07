//! Platform-neutral graphics stream bookkeeping, renderer interfaces, and the rules for
//! task windows.
//!
//! The compositor receives guest graphics streams over the transport and delegates them
//! to a [`GraphicsRenderer`]. [`task_windows`] decides which window each task has and
//! which window each display's frames go to, [`window_hosts`] which app window host
//! shows each window, [`window_sizing`] how a window's size and scale reach its task,
//! [`frame_follow`] keeps a window at the size of the frame it shows, [`resize_pacing`]
//! sends a drag's sizes no faster than the app draws them, [`resize_queue`] holds and folds
//! the sizes that wait for it,
//! [`resize_latency`] measures how long a resized window waits for a frame of its new
//! size, [`frame_buffers`] keeps a window's buffers at one size while it is resized,
//! [`shown_windows`] says whether any window is shown, which lets the guest sleep, and
//! [`visible_change`] when a press first visibly changes a window, and [`frame_stall`] when
//! the guest has drawn nothing since a GPU reset, so Android is restarted;
//! [`caption`] lays out and draws the title bar a window draws over its app, and
//! [`caption_pieces`] splits it so its buttons, and the right middle button, move with the
//! window's content in a resize, and its band's colour reaches them;
//! [`early_frames`] keeps a task's first frames until its window host connects, and
//! [`splash`] draws what a window shows before its first frame, [`boot_splash`] how the
//! window shown while Android starts is sized and fades, [`boot_animation`] what it shows,
//! and [`robot_head`] the robot head its title bar and its taskbar item carry;
//! [`window_mode`] says whether a window fills its monitor or floats as picture-in-picture;
//! the platform only carries it out.

pub mod blank_windows;
pub mod boot_animation;
pub mod boot_splash;
pub mod caption;
pub mod caption_icon;
pub mod caption_pieces;
pub mod early_frames;
pub mod frame_buffers;
pub mod frame_follow;
pub mod frame_requests;
pub mod frame_stall;
pub mod gpu_reset;
pub mod grown_window;
pub mod idle_device;
pub mod manager_looks;
pub mod overlay_windows;
pub mod present_watch;
pub mod program_exit;
pub mod resize_latency;
pub mod resize_pacing;
pub mod resize_queue;
pub mod robot_head;
pub mod shown_windows;
pub mod splash;
pub mod surface_calls;
pub mod task_watch;
pub mod task_windows;
pub mod visible_change;
pub mod window_buffers;
pub mod window_hosts;
pub mod window_menu;
pub mod window_mode;
pub mod window_monitor;
pub mod window_reconnect;
pub mod window_sizing;
pub mod window_tasks;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use dsa_transport::Connection;

/// The graphics command stream port (vsock port 5566).
pub const GRAPHICS_COMMAND_PORT: u32 = 5566;

/// The graphics process pipe port (vsock port 5567).
pub const GRAPHICS_PROCESS_PIPE_PORT: u32 = 5567;

/// The kind of graphics stream received from the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphicsStreamKind {
    /// Command stream for OpenGL ES and Vulkan commands (port 5566).
    Command,
    /// Process pipe for buffer sharing and protocol synchronisation (port 5567).
    ProcessPipe,
}

impl GraphicsStreamKind {
    /// Returns the vsock port corresponding to this stream kind.
    pub const fn port(&self) -> u32 {
        match self {
            GraphicsStreamKind::Command => GRAPHICS_COMMAND_PORT,
            GraphicsStreamKind::ProcessPipe => GRAPHICS_PROCESS_PIPE_PORT,
        }
    }

    /// Returns the stream kind matching the given vsock port, if known.
    pub const fn from_port(port: u32) -> Option<GraphicsStreamKind> {
        match port {
            GRAPHICS_COMMAND_PORT => Some(GraphicsStreamKind::Command),
            GRAPHICS_PROCESS_PIPE_PORT => Some(GraphicsStreamKind::ProcessPipe),
            _ => None,
        }
    }
}

/// The platform-neutral interface for rendering or handling guest graphics streams.
pub trait GraphicsRenderer: Send + Sync + 'static {
    /// Serves an accepted graphics connection of the given kind until the peer disconnects
    /// or an error occurs.
    fn serve_stream(
        &self,
        kind: GraphicsStreamKind,
        connection: Box<dyn Connection>,
    ) -> Result<(), String>;
}

/// A fake renderer for testing that records accepted streams.
#[derive(Default)]
pub struct FakeRenderer {
    command_streams: AtomicUsize,
    process_pipe_streams: AtomicUsize,
    active_streams: AtomicUsize,
    record: Mutex<Vec<GraphicsStreamKind>>,
    /// Rung after each stream it served is recorded ([`FakeRenderer::ring_when_served`]).
    served: crate::queue::Bells,
}

impl FakeRenderer {
    pub fn new() -> FakeRenderer {
        FakeRenderer::default()
    }

    /// Rings `bell` after each stream it serves is counted and recorded, so a test waits for
    /// a stream rather than looking again on a timer.
    pub fn ring_when_served(&self, bell: &crate::queue::Bell) {
        self.served.add(bell.clone());
    }

    /// The number of command stream connections served.
    pub fn command_stream_count(&self) -> usize {
        self.command_streams.load(Ordering::Relaxed)
    }

    /// The number of process pipe connections served.
    pub fn process_pipe_stream_count(&self) -> usize {
        self.process_pipe_streams.load(Ordering::Relaxed)
    }

    /// The total number of accepted streams recorded in order of arrival.
    pub fn recorded_streams(&self) -> Vec<GraphicsStreamKind> {
        self.record
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The current number of active streams.
    pub fn active_stream_count(&self) -> usize {
        self.active_streams.load(Ordering::Relaxed)
    }
}

impl GraphicsRenderer for FakeRenderer {
    fn serve_stream(
        &self,
        kind: GraphicsStreamKind,
        _connection: Box<dyn Connection>,
    ) -> Result<(), String> {
        match kind {
            GraphicsStreamKind::Command => {
                self.command_streams.fetch_add(1, Ordering::Relaxed);
            }
            GraphicsStreamKind::ProcessPipe => {
                self.process_pipe_streams.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.active_streams.fetch_add(1, Ordering::Relaxed);
        self.record
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(kind);
        self.active_streams.fetch_sub(1, Ordering::Relaxed);
        self.served.ring();
        Ok(())
    }
}

/// Bookkeeping for active and total graphics streams.
#[derive(Debug, Default)]
pub struct StreamTracker {
    command_active: AtomicUsize,
    command_total: AtomicUsize,
    process_pipe_active: AtomicUsize,
    process_pipe_total: AtomicUsize,
}

impl StreamTracker {
    pub fn new() -> StreamTracker {
        StreamTracker::default()
    }

    /// Increments counts when a stream connects and returns an active stream guard.
    pub fn stream_started(&self, kind: GraphicsStreamKind) {
        match kind {
            GraphicsStreamKind::Command => {
                self.command_active.fetch_add(1, Ordering::Relaxed);
                self.command_total.fetch_add(1, Ordering::Relaxed);
            }
            GraphicsStreamKind::ProcessPipe => {
                self.process_pipe_active.fetch_add(1, Ordering::Relaxed);
                self.process_pipe_total.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Decrements the active count when a stream closes.
    pub fn stream_ended(&self, kind: GraphicsStreamKind) {
        match kind {
            GraphicsStreamKind::Command => {
                self.command_active.fetch_sub(1, Ordering::Relaxed);
            }
            GraphicsStreamKind::ProcessPipe => {
                self.process_pipe_active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    pub fn command_active(&self) -> usize {
        self.command_active.load(Ordering::Relaxed)
    }

    pub fn command_total(&self) -> usize {
        self.command_total.load(Ordering::Relaxed)
    }

    pub fn process_pipe_active(&self) -> usize {
        self.process_pipe_active.load(Ordering::Relaxed)
    }

    pub fn process_pipe_total(&self) -> usize {
        self.process_pipe_total.load(Ordering::Relaxed)
    }

    pub fn total_active(&self) -> usize {
        self.command_active() + self.process_pipe_active()
    }
}
