//! The daemon's routing between the host and the guest clients that reach it over binder,
//! with in-memory listeners standing in for the clients' callbacks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dsa_guest_channeld::cacerts::Report;
use dsa_guest_channeld::router::{
    agent_caller, bluetooth_hal_caller, radio_hal_caller, Delivery, Listener, Peer, Router,
    SendError, AGENT_PROCESS,
};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    AgentConnected, ApkChunk, AppInfo, AuthProof, BluetoothGattValue, BluetoothUse, CaptionCompat,
    CellularAcknowledge, CellularListening, CellularReceived, CellularRoom, CellularSend,
    CellularSent, CloseTask, DataChecked, DisplaySize, Envelope, GraphicsWaits, GuestBoot, Hello,
    HostCellular, LaunchApp, LocationRequest, PowerHint, PowerHintKind, PowerState, Rect,
    TaskFrames, TaskRemoved, TaskUpdated, TasksShown,
};

/// A client's callback that keeps what it is given, and can be made to die.
#[derive(Default)]
struct Recorder {
    frames: Mutex<Vec<Vec<u8>>>,
    dead: AtomicBool,
}

impl Recorder {
    fn frames(&self) -> Vec<Vec<u8>> {
        self.frames.lock().unwrap().clone()
    }
    fn die(&self) {
        self.dead.store(true, Ordering::Relaxed);
    }
}

impl Listener for Recorder {
    fn deliver(&self, frame: &[u8]) -> Delivery {
        if self.dead.load(Ordering::Relaxed) {
            return Delivery::Gone;
        }
        self.frames.lock().unwrap().push(frame.to_vec());
        Delivery::Delivered
    }
}

fn frame(body: Body) -> Vec<u8> {
    dsa_protocol::encode(&Envelope { body: Some(body) })
}

fn task_updated(task_id: i32) -> Vec<u8> {
    frame(Body::TaskUpdated(TaskUpdated {
        task_id,
        bounds: Some(Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 480,
        }),
        package_name: "org.example.notes".into(),
        label: "Notes".into(),
        focused: true,
        ..TaskUpdated::default()
    }))
}

const AGENT: Peer = Peer(1200);
const COMPOSER: Peer = Peer(800);

fn router() -> (Router, dsa_guest_channeld::to_host::FromGuest) {
    let (to_host, host) = dsa_guest_channeld::to_host::channel();
    let is_agent = |peer| {
        if peer == AGENT {
            Ok(())
        } else {
            Err("not the agent".to_string())
        }
    };
    (Router::new(to_host, is_agent), host)
}

#[test]
fn fr3_frames_from_the_host_reach_every_listener() {
    let (router, _host) = router();
    let agent = Arc::new(Recorder::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());

    let close = frame(Body::CloseTask(CloseTask { task_id: 7 }));
    let launch = frame(Body::LaunchApp(LaunchApp {
        package_name: "org.example.notes".into(),
        new_window: false,
    }));
    router.from_host(&close);
    router.from_host(&launch);

    assert_eq!(agent.frames(), vec![close.clone(), launch.clone()]);
    assert_eq!(composer.frames(), vec![close, launch]);
}

#[test]
fn nfr9_the_agent_hears_that_the_host_volume_changed_where_the_kernel_asks_the_host_itself() {
    let (router, _host) = router();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    let changed = frame(Body::GuestDiskSpaceQuery(Default::default()));
    router.from_host(&changed);
    assert_eq!(agent.frames(), vec![changed]);
}

#[test]
fn nfr1_the_agent_hears_which_task_windows_the_user_can_see() {
    let (router, _host) = router();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    // The agent reports tasks 3 and 5; the host shows only 3.
    router.from_guest(AGENT, task_updated(3)).unwrap();
    router.from_guest(AGENT, task_updated(5)).unwrap();
    let shown = frame(Body::TasksShown(TasksShown { task_ids: vec![3] }));
    router.from_host(&shown);
    // The agent trims the app of task 5, and the daemon's reclaim still counts what is shown.
    assert_eq!(agent.frames(), vec![shown.clone()]);
    assert_eq!(router.tasks_shown(), 1);
    // A process that subscribes later hears it after the tasks it names.
    let again = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, again.clone());
    assert_eq!(again.frames().last(), Some(&shown));
    assert_eq!(again.frames().len(), 3);
}

#[test]
fn nfr1_an_agent_that_starts_late_hears_which_processes_the_renderer_waits_for() {
    let (router, _host) = router();
    let waits = frame(Body::GraphicsWaits(GraphicsWaits {
        process_ids: vec![40],
    }));
    router.from_host(&waits);
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    assert_eq!(agent.frames(), vec![waits.clone()]);
    // A host that connects again has a renderer of its own: the last one's waits are over.
    router.host_connected();
    let none = frame(Body::GraphicsWaits(GraphicsWaits::default()));
    assert_eq!(agent.frames(), vec![waits, none]);
    let later = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, later.clone());
    assert!(later.frames().is_empty());
}

#[test]
fn fr22_an_agent_that_starts_after_the_host_spoke_hears_which_apps_start_below_the_title_bar() {
    let (router, _host) = router();
    let compat = |packages: &[&str]| {
        frame(Body::CaptionCompat(CaptionCompat {
            below_title_bar: packages.iter().map(|package| package.to_string()).collect(),
            keep_focus: Vec::new(),
            title_bar_contract: Vec::new(),
            desktop_caption: Vec::new(),
        }))
    };
    // The host says it as soon as it connects, before the agent has started.
    let first = compat(&["com.example.player"]);
    router.from_host(&first);
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    assert_eq!(agent.frames(), vec![first]);
    // A later word reaches the agent at once, and is the one a later subscriber hears.
    let second = compat(&[]);
    router.from_host(&second);
    assert_eq!(agent.frames().last(), Some(&second));
    let again = Arc::new(Recorder::default());
    router.subscribe(AGENT, again.clone());
    assert_eq!(again.frames(), vec![second]);
}

#[test]
fn fr22_an_agent_that_starts_after_the_host_spoke_hears_the_title_bar_band_at_each_density() {
    let (router, _host) = router();
    let geometry = |height: u32| {
        frame(Body::CaptionGeometry(
            dsa_protocol::control::CaptionGeometry {
                caption: vec![dsa_protocol::control::DensityCaption {
                    density_dpi: 262,
                    height,
                    start_width: 96,
                    end_width: 276,
                    // 0: an app that draws its own title bar gets the same band.
                    app_drawn_height: 0,
                }],
            },
        ))
    };
    // The host says it as soon as it connects, before the agent has started.
    let first = geometry(64);
    router.from_host(&first);
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    assert_eq!(agent.frames(), vec![first]);
    // A later word reaches the agent at once, and is the one a later subscriber hears.
    let second = geometry(66);
    router.from_host(&second);
    assert_eq!(agent.frames().last(), Some(&second));
    let again = Arc::new(Recorder::default());
    router.subscribe(AGENT, again.clone());
    assert_eq!(again.frames(), vec![second]);
}

#[test]
fn fr4_a_hwcomposer_that_restarts_hears_the_display_size_the_host_last_asked_for() {
    let (router, _host) = router();
    let size = |side: u32| {
        frame(Body::DisplaySize(DisplaySize {
            width: side,
            height: side,
        }))
    };
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    // The host asks for a larger display as a window opens: the hwcomposer hears it at once.
    router.from_host(&size(4096));
    assert_eq!(composer.frames(), vec![size(4096)]);
    // A hwcomposer that restarts begins at the boot size, and is told the last size first.
    router.from_guest(AGENT, task_updated(7)).unwrap();
    composer.die();
    let again = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, again.clone());
    assert_eq!(again.frames(), vec![size(4096), task_updated(7)]);
}

#[test]
fn fr3_task_bounds_go_to_the_host_and_to_the_other_processes() {
    let (router, host) = router();
    let agent = Arc::new(Recorder::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());

    let updated = task_updated(7);
    let removed = frame(Body::TaskRemoved(TaskRemoved { task_id: 7 }));
    router.from_guest(AGENT, updated.clone()).unwrap();
    router.from_guest(AGENT, removed.clone()).unwrap();

    assert_eq!(host.try_recv().unwrap(), updated);
    assert_eq!(host.try_recv().unwrap(), removed);
    assert_eq!(composer.frames(), vec![updated, removed]);
    assert!(
        agent.frames().is_empty(),
        "the sender does not hear its own messages back"
    );
}

#[test]
fn fr3_other_guest_messages_go_to_the_host_alone() {
    let (router, host) = router();
    let agent = Arc::new(Recorder::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());

    let frames = frame(Body::TaskFrames(TaskFrames {
        task_id: 7,
        display_id: 3,
    }));
    router.from_guest(COMPOSER, frames.clone()).unwrap();

    assert_eq!(host.try_recv().unwrap(), frames);
    assert!(agent.frames().is_empty());
    assert!(composer.frames().is_empty());
}

#[test]
fn fr3_a_dead_listener_is_dropped() {
    let (router, _host) = router();
    let agent = Arc::new(Recorder::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());

    agent.die();
    let close = frame(Body::CloseTask(CloseTask { task_id: 7 }));
    router.from_host(&close);

    assert_eq!(router.listener_count(), 1);
    assert_eq!(composer.frames(), vec![close]);
}

#[test]
fn fr3_a_listener_whose_process_died_is_removed() {
    let (router, _host) = router();
    let agent = Arc::new(Recorder::default());
    let id = router.subscribe(AGENT, agent.clone());

    assert!(router.remove(id));
    assert!(!router.remove(id), "already gone");
    router.from_host(&frame(Body::CloseTask(CloseTask { task_id: 7 })));
    assert!(agent.frames().is_empty());
    assert_eq!(router.listener_count(), 0);
}

#[test]
fn fr3_a_listener_that_missed_a_frame_keeps_its_subscription() {
    struct Busy;
    impl Listener for Busy {
        fn deliver(&self, _: &[u8]) -> Delivery {
            Delivery::Failed
        }
    }
    let (router, _host) = router();
    router.subscribe(AGENT, Arc::new(Busy));
    router.from_host(&frame(Body::CloseTask(CloseTask { task_id: 7 })));
    assert_eq!(router.listener_count(), 1);
}

/// A client whose one-way queue is full: it takes only the frames the router waits for.
#[derive(Default)]
struct Full {
    waited: Mutex<Vec<Vec<u8>>>,
    dead: AtomicBool,
}

impl Listener for Full {
    fn deliver(&self, _: &[u8]) -> Delivery {
        Delivery::Failed
    }
    fn deliver_waiting(&self, frame: &[u8]) -> Delivery {
        if self.dead.load(Ordering::Relaxed) {
            return Delivery::Gone;
        }
        self.waited.lock().unwrap().push(frame.to_vec());
        Delivery::Delivered
    }
}

#[test]
fn fr11_every_piece_of_an_apk_reaches_an_agent_whose_queue_is_full_and_no_one_else() {
    // The image test: one 128 KiB piece of a 46 MB APK did not fit the agent's binder buffer,
    // was dropped, and the agent gave the install up ("a piece of the APK arrived out of order").
    let (router, host) = router();
    let agent = Arc::new(Full::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());
    router
        .from_guest(
            AGENT,
            frame(Body::AgentConnected(AgentConnected::default())),
        )
        .unwrap();
    let pieces: Vec<_> = (0..8u64)
        .map(|n| {
            frame(Body::ApkChunk(ApkChunk {
                transfer_id: 1,
                offset: n * 128 * 1024,
                data: vec![n as u8; 128 * 1024],
            }))
        })
        .collect();
    for piece in &pieces {
        router.from_host(piece);
    }
    assert_eq!(*agent.waited.lock().unwrap(), pieces);
    assert!(composer.frames().is_empty(), "the HALs take no APK");

    // An agent that died is noticed here too, and the host is told.
    while host.try_recv().is_ok() {}
    agent.dead.store(true, Ordering::Relaxed);
    router.from_host(&pieces[0]);
    assert!(!router.agent_connected());
    assert!(host.try_recv().is_ok());
}

#[test]
fn fr3_a_late_listener_learns_the_tasks_already_there() {
    // A hwcomposer that restarts must still know each task's bounds; the agent sends them
    // only when they change.
    let (router, _host) = router();
    router.from_guest(AGENT, task_updated(7)).unwrap();
    router.from_guest(AGENT, task_updated(8)).unwrap();
    router
        .from_guest(AGENT, frame(Body::TaskRemoved(TaskRemoved { task_id: 8 })))
        .unwrap();
    let newer = task_updated(7);

    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    assert_eq!(composer.frames(), vec![newer]);

    // The agent itself is not told back what it reported.
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    assert!(agent.frames().is_empty());
}

#[test]
fn fr3_a_host_that_connects_again_learns_the_live_tasks() {
    let (router, host) = router();
    let updated = task_updated(7);
    let frames = frame(Body::TaskFrames(TaskFrames {
        task_id: 7,
        display_id: 3,
    }));
    router.from_guest(AGENT, updated.clone()).unwrap();
    router.from_guest(COMPOSER, frames.clone()).unwrap();
    router.from_guest(AGENT, task_updated(9)).unwrap();
    router
        .from_guest(AGENT, frame(Body::TaskRemoved(TaskRemoved { task_id: 9 })))
        .unwrap();
    let sent_before: Vec<_> = host.try_iter().collect();
    assert_eq!(sent_before.len(), 4);

    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![updated, frames]);
}

const POWER_HAL: Peer = Peer(600);

fn power_state(percent: u32) -> Vec<u8> {
    frame(Body::PowerState(PowerState {
        ac_online: false,
        battery_present: true,
        battery_percent: percent,
        charging: false,
        power_saver: false,
    }))
}

fn power_hint(kind: PowerHintKind, id: i32, enabled: bool) -> Vec<u8> {
    frame(Body::PowerHint(PowerHint {
        kind: kind as i32,
        id,
        enabled,
        duration_ms: 0,
    }))
}

#[test]
fn pr4_a_late_listener_learns_the_hosts_power_first() {
    // The health HAL starts, or restarts, after the host has said what its power is; the
    // host says so again only when it changes.
    let (router, _host) = router();
    router.from_host(&power_state(80));
    router.from_host(&power_state(57));
    router.from_guest(AGENT, task_updated(7)).unwrap();

    let health = Arc::new(Recorder::default());
    router.subscribe(POWER_HAL, health.clone());
    assert_eq!(health.frames(), vec![power_state(57), task_updated(7)]);
}

#[test]
fn pr4_power_hints_go_to_the_host_alone() {
    let (router, host) = router();
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    let launch = power_hint(PowerHintKind::Mode, 5, true);
    router.from_guest(POWER_HAL, launch.clone()).unwrap();
    assert_eq!(apart_from_boot(&host), vec![launch]);
    assert!(composer.frames().is_empty());
}

#[test]
fn pr4_a_host_that_connects_again_learns_the_power_modes_still_on() {
    let (router, host) = router();
    let launch = power_hint(PowerHintKind::Mode, 5, true);
    let game = power_hint(PowerHintKind::Mode, 15, true);
    router.from_guest(POWER_HAL, launch).unwrap();
    router.from_guest(POWER_HAL, game.clone()).unwrap();
    router
        .from_guest(POWER_HAL, power_hint(PowerHintKind::Mode, 5, false))
        .unwrap();
    // A boost is over long before a host could connect again.
    router
        .from_guest(POWER_HAL, power_hint(PowerHintKind::Boost, 0, false))
        .unwrap();
    host.try_iter().count();

    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![game]);
}

/// The agent of a framework that started again after `AGENT`'s.
const NEXT_AGENT: Peer = Peer(2818);

/// A router where both agents pass as the agent, with a hwcomposer and `AGENT` connected.
fn router_across_a_framework_restart() -> (
    Router,
    dsa_guest_channeld::to_host::FromGuest,
    Arc<Recorder>,
    dsa_guest_channeld::router::ListenerId,
) {
    let (to_host, host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |peer| {
        if peer == AGENT || peer == NEXT_AGENT {
            Ok(())
        } else {
            Err("not the agent".to_string())
        }
    });
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    let agent = router.subscribe(AGENT, Arc::new(Recorder::default()));
    router.from_guest(AGENT, agent_connected()).unwrap();
    (router, host, composer, agent)
}

fn task_removed(task_id: i32) -> Vec<u8> {
    frame(Body::TaskRemoved(TaskRemoved { task_id }))
}

#[test]
fn fr3_the_tasks_of_an_agent_that_is_gone_end_for_the_hwcomposer_and_the_host() {
    // SurfaceFlinger aborted and took the framework with it. The hwcomposer lived on with the
    // old framework's task 4, and gave it the layers of the new framework's task 5, which had
    // the same bounds: every frame went out as task 4's, and the window of task 5 stayed empty.
    let (router, host, composer, agent) = router_across_a_framework_restart();
    router.from_guest(AGENT, task_updated(4)).unwrap();
    router
        .from_guest(
            COMPOSER,
            frame(Body::TaskFrames(TaskFrames {
                task_id: 4,
                display_id: 1,
            })),
        )
        .unwrap();
    host.try_iter().count();

    assert!(router.remove(agent));
    assert_eq!(composer.frames(), vec![task_updated(4), task_removed(4)]);
    let told: Vec<_> = host.try_iter().collect();
    assert_eq!(told.len(), 2);
    assert_eq!(told[0], task_removed(4), "before the agent's going");
    assert_eq!(boot_report(&told[1]), Some((false, false)));
    assert_eq!(router.task_count(), 0);
    assert!(router.task_packages().is_empty());

    // The next framework's tasks are the only ones, for who connects later too.
    router.subscribe(NEXT_AGENT, Arc::new(Recorder::default()));
    router.from_guest(NEXT_AGENT, agent_connected()).unwrap();
    router.from_guest(NEXT_AGENT, task_updated(5)).unwrap();
    assert_eq!(
        composer.frames(),
        vec![task_updated(4), task_removed(4), task_updated(5)]
    );
    host.try_iter().count();
    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![task_updated(5)]);
    let late = Arc::new(Recorder::default());
    router.subscribe(Peer(801), late.clone());
    assert_eq!(late.frames(), vec![task_updated(5)]);
}

#[test]
fn fr3_an_agent_that_connects_before_the_last_ones_death_is_heard_leaves_its_windows() {
    let (router, host, composer, agent) = router_across_a_framework_restart();
    router.from_guest(AGENT, task_updated(4)).unwrap();
    router.from_guest(AGENT, task_updated(6)).unwrap();
    host.try_iter().count();

    // It is told of the tasks, and the host hears of no end: a window whose task runs on stands.
    let next = Arc::new(Recorder::default());
    router.subscribe(NEXT_AGENT, next.clone());
    assert_eq!(next.frames(), vec![task_updated(4), task_updated(6)]);
    router.from_guest(NEXT_AGENT, agent_connected()).unwrap();
    assert!(apart_from_boot(&host).is_empty());
    assert_eq!(router.task_count(), 2);

    // The old agent's death, heard at last, takes nothing either.
    assert!(router.remove(agent));
    assert!(host.try_iter().next().is_none());

    // The new agent ends the task it does not find, for the host and the hwcomposer.
    router.from_guest(NEXT_AGENT, task_removed(4)).unwrap();
    router.from_guest(NEXT_AGENT, task_updated(6)).unwrap();
    assert_eq!(
        host.try_iter().collect::<Vec<_>>(),
        vec![task_removed(4), task_updated(6)]
    );
    assert!(composer.frames().contains(&task_removed(4)));
    assert_eq!(router.task_count(), 1);
}

#[test]
fn fr3_a_task_no_agent_took_over_ends_with_the_next_agent() {
    let (router, host, composer, agent) = router_across_a_framework_restart();
    router.from_guest(AGENT, task_updated(4)).unwrap();
    let next = router.subscribe(NEXT_AGENT, Arc::new(Recorder::default()));
    router.from_guest(NEXT_AGENT, agent_connected()).unwrap();
    assert!(router.remove(agent));
    host.try_iter().count();

    // It went before it had read the tasks.
    assert!(router.remove(next));
    assert_eq!(apart_from_boot(&host), vec![task_removed(4)]);
    assert_eq!(composer.frames().last(), Some(&task_removed(4)));
    assert_eq!(router.task_count(), 0);
}

#[test]
fn fr3_a_client_cannot_send_a_malformed_frame() {
    let (router, host) = router();
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());

    let error = router
        .from_guest(AGENT, vec![0xff, 0xff, 0xff])
        .unwrap_err();
    assert!(matches!(error, SendError::Malformed(_)), "{error:?}");
    assert!(host.try_recv().is_err());
    assert!(composer.frames().is_empty());
}

#[test]
fn fr3_a_client_cannot_speak_the_handshake() {
    // Only the daemon proves this guest to the host; a client's Hello or proof would
    // confuse the host's view of the connection.
    let (router, host) = router();
    for body in [
        Body::Hello(Hello::default()),
        Body::AuthProof(AuthProof { mac: vec![0; 32] }),
    ] {
        let error = router.from_guest(AGENT, frame(body)).unwrap_err();
        assert!(matches!(error, SendError::NotAllowed(_)), "{error:?}");
    }
    let error = router
        .from_guest(AGENT, dsa_protocol::encode(&Envelope { body: None }))
        .unwrap_err();
    assert!(matches!(error, SendError::NotAllowed(_)), "{error:?}");
    assert!(host.try_recv().is_err());
}

fn app_info(package: &str, label: &str) -> Vec<u8> {
    frame(Body::AppInfo(AppInfo {
        package_name: package.into(),
        label: label.into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        caption_icon_png: Vec::new(),
        multiple_windows: false,
    }))
}

#[test]
fn fr3_a_host_that_connects_again_learns_the_apps_before_their_tasks() {
    let (router, host) = router();
    let notes = app_info("org.example.notes", "Notes");
    router.from_guest(AGENT, notes.clone()).unwrap();
    let updated = task_updated(7);
    router.from_guest(AGENT, updated.clone()).unwrap();
    // An app's name and icon go to the host alone.
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    assert_eq!(host.try_iter().count(), 2);

    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![notes, updated]);
    assert!(!composer
        .frames()
        .contains(&app_info("org.example.notes", "Notes")));

    // Once the app's last task ends, it is forgotten.
    router
        .from_guest(AGENT, frame(Body::TaskRemoved(TaskRemoved { task_id: 7 })))
        .unwrap();
    host.try_iter().count();
    router.host_connected();
    assert!(apart_from_boot(&host).is_empty());
}

/// What the host was sent, without the reports of how far the guest has got.
fn apart_from_boot(host: &dsa_guest_channeld::to_host::FromGuest) -> Vec<Vec<u8>> {
    host.try_iter()
        .filter(|frame| boot_report(frame).is_none())
        .collect()
}

/// `(boot_completed, agent_connected)`, if the frame is a report of how far the guest has got.
fn boot_report(frame: &[u8]) -> Option<(bool, bool)> {
    match dsa_protocol::decode(frame).unwrap().body {
        Some(Body::GuestBoot(boot)) => Some((boot.boot_completed, boot.agent_connected)),
        _ => None,
    }
}

fn reports(host: &dsa_guest_channeld::to_host::FromGuest) -> Vec<(bool, bool)> {
    host.try_iter()
        .filter_map(|frame| boot_report(&frame))
        .collect()
}

fn agent_connected() -> Vec<u8> {
    frame(Body::AgentConnected(AgentConnected {}))
}

#[test]
fn fr2_the_host_hears_when_android_has_booted_and_the_agent_has_connected() {
    let (router, host) = router();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent);
    router.host_connected();
    assert_eq!(reports(&host), vec![(false, false)]);

    router.from_guest(AGENT, agent_connected()).unwrap();
    assert_eq!(
        reports(&host),
        vec![(false, true)],
        "only the report goes to the host, not the agent's own message"
    );

    router.boot_completed();
    router.boot_completed();
    assert_eq!(reports(&host), vec![(true, true)], "told once");

    // A host that connects again is told where things stand.
    router.host_connected();
    assert_eq!(reports(&host), vec![(true, true)]);
}

#[test]
fn fr2_the_composer_does_not_count_as_the_agent() {
    let (router, host) = router();
    router.subscribe(COMPOSER, Arc::new(Recorder::default()));
    router.boot_completed();
    router.host_connected();
    assert_eq!(reports(&host), vec![(true, false), (true, false)]);
}

#[test]
fn fr2_only_the_agent_may_say_it_is_connected() {
    let (router, host) = router();
    router.subscribe(COMPOSER, Arc::new(Recorder::default()));
    assert!(matches!(
        router.from_guest(COMPOSER, agent_connected()),
        Err(SendError::NotAllowed(_))
    ));
    assert!(reports(&host).is_empty(), "the host hears nothing of it");

    router.host_connected();
    assert_eq!(reports(&host), vec![(false, false)]);
}

#[test]
fn fr56_only_the_agent_says_whether_android_can_use_its_data() {
    let (router, host) = router();
    router.host_connected();
    let checked = || {
        frame(Body::DataChecked(DataChecked {
            file_system: 7,
            apps: 1,
            problem: String::new(),
        }))
    };
    let said = || {
        host.try_iter()
            .filter(|frame| frame[..] == checked()[..])
            .count()
    };
    router.subscribe(COMPOSER, Arc::new(Recorder::default()));
    assert!(matches!(
        router.from_guest(COMPOSER, checked()),
        Err(SendError::NotAllowed(_))
    ));
    assert_eq!(said(), 0);
    router.subscribe(AGENT, Arc::new(Recorder::default()));
    router.from_guest(AGENT, checked()).unwrap();
    assert_eq!(said(), 1);
}

#[test]
fn fr2_the_agent_is_told_by_its_domain_and_its_process() {
    let agent = format!("{AGENT_PROCESS}\0");
    let agent = Some(agent.as_bytes());
    assert_eq!(
        agent_caller(Some("u:r:platform_app:s0:c512,c768"), agent),
        Ok(())
    );
    assert_eq!(agent_caller(Some("u:r:system_app:s0"), agent), Ok(()));
    // Android 17's domain for a platform app that targets SDK 36.
    assert_eq!(
        agent_caller(Some("u:r:platform_app_36:s0:c512,c768"), agent),
        Ok(())
    );
    assert!(agent_caller(Some("u:r:platform_app_x:s0"), agent).is_err());
    assert!(agent_caller(Some("u:r:platform_app_:s0"), agent).is_err());

    // The hwcomposer, and an agent whose certificates the package manager no longer trusts.
    assert!(agent_caller(Some("u:r:hal_graphics_composer_default:s0"), agent).is_err());
    assert!(agent_caller(Some("u:r:priv_app:s0:c512,c768"), agent).is_err());
    // Another platform-signed app, and one whose name only starts the same.
    let other = Some(b"com.android.settings\0".as_slice());
    assert!(agent_caller(Some("u:r:system_app:s0"), other).is_err());
    let longer = format!("{AGENT_PROCESS}.helper\0");
    assert!(agent_caller(Some("u:r:platform_app:s0"), Some(longer.as_bytes())).is_err());
    // What cannot be told is not the agent.
    assert!(agent_caller(None, agent).is_err());
    assert!(agent_caller(Some("u:r:platform_app:s0"), None).is_err());
}

#[test]
fn fr2_an_agent_must_subscribe_before_it_says_it_is_connected() {
    let (router, host) = router();
    assert!(matches!(
        router.from_guest(AGENT, agent_connected()),
        Err(SendError::NotAllowed(_))
    ));
    assert!(reports(&host).is_empty());
}

#[test]
fn fr2_a_client_cannot_report_how_far_the_guest_has_got() {
    let (router, host) = router();
    router.subscribe(COMPOSER, Arc::new(Recorder::default()));
    let forged = frame(Body::GuestBoot(GuestBoot {
        boot_completed: true,
        agent_connected: true,
    }));
    assert!(matches!(
        router.from_guest(COMPOSER, forged),
        Err(SendError::NotAllowed(_))
    ));
    assert!(reports(&host).is_empty());
}

#[test]
fn fr2_the_host_hears_when_the_agent_dies() {
    let (router, host) = router();
    let agent = Arc::new(Recorder::default());
    let id = router.subscribe(AGENT, agent);
    router.from_guest(AGENT, agent_connected()).unwrap();
    host.try_iter().count();

    assert!(router.remove(id));
    assert_eq!(reports(&host), vec![(false, false)]);

    // Its process is found dead when a frame cannot be delivered, too.
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    host.try_iter().count();
    agent.die();
    router.from_host(&frame(Body::CloseTask(CloseTask { task_id: 1 })));
    assert_eq!(reports(&host), vec![(false, false)]);
}

#[test]
fn fr20_developer_mode_reaches_the_switch_and_then_the_agent() {
    let (router, _host) = router();
    let switched = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&switched);
    let agent = Arc::new(Recorder::default());
    let told = Arc::clone(&agent);
    let router = router.on_developer_mode(move |on| {
        // How many of the host's words the agent had when init was asked.
        seen.lock().unwrap().push((on, told.frames().len()));
    });
    router.subscribe(AGENT, agent.clone());

    router.host_connected();
    let mode = |on| {
        frame(Body::DeveloperMode(dsa_protocol::control::DeveloperMode {
            on,
        }))
    };
    router.from_host(&mode(true));
    router.from_host(&mode(false));
    router.from_host(&mode(true));

    assert_eq!(
        *switched.lock().unwrap(),
        vec![(true, 0), (false, 1), (true, 2)],
        "init is asked before the agent is told"
    );
    assert_eq!(agent.frames(), vec![mode(true), mode(false), mode(true)]);
}

#[test]
fn fr36_the_users_adb_key_goes_to_init_and_only_the_daemon_says_it_is_there() {
    use dsa_guest_channeld::adb_key::AdbKeys;
    use dsa_protocol::control::{AdbKey, AdbKeyInPlace};
    let (router, host) = router();
    let put = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&put);
    let router = router.on_adb_key(Arc::new(AdbKeys::new(move |key| {
        seen.lock().unwrap().push(key.to_string());
        Ok(())
    })));
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    host.try_iter().count();

    let key = "a".repeat(700);
    router.from_host(&frame(Body::AdbKey(AdbKey {
        public_key: key.clone(),
    })));
    let there = frame(Body::AdbKeyInPlace(AdbKeyInPlace {
        public_key: key.clone(),
        error: String::new(),
    }));
    assert_eq!(
        host.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap(),
        there
    );
    assert_eq!(*put.lock().unwrap(), vec![key]);
    assert!(agent.frames().is_empty(), "no client hears of the key");
    assert!(router.from_guest(AGENT, there).is_err());
}

#[test]
fn fr26_each_device_port_the_host_listens_on_reaches_the_count_and_no_client() {
    let (router, _host) = router();
    let counted = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&counted);
    let router = router.on_device_port(move |port| seen.lock().unwrap().push(port));
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());

    router.host_connected();
    let listening = |port| {
        frame(Body::DevicePortListening(
            dsa_protocol::control::DevicePortListening { port },
        ))
    };
    router.from_host(&listening(5572));
    router.from_host(&listening(5568));

    assert_eq!(*counted.lock().unwrap(), vec![5572, 5568]);
    assert!(agent.frames().is_empty(), "the agent is not told");
}

#[test]
fn nfr1_the_host_waiting_for_androids_files_starts_their_server_and_wakes_no_hal() {
    let (router, _host) = router();
    let counted = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen, starts) = (Arc::clone(&counted), Arc::clone(&started));
    let router = router
        .on_device_port(move |port| seen.lock().unwrap().push(port))
        .on_file_view(move || {
            starts.fetch_add(1, Ordering::SeqCst);
        });
    router.host_connected();
    router.from_host(&frame(Body::DevicePortListening(
        dsa_protocol::control::DevicePortListening {
            port: dsx_files::guest_view::SERVER_PORT,
        },
    )));
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert!(counted.lock().unwrap().is_empty());
}

/// A router whose power-off switch counts how often it was thrown.
fn router_that_powers_off() -> (
    Router,
    dsa_guest_channeld::to_host::FromGuest,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let (router, host) = router();
    let thrown = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&thrown);
    let router = router.on_power_off(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    (router, host, thrown)
}

fn power_off(at_once: bool) -> Vec<u8> {
    frame(Body::PowerOff(dsa_protocol::control::PowerOff { at_once }))
}

#[test]
fn fr2_the_agent_alone_hears_that_the_host_stops_android() {
    let (router, _host, thrown) = router_that_powers_off();
    let agent = Arc::new(Recorder::default());
    let composer = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.subscribe(COMPOSER, composer.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();

    // An agent that has just connected hears what the Bluetooth stack holds, before any stop.
    let nothing = frame(Body::BluetoothUse(BluetoothUse::default()));
    assert_eq!(agent.frames(), vec![nothing.clone()]);

    router.from_host(&power_off(false));
    assert_eq!(agent.frames(), vec![nothing.clone(), power_off(false)]);
    assert!(composer.frames().is_empty());
    assert_eq!(
        thrown.load(Ordering::SeqCst),
        0,
        "Android shuts itself down"
    );

    // Android took too long, so init does it.
    router.from_host(&power_off(true));
    assert_eq!(thrown.load(Ordering::SeqCst), 1);
    assert_eq!(agent.frames(), vec![nothing, power_off(false)]);
}

#[test]
fn fr2_without_an_agent_init_powers_the_vm_off() {
    let (router, _host, thrown) = router_that_powers_off();
    // A process that has not said it is the agent is not told, and cannot do it.
    let other = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, other.clone());
    router.from_host(&power_off(false));
    assert_eq!(thrown.load(Ordering::SeqCst), 1);
    assert!(other.frames().is_empty());
}

#[test]
fn fr2_an_agent_that_dies_before_the_vm_is_off_leaves_it_to_init() {
    let (router, _host, thrown) = router_that_powers_off();
    let agent = Arc::new(Recorder::default());
    let id = router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    router.from_host(&power_off(false));
    assert_eq!(thrown.load(Ordering::SeqCst), 0);
    router.remove(id);
    assert_eq!(thrown.load(Ordering::SeqCst), 1);

    // One that was dead already cannot be told at all.
    let (router, _host, thrown) = router_that_powers_off();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    agent.die();
    router.from_host(&power_off(false));
    assert_eq!(thrown.load(Ordering::SeqCst), 1);

    // An agent that dies while Android runs powers nothing off.
    let (router, _host, thrown) = router_that_powers_off();
    let id = router.subscribe(AGENT, Arc::new(Recorder::default()));
    router.from_guest(AGENT, agent_connected()).unwrap();
    router.remove(id);
    assert_eq!(thrown.load(Ordering::SeqCst), 0);
}

#[test]
fn fr29_file_sharing_reaches_the_switch_and_the_agent() {
    let (router, _host) = router();
    let switched = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&switched);
    let router = router.on_file_sharing(move |sharing| seen.lock().unwrap().push(sharing.clone()));
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    let sharing = dsa_protocol::control::FileSharing {
        on: true,
        port: 5590,
        location: "Host".into(),
        folders: vec!["Pictures".into()],
    };
    let sent = frame(Body::FileSharing(sharing.clone()));
    router.from_host(&sent);
    assert_eq!(*switched.lock().unwrap(), vec![sharing]);
    assert_eq!(
        agent.frames(),
        vec![sent],
        "the agent has the media scanner look"
    );
}

/// The agent, which notes whether the installer had already run each time it heard of the
/// host's certificates.
struct CertificateAgent {
    installed: Arc<Mutex<Vec<Vec<Vec<u8>>>>>,
    heard_after_install: Mutex<Vec<bool>>,
}

impl Listener for CertificateAgent {
    fn deliver(&self, frame: &[u8]) -> Delivery {
        if let Ok(Envelope {
            body: Some(Body::HostCertificates(_)),
        }) = dsa_protocol::decode(frame)
        {
            let done = !self.installed.lock().unwrap().is_empty();
            self.heard_after_install.lock().unwrap().push(done);
        }
        Delivery::Delivered
    }
}

#[test]
fn fr28_host_certificates_are_installed_before_the_agent_hears_of_them() {
    let (router, _host) = router();
    let installed = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&installed);
    let router = router.on_host_certificates(move |certificates| {
        seen.lock().unwrap().push(certificates.certificates.clone());
        Report {
            added: vec!["conscrypt/0.0".into()],
            ..Report::default()
        }
    });
    let agent = Arc::new(CertificateAgent {
        installed: Arc::clone(&installed),
        heard_after_install: Mutex::new(Vec::new()),
    });
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    router.from_host(&frame(Body::HostCertificates(
        dsa_protocol::control::HostCertificates {
            enabled: true,
            certificates: vec![vec![0x30, 0x00]],
        },
    )));
    assert_eq!(*installed.lock().unwrap(), vec![vec![vec![0x30, 0x00]]]);
    assert_eq!(
        *agent.heard_after_install.lock().unwrap(),
        vec![true],
        "the agent hears once the certificates are in place"
    );
}

#[test]
fn fr28_the_agent_hears_of_the_hosts_certificates_only_when_they_changed() {
    let report = Arc::new(Mutex::new(Report::default()));
    let next = Arc::clone(&report);
    let (router, _host) = router();
    let router = router.on_host_certificates(move |_| next.lock().unwrap().clone());
    let word = frame(Body::HostCertificates(Default::default()));
    let says = |added: usize, removed: usize| {
        let names = |count| vec!["conscrypt/0.0".to_string(); count];
        *report.lock().unwrap() = Report {
            added: names(added),
            kept: names(1),
            removed: names(removed),
            ..Report::default()
        };
        router.from_host(&word);
    };
    let connect = || {
        let agent = Arc::new(Recorder::default());
        let id = router.subscribe(AGENT, agent.clone());
        router.from_guest(AGENT, agent_connected()).unwrap();
        (agent, id)
    };
    // It hears of Bluetooth too, as it connects.
    let heard = |agent: &Recorder| agent.frames().iter().filter(|f| **f == word).count();

    // The boot: the certificates come before any app runs, and once more for the agent.
    says(1, 0);
    let (agent, id) = connect();
    says(0, 0);
    assert_eq!(heard(&agent), 0, "nothing changed under anybody");

    // While Android runs, a change either way is told, and once.
    says(1, 0);
    says(0, 0);
    assert_eq!(heard(&agent), 1);
    says(0, 1);
    says(0, 0);
    assert_eq!(heard(&agent), 2);

    // One that comes while no agent is connected is told to the next one.
    assert!(router.remove(id));
    says(0, 1);
    let (agent, _) = connect();
    says(0, 0);
    says(0, 0);
    assert_eq!(heard(&agent), 1);
}

const GNSS_HAL: Peer = Peer(700);

fn location_request(active: bool, interval_ms: u32) -> Vec<u8> {
    frame(Body::LocationRequest(LocationRequest {
        active,
        interval_ms,
    }))
}

#[test]
fn fr26_a_location_request_goes_to_the_host_alone() {
    let (router, host) = router();
    let composer = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    router.subscribe(GNSS_HAL, Arc::new(Recorder::default()));
    let wanted = location_request(true, 1000);
    router.from_guest(GNSS_HAL, wanted.clone()).unwrap();
    assert_eq!(apart_from_boot(&host), vec![wanted]);
    assert!(composer.frames().is_empty());
}

#[test]
fn fr26_a_host_that_connects_again_learns_that_a_location_is_wanted() {
    let (router, host) = router();
    router.subscribe(GNSS_HAL, Arc::new(Recorder::default()));
    let wanted = location_request(true, 1000);
    router.from_guest(GNSS_HAL, wanted.clone()).unwrap();
    host.try_iter().count();
    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![wanted]);

    // Once none is wanted, a host that connects again hears nothing of it.
    router
        .from_guest(GNSS_HAL, location_request(false, 0))
        .unwrap();
    host.try_iter().count();
    router.host_connected();
    assert!(apart_from_boot(&host).is_empty());
}

#[test]
fn fr26_the_host_hears_no_location_is_wanted_when_the_gnss_hal_dies() {
    let (router, host) = router();
    let id = router.subscribe(GNSS_HAL, Arc::new(Recorder::default()));
    router
        .from_guest(GNSS_HAL, location_request(true, 1000))
        .unwrap();
    host.try_iter().count();

    assert!(router.remove(id));
    assert_eq!(apart_from_boot(&host), vec![location_request(false, 0)]);
    router.host_connected();
    assert!(apart_from_boot(&host).is_empty());
}

#[test]
fn fr36_the_host_hears_what_the_gnss_hal_and_the_network_provider_want_together() {
    let (router, host) = router();
    let gnss = router.subscribe(GNSS_HAL, Arc::new(Recorder::default()));
    let agent = router.subscribe(AGENT, Arc::new(Recorder::default()));

    // The agent's network location provider asks first, then the GNSS HAL more often.
    router
        .from_guest(AGENT, location_request(true, 5000))
        .unwrap();
    router
        .from_guest(GNSS_HAL, location_request(true, 1000))
        .unwrap();
    assert_eq!(
        apart_from_boot(&host),
        vec![location_request(true, 5000), location_request(true, 1000)]
    );

    // The GNSS HAL stops: the network provider still wants one, at its own interval.
    router
        .from_guest(GNSS_HAL, location_request(false, 0))
        .unwrap();
    assert_eq!(apart_from_boot(&host), vec![location_request(true, 5000)]);

    // A host that connects again learns it.
    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![location_request(true, 5000)]);

    // The GNSS HAL asks again and dies: the host goes back to the provider's interval.
    router
        .from_guest(GNSS_HAL, location_request(true, 1000))
        .unwrap();
    host.try_iter().count();
    assert!(router.remove(gnss));
    assert_eq!(apart_from_boot(&host), vec![location_request(true, 5000)]);

    // Once the agent is gone too, none is wanted.
    assert!(router.remove(agent));
    assert_eq!(apart_from_boot(&host), vec![location_request(false, 0)]);
}

#[test]
fn fr30_the_hosts_controllers_stop_at_the_daemon_and_the_system_settings_reach_the_agent() {
    use dsa_guest_channeld::gamepad::{GamepadDevices, InputEvent, PadMaker, VirtualPad};
    use dsa_protocol::control::{GamepadConnected, GamepadState, SystemSettings};

    #[derive(Clone, Default)]
    struct Pads(Arc<Mutex<Vec<Vec<InputEvent>>>>);
    struct Pad(Pads);
    impl VirtualPad for Pad {
        fn write(&mut self, events: &[InputEvent]) -> Result<(), String> {
            (self.0).0.lock().unwrap().push(events.to_vec());
            Ok(())
        }
    }
    impl PadMaker for Pads {
        fn make(
            &self,
            _: &GamepadConnected,
            _: dsa_guest_channeld::to_host::ToHost,
        ) -> Result<Box<dyn VirtualPad>, String> {
            Ok(Box::new(Pad(self.clone())))
        }
    }

    let (router, _host) = router();
    let (to_host, _) = dsa_guest_channeld::to_host::channel();
    let pads = Pads::default();
    let router = router.on_gamepads(Arc::new(GamepadDevices::new(
        Box::new(pads.clone()),
        to_host,
    )));
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_host(&frame(Body::GamepadConnected(GamepadConnected {
        pad_id: 0,
        name: "Xbox Controller".into(),
        vendor_id: 0x045e,
        product_id: 0x028e,
        rumble: true,
    })));
    router.from_host(&frame(Body::GamepadState(GamepadState {
        pad_id: 0,
        buttons: 1,
        ..GamepadState::default()
    })));
    let settings = frame(Body::SystemSettings(SystemSettings {
        time_zone: "Asia/Seoul".into(),
        dark_mode: true,
        ..SystemSettings::default()
    }));
    router.from_host(&settings);
    assert_eq!(pads.0.lock().unwrap().len(), 1);
    assert_eq!(agent.frames(), vec![settings]);
}

#[test]
fn fr36_only_the_agent_sends_backups_and_passkey_requests() {
    use dsa_protocol::control::{BackupUpload, KeyMintRootKeyRequest, PasskeyRequest};
    let (router, host) = router();
    let passkey = frame(Body::PasskeyRequest(PasskeyRequest {
        request_id: 1,
        package: "org.example.bank".into(),
        ..PasskeyRequest::default()
    }));
    let upload = frame(Body::BackupUpload(BackupUpload {
        request_id: 2,
        offset: 0,
        data: vec![1, 2, 3],
    }));
    assert!(matches!(
        router.from_guest(COMPOSER, passkey.clone()),
        Err(SendError::NotAllowed(_))
    ));
    assert!(matches!(
        router.from_guest(COMPOSER, upload.clone()),
        Err(SendError::NotAllowed(_))
    ));
    assert!(host.try_recv().is_err(), "nothing reached the host");
    router.from_guest(AGENT, passkey.clone()).unwrap();
    router.from_guest(AGENT, upload.clone()).unwrap();
    assert_eq!(host.try_recv().unwrap(), passkey);
    assert_eq!(host.try_recv().unwrap(), upload);
    // KeyMint's root key is never asked for on the control channel, even by the agent.
    let keymint = frame(Body::KeymintRootKeyRequest(KeyMintRootKeyRequest {}));
    assert!(router.from_guest(AGENT, keymint).is_err());
    assert!(host.try_recv().is_err());
}

#[test]
fn nfr1_the_daemon_fills_in_each_listed_process_share_of_the_system_disk() {
    use dsa_protocol::control::{GuestMemory, ProcessMemory};
    let (to_host, host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Ok(())).on_dax_share(|pid| match pid {
        655 => Some(80 * 1024),
        3433 => Some(12 * 1024),
        // A process that ended before the daemon read it.
        _ => None,
    });
    let process = |pid: i32, name: &str| ProcessMemory {
        pid,
        name: name.into(),
        pss_kb: 100 * 1024,
        ..ProcessMemory::default()
    };
    let report = frame(Body::GuestMemory(GuestMemory {
        top_processes: vec![
            process(655, "system"),
            process(3433, "com.android.settings"),
            process(9999, "gone"),
        ],
        ..GuestMemory::default()
    }));
    router.from_guest(AGENT, report).unwrap();
    let sent = dsa_protocol::decode(&host.try_recv().unwrap()).unwrap();
    let Some(Body::GuestMemory(memory)) = sent.body else {
        panic!("expected GuestMemory, got {sent:?}");
    };
    let shares: Vec<(i32, u64)> = memory
        .top_processes
        .iter()
        .map(|p| (p.pid, p.dax_pss_kb))
        .collect();
    assert_eq!(shares, [(655, 80 * 1024), (3433, 12 * 1024), (9999, 0)]);
    // Never more than the process's PSS, which it is part of.
    let (to_host, host) = dsa_guest_channeld::to_host::channel();
    let router = Router::new(to_host, |_| Ok(())).on_dax_share(|_| Some(500 * 1024));
    router
        .from_guest(
            AGENT,
            frame(Body::GuestMemory(GuestMemory {
                top_processes: vec![process(655, "system")],
                ..GuestMemory::default()
            })),
        )
        .unwrap();
    let sent = dsa_protocol::decode(&host.try_recv().unwrap()).unwrap();
    let Some(Body::GuestMemory(memory)) = sent.body else {
        panic!("expected GuestMemory");
    };
    assert_eq!(memory.top_processes[0].dax_pss_kb, 100 * 1024);
}

#[test]
fn nfr1_without_a_dax_source_the_memory_report_passes_unchanged() {
    use dsa_protocol::control::{GuestMemory, ProcessMemory};
    let (router, host) = router();
    let report = frame(Body::GuestMemory(GuestMemory {
        top_processes: vec![ProcessMemory {
            pid: 655,
            pss_kb: 1024,
            ..ProcessMemory::default()
        }],
        ..GuestMemory::default()
    }));
    router.from_guest(AGENT, report.clone()).unwrap();
    assert_eq!(host.try_recv().unwrap(), report);
}

const BLUETOOTH_HAL: Peer = Peer(900);

fn bluetooth_use(radio: bool, hal: bool) -> Vec<u8> {
    frame(Body::BluetoothUse(BluetoothUse {
        radio,
        hal,
        busy: false,
    }))
}

#[test]
fn fr26_the_host_hears_what_the_agent_and_the_bluetooth_hal_use_together() {
    let (router, host) = router();
    router.subscribe(AGENT, Arc::new(Recorder::default()));
    let hal = router.subscribe(BLUETOOTH_HAL, Arc::new(Recorder::default()));

    // An app that uses Bluetooth opens; then Android's stack starts.
    router
        .from_guest(AGENT, bluetooth_use(true, false))
        .unwrap();
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_use(false, true))
        .unwrap();
    assert_eq!(
        apart_from_boot(&host),
        vec![bluetooth_use(true, false), bluetooth_use(true, true)]
    );

    // A host that connects again learns it.
    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![bluetooth_use(true, true)]);

    // The HAL exits once the stack lets it go: the host lets go of what it ran for it.
    assert!(router.remove(hal));
    assert_eq!(apart_from_boot(&host), vec![bluetooth_use(true, false)]);

    // The last app closes: nothing uses Bluetooth, and a host that connects hears nothing.
    router
        .from_guest(AGENT, bluetooth_use(false, false))
        .unwrap();
    assert_eq!(apart_from_boot(&host), vec![bluetooth_use(false, false)]);
    router.host_connected();
    assert!(apart_from_boot(&host).is_empty());
}

#[test]
fn fr26_bluetooth_data_from_the_host_reaches_only_the_processes_that_use_bluetooth() {
    let (router, _host) = router();
    let composer = Arc::new(Recorder::default());
    let hal = Arc::new(Recorder::default());
    router.subscribe(COMPOSER, composer.clone());
    router.subscribe(BLUETOOTH_HAL, hal.clone());
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_use(false, true))
        .unwrap();
    let value = frame(Body::BluetoothGattValue(BluetoothGattValue {
        link: 1,
        handle: 3,
        value: vec![87],
        indication: false,
    }));
    router.from_host(&value);
    assert_eq!(hal.frames(), vec![value]);
    assert!(composer.frames().is_empty());
}

fn bluetooth_busy(hal: bool, busy: bool) -> Vec<u8> {
    frame(Body::BluetoothUse(BluetoothUse {
        radio: false,
        hal,
        busy,
    }))
}

#[test]
fn fr26_a_background_app_keeps_using_bluetooth_the_agent_hears_the_stack_is_busy() {
    let (router, host) = router();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    router.subscribe(BLUETOOTH_HAL, Arc::new(Recorder::default()));
    router
        .from_guest(AGENT, bluetooth_use(true, false))
        .unwrap();
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, false))
        .unwrap();
    // The stack holds a scan an app asked for, with no window open: the host and the agent
    // both hear it, together with what the agent itself said.
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, true))
        .unwrap();
    let together = frame(Body::BluetoothUse(BluetoothUse {
        radio: true,
        hal: true,
        busy: true,
    }));
    assert_eq!(apart_from_boot(&host).last(), Some(&together));
    assert_eq!(agent.frames().last(), Some(&together));
    // Told once: the same again is not repeated to the agent.
    let before = agent.frames().len();
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, true))
        .unwrap();
    assert_eq!(agent.frames().len(), before);
}

/// What the stack holds keeps Bluetooth on for an app without a window, so the agent hears it
/// whether or not an app of its own uses Bluetooth, and again when it starts anew. The HAL,
/// which never reads it, is not sent it.
#[test]
fn fr26_the_agent_hears_the_stack_is_busy_without_a_window_of_its_own() {
    let (router, _host) = router();
    let hal = Arc::new(Recorder::default());
    router.subscribe(BLUETOOTH_HAL, hal.clone());
    let first = Arc::new(Recorder::default());
    let first_agent = router.subscribe(AGENT, first.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, true))
        .unwrap();
    let busy = frame(Body::BluetoothUse(BluetoothUse {
        radio: false,
        hal: true,
        busy: true,
    }));
    let nothing = frame(Body::BluetoothUse(BluetoothUse::default()));
    assert_eq!(first.frames(), vec![nothing, busy.clone()]);

    // The agent's process ends and a new one connects: it hears what the stack still holds.
    assert!(router.remove(first_agent));
    let again = Arc::new(Recorder::default());
    router.subscribe(AGENT, again.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    assert_eq!(again.frames(), vec![busy]);
    assert!(hal.frames().is_empty());
}

/// An agent that has just started leaves Android's adapter as it is until it hears what the
/// stack holds, so it never turns the adapter off under an app's background scan. It hears
/// that once it connects even when nothing uses Bluetooth: otherwise it would never hear, and
/// an adapter the system left on would stay on.
#[test]
fn fr26_an_agent_that_connects_hears_the_stack_holds_nothing() {
    let (router, _host) = router();
    router.subscribe(BLUETOOTH_HAL, Arc::new(Recorder::default()));
    let first = Arc::new(Recorder::default());
    let first_agent = router.subscribe(AGENT, first.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    let nothing = frame(Body::BluetoothUse(BluetoothUse::default()));
    assert_eq!(first.frames(), vec![nothing.clone()]);

    // The HAL held a scan and let it go before the agent started again: the new agent hears
    // that nothing is held now.
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, true))
        .unwrap();
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(false, false))
        .unwrap();
    assert!(router.remove(first_agent));
    let again = Arc::new(Recorder::default());
    router.subscribe(AGENT, again.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    assert_eq!(again.frames(), vec![nothing]);
}

/// What the platform keeps to hear of the Bluetooth HAL's death, standing in for its binder:
/// it says when the router lets it go.
struct HalWatch(Arc<AtomicBool>);

impl Drop for HalWatch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

const ANOTHER_PROCESS: Peer = Peer(950);

/// A daemon that has just started while the Bluetooth HAL runs, with the platform's checks for
/// the agent and the HAL. Returns the router, the host's end, and whether the router has let
/// go of its watch on the HAL.
fn router_started_under_a_running_bluetooth_hal() -> (
    Router,
    dsa_guest_channeld::to_host::FromGuest,
    Arc<AtomicBool>,
) {
    let (to_host, host) = dsa_guest_channeld::to_host::channel();
    let only = |who: Peer, what: &'static str| {
        move |peer: Peer| {
            if peer == who {
                Ok(())
            } else {
                Err(format!("not the {what}"))
            }
        }
    };
    let router = Router::new(to_host, only(AGENT, "agent"))
        .bluetooth_hal_check(only(BLUETOOTH_HAL, "Bluetooth HAL"));
    let released = Arc::new(AtomicBool::new(false));
    router.bluetooth_hal_running(HalWatch(released.clone()));
    (router, host, released)
}

/// dsa-channeld restarts while Android's stack holds an app's background scan. The agent may
/// connect to the new daemon before the HAL does; the daemon does not know yet what the stack
/// holds, so it tells the agent nothing, and the agent leaves the adapter on. Once the HAL
/// says the stack holds the scan, the agent hears it.
#[test]
fn fr26_a_daemon_that_starts_again_tells_the_agent_nothing_until_the_running_bluetooth_hal_says_what_the_stack_holds(
) {
    let (router, host, released) = router_started_under_a_running_bluetooth_hal();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    assert!(agent.frames().is_empty());

    // What the agent itself uses is not the stack's word: the host hears it, the agent does
    // not hear it back.
    router
        .from_guest(AGENT, bluetooth_use(true, false))
        .unwrap();
    router
        .from_guest(AGENT, bluetooth_use(false, false))
        .unwrap();
    assert_eq!(
        apart_from_boot(&host),
        vec![bluetooth_use(true, false), bluetooth_use(false, false)]
    );
    assert!(agent.frames().is_empty());
    assert!(!released.load(Ordering::Relaxed));

    // The HAL subscribes to the new daemon and says the stack holds the scan.
    router.subscribe(BLUETOOTH_HAL, Arc::new(Recorder::default()));
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(true, true))
        .unwrap();
    assert_eq!(agent.frames(), vec![bluetooth_busy(true, true)]);
    assert!(released.load(Ordering::Relaxed));
}

/// The HAL ran but the stack had it closed: once the HAL says so, the agent hears that nothing
/// is held, which lets it turn the adapter off. No other process's word ends the wait.
#[test]
fn fr26_a_daemon_that_starts_again_tells_the_agent_the_stack_holds_nothing_once_the_bluetooth_hal_says_so(
) {
    let (router, _host, released) = router_started_under_a_running_bluetooth_hal();
    let agent = Arc::new(Recorder::default());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();

    router.subscribe(ANOTHER_PROCESS, Arc::new(Recorder::default()));
    router
        .from_guest(ANOTHER_PROCESS, bluetooth_busy(false, false))
        .unwrap();
    assert!(agent.frames().is_empty());
    assert!(!released.load(Ordering::Relaxed));

    router.subscribe(BLUETOOTH_HAL, Arc::new(Recorder::default()));
    router
        .from_guest(BLUETOOTH_HAL, bluetooth_busy(false, false))
        .unwrap();
    let nothing = frame(Body::BluetoothUse(BluetoothUse::default()));
    assert_eq!(agent.frames(), vec![nothing]);
    assert!(released.load(Ordering::Relaxed));
}

/// The HAL that ran when the daemon started dies before it reaches the new daemon: the stack
/// holds nothing through it, the agent hears so, and an agent that connects later hears at once.
#[test]
fn fr26_a_daemon_that_starts_again_tells_the_agent_the_stack_holds_nothing_once_the_bluetooth_hal_dies(
) {
    let (router, _host, released) = router_started_under_a_running_bluetooth_hal();
    let first = Arc::new(Recorder::default());
    let first_agent = router.subscribe(AGENT, first.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    assert!(first.frames().is_empty());

    router.bluetooth_hal_gone();
    let nothing = frame(Body::BluetoothUse(BluetoothUse::default()));
    assert_eq!(first.frames(), vec![nothing.clone()]);
    assert!(released.load(Ordering::Relaxed));
    // A death heard twice says nothing more.
    router.bluetooth_hal_gone();
    assert_eq!(first.frames(), vec![nothing.clone()]);

    assert!(router.remove(first_agent));
    let again = Arc::new(Recorder::default());
    router.subscribe(AGENT, again.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    assert_eq!(again.frames(), vec![nothing]);
}

/// Only the Bluetooth HAL's domain ends the wait: the kernel names a caller's domain, so no
/// other process can pass for the HAL.
#[test]
fn fr26_the_bluetooth_hal_is_told_by_its_domain() {
    assert_eq!(
        bluetooth_hal_caller(Some("u:r:hal_bluetooth_default:s0")),
        Ok(())
    );
    assert!(bluetooth_hal_caller(Some("u:r:platform_app:s0:c512,c768")).is_err());
    assert!(bluetooth_hal_caller(Some("u:r:hal_bluetooth_default_exec:s0")).is_err());
    assert!(bluetooth_hal_caller(Some("u:object_r:hal_bluetooth_default:s0")).is_err());
    assert!(bluetooth_hal_caller(None).is_err());
}

const RADIO_HAL: Peer = Peer(960);

/// A daemon whose platform knows the radio HAL, with the HAL and the agent subscribed.
fn router_with_a_radio_hal() -> (
    Router,
    dsa_guest_channeld::to_host::FromGuest,
    Arc<Recorder>,
    Arc<Recorder>,
) {
    let (router, host) = router();
    let router = router.radio_hal_check(|peer| {
        if peer == RADIO_HAL {
            Ok(())
        } else {
            Err("not the radio HAL".to_string())
        }
    });
    let radio = Arc::new(Recorder::default());
    let agent = Arc::new(Recorder::default());
    router.subscribe(RADIO_HAL, radio.clone());
    router.subscribe(AGENT, agent.clone());
    router.from_guest(AGENT, agent_connected()).unwrap();
    apart_from_boot(&host);
    // What every agent is told as it connects, such as whether Bluetooth is in use.
    agent.frames.lock().unwrap().clear();
    (router, host, radio, agent)
}

fn cellular_listening(listening: bool) -> Vec<u8> {
    frame(Body::CellularListening(CellularListening { listening }))
}

/// A text message, the SIM and the end of a message, as the host sends them.
fn from_the_modem() -> [Vec<u8>; 3] {
    [
        frame(Body::HostCellular(HostCellular {
            number: "+15550100".into(),
            ..Default::default()
        })),
        frame(Body::CellularReceived(CellularReceived {
            id: 1,
            pdu: vec![0, 4, 1],
        })),
        frame(Body::CellularSent(CellularSent {
            id: 1,
            ..Default::default()
        })),
    ]
}

#[test]
fn fr62_only_the_radio_hal_hears_the_modem() {
    let (router, host, radio, agent) = router_with_a_radio_hal();
    // Before it listens, nobody does.
    for said in from_the_modem() {
        router.from_host(&said);
    }
    assert!(radio.frames().is_empty() && agent.frames().is_empty());

    router
        .from_guest(RADIO_HAL, cellular_listening(true))
        .unwrap();
    assert_eq!(apart_from_boot(&host), vec![cellular_listening(true)]);
    let late = Arc::new(Recorder::default());
    router.subscribe(ANOTHER_PROCESS, late.clone());
    for said in from_the_modem() {
        router.from_host(&said);
    }
    assert_eq!(radio.frames(), from_the_modem());
    assert!(agent.frames().is_empty() && late.frames().is_empty());
}

#[test]
fn fr62_only_the_radio_hal_sends_messages_and_answers_for_them() {
    let (router, host, _radio, _agent) = router_with_a_radio_hal();
    let send = frame(Body::CellularSend(CellularSend {
        id: 1,
        pdu: vec![0, 1, 0],
    }));
    let answer = frame(Body::CellularAcknowledge(CellularAcknowledge {
        id: 1,
        has_it: true,
    }));
    let room = frame(Body::CellularRoom(CellularRoom {}));
    for said in [&send, &answer, &room, &cellular_listening(true)] {
        assert!(matches!(
            router.from_guest(AGENT, said.clone()),
            Err(SendError::NotAllowed(_))
        ));
    }
    // Nor the HAL itself before it listens, nor what is the host's to say.
    assert!(router.from_guest(RADIO_HAL, send.clone()).is_err());
    router
        .from_guest(RADIO_HAL, cellular_listening(true))
        .unwrap();
    for said in from_the_modem() {
        assert!(router.from_guest(RADIO_HAL, said).is_err());
    }
    apart_from_boot(&host);
    for said in [&send, &answer, &room] {
        router.from_guest(RADIO_HAL, said.clone()).unwrap();
    }
    assert_eq!(apart_from_boot(&host), vec![send, answer, room]);

    // A system whose platform knows no radio HAL has none.
    let (router, _host) = self::router();
    router.subscribe(RADIO_HAL, Arc::new(Recorder::default()));
    assert!(router
        .from_guest(RADIO_HAL, cellular_listening(true))
        .is_err());
}

#[test]
fn fr62_the_host_hears_that_the_radio_hal_is_gone_and_a_new_host_that_it_is_there() {
    let (router, host, radio, _agent) = router_with_a_radio_hal();
    router
        .from_guest(RADIO_HAL, cellular_listening(true))
        .unwrap();
    apart_from_boot(&host);
    router.host_connected();
    assert_eq!(apart_from_boot(&host), vec![cellular_listening(true)]);
    // The HAL hears that what the host before had not answered has no answer.
    assert_eq!(
        radio.frames(),
        vec![frame(Body::HostCellular(HostCellular::default()))]
    );

    radio.die();
    router.from_host(&from_the_modem()[1]);
    assert_eq!(apart_from_boot(&host), vec![cellular_listening(false)]);
    router.host_connected();
    assert!(apart_from_boot(&host).is_empty());

    // It says itself that it stops, too.
    router.subscribe(RADIO_HAL, Arc::new(Recorder::default()));
    for listening in [true, false] {
        router
            .from_guest(RADIO_HAL, cellular_listening(listening))
            .unwrap();
        assert_eq!(apart_from_boot(&host), vec![cellular_listening(listening)]);
    }
}

#[test]
fn fr62_the_radio_hal_is_told_by_its_domain() {
    assert_eq!(radio_hal_caller(Some("u:r:hal_radio_default:s0")), Ok(()));
    for other in [
        "u:r:radio:s0",
        "u:r:hal_radio_default_exec:s0",
        "u:object_r:hal_radio_default:s0",
        "u:r:platform_app:s0:c512,c768",
    ] {
        assert!(radio_hal_caller(Some(other)).is_err(), "{other}");
    }
    assert!(radio_hal_caller(None).is_err());
}

/// The guest's mouse, keeping every report it is given.
struct MouseRecorder(Arc<Mutex<Vec<Vec<dsa_guest_channeld::gamepad::InputEvent>>>>);

impl dsa_guest_channeld::guest_mouse::MouseDevice for MouseRecorder {
    fn write(&mut self, events: &[dsa_guest_channeld::gamepad::InputEvent]) -> Result<(), String> {
        self.0.lock().unwrap().push(events.to_vec());
        Ok(())
    }
}

#[test]
fn fr5_the_agent_alone_moves_the_guests_mouse_and_its_buttons_go_up_with_the_host_or_the_agent() {
    use dsa_guest_channeld::guest_mouse::{GuestMouse, BTN_LEFT};
    let (router, _host) = router();
    let written = Arc::new(Mutex::new(Vec::new()));
    let mouse = Arc::new(GuestMouse::new(Box::new(MouseRecorder(written.clone()))));
    let router = router.on_guest_mouse(Some(mouse.clone()));
    let agent = Arc::new(Recorder::default());
    let id = router.subscribe(AGENT, agent);
    router.from_guest(AGENT, agent_connected()).unwrap();

    // Only the agent, and only the calls there are.
    assert!(matches!(
        router.mouse(COMPOSER, 0, 0.0, 0.0, 0, 0, 0),
        Err(SendError::NotAllowed(_))
    ));
    assert!(matches!(
        router.mouse(AGENT, 1, 5.0, 5.0, 1, 0, 0),
        Err(SendError::Malformed(_))
    ));
    assert!(matches!(
        router.mouse(AGENT, 7, 5.0, 5.0, 0, 0, 0),
        Err(SendError::Malformed(_))
    ));
    router.mouse(AGENT, 0, 5.0, 5.0, 1, 0, 0).unwrap();
    assert_eq!(mouse.buttons(), 1);

    // The host goes away: the button goes up.
    router.host_lost();
    assert_eq!(mouse.buttons(), 0);
    let release = written.lock().unwrap().last().unwrap().clone();
    assert_eq!(release[0].code, BTN_LEFT);
    assert_eq!(release[0].value, 0);

    // The agent goes away: its button goes up.
    router.host_connected();
    router.mouse(AGENT, 0, 6.0, 5.0, 1, 0, 0).unwrap();
    assert!(router.remove(id));
    assert_eq!(mouse.buttons(), 0);
}
