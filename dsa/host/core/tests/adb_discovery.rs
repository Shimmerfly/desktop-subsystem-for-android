//! Developer mode's auto-connect against a fake adb server that speaks the server protocol on
//! the loopback address.

use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::adb_discovery::fake::FakeAdbServer;
use dsa_host_core::adb_discovery::{AutoConnect, AutoConnectState, AutoConnectWatcher, Wanted};
use dsa_host_core::queue::Bell;

const PORT: u16 = 58526;
const SERIAL: &str = "127.0.0.1:58526";
const CONNECT: &str = "host:connect:127.0.0.1:58526";
const DISCONNECT: &str = "host:disconnect:127.0.0.1:58526";

fn on() -> Wanted {
    Wanted {
        developer_mode_port: Some(PORT),
        auto_connect: true,
        guest_ready: true,
    }
}

fn developer_mode_off() -> Wanted {
    Wanted {
        developer_mode_port: None,
        ..on()
    }
}

/// Waits until the end of the server instance `auto` watches has reached its tracking
/// connection, which rings `auto`'s bell.
fn settle(auto: &AutoConnect) {
    let bell = auto.bell();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = 0;
    while !auto.watched_server_ended() {
        assert!(
            Instant::now() < deadline,
            "the end of the adb server never reached its tracking connection"
        );
        bell.wait_until(&mut seen, Some(deadline));
    }
}

#[test]
fn fr20_auto_connect_attaches_dsa_when_developer_mode_turns_on() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForAndroid);
    assert_eq!(server.requests_starting("host:connect:"), vec![CONNECT]);
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert_eq!(
        server.requests_starting("host:connect:").len(),
        1,
        "a listed device is not connected again"
    );
    assert!(server
        .requests()
        .iter()
        .any(|request| request == "host:devices"));
}

#[test]
fn fr20_auto_connect_leaves_a_device_the_user_connected_as_it_is() {
    let server = FakeAdbServer::start();
    server.add(SERIAL, "device");
    let mut auto = AutoConnect::new(server.link());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert!(server.requests_starting("host:connect:").is_empty());
}

#[test]
fn fr20_auto_connect_waits_for_an_adb_server_and_attaches_when_one_starts() {
    let server = FakeAdbServer::start();
    server.stop();
    let mut auto = AutoConnect::new(server.link());
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForServer);
    server.restart();
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForAndroid);
    assert_eq!(server.requests_starting("host:connect:"), vec![CONNECT]);
}

#[test]
fn fr20_auto_connect_attaches_again_after_the_adb_server_restarts() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);

    // Stopped and seen stopped.
    server.stop();
    settle(&auto);
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForServer);
    server.restart();
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert_eq!(server.requests_starting("host:connect:").len(), 2);

    // Restarted between two looks: the new server lists nothing, and is a new instance.
    server.restart();
    settle(&auto);
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert_eq!(server.requests_starting("host:connect:").len(), 3);
}

#[test]
fn fr20_auto_connect_stays_away_after_the_users_disconnect_until_the_server_restarts() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);

    // adb disconnect 127.0.0.1:58526
    server.forget(SERIAL);
    for _ in 0..5 {
        assert_eq!(auto.look(on()), AutoConnectState::Detached);
    }
    assert_eq!(
        server.requests_starting("host:connect:").len(),
        1,
        "no connect while the same server runs"
    );

    server.restart();
    settle(&auto);
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForAndroid);
    assert_eq!(server.requests_starting("host:connect:").len(), 2);
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
}

#[test]
fn fr20_a_device_that_never_became_ready_is_not_taken_for_the_users_disconnect() {
    let server = FakeAdbServer::start();
    server.connect_as("offline");
    let mut auto = AutoConnect::new(server.link());
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::WaitingForAndroid);
    // The server gives up on it.
    server.forget(SERIAL);
    server.connect_as("device");
    let mut state = AutoConnectState::Off;
    for _ in 0..4 {
        state = auto.look(on());
        if state == AutoConnectState::Attached {
            break;
        }
    }
    assert_eq!(state, AutoConnectState::Attached);
    assert_eq!(server.requests_starting("host:connect:").len(), 2);
}

#[test]
fn fr20_auto_connect_detaches_dsa_when_developer_mode_turns_off() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    assert_eq!(auto.look(developer_mode_off()), AutoConnectState::Off);
    assert_eq!(
        server.requests_starting("host:disconnect:"),
        vec![DISCONNECT]
    );
    assert!(server.devices().is_empty());

    // Off stays quiet.
    let before = server.connections();
    auto.look(developer_mode_off());
    auto.look(developer_mode_off());
    assert_eq!(server.connections(), before);
}

#[test]
fn fr20_a_new_adb_port_detaches_the_old_one_and_attaches_the_new_one() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    auto.look(on());
    auto.look(on());
    let moved = Wanted {
        developer_mode_port: Some(58527),
        ..on()
    };
    auto.look(moved);
    assert_eq!(
        server.requests_starting("host:disconnect:"),
        vec![DISCONNECT]
    );
    assert_eq!(
        server.requests_starting("host:connect:"),
        vec![CONNECT, "host:connect:127.0.0.1:58527"]
    );
    assert_eq!(auto.look(moved), AutoConnectState::Attached);
}

#[test]
fn fr20_auto_connect_does_not_connect_while_android_is_not_running() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    let stopped = Wanted {
        guest_ready: false,
        ..on()
    };
    assert_eq!(auto.look(stopped), AutoConnectState::WaitingForAndroid);
    assert!(server.requests_starting("host:connect:").is_empty());

    // Attached, then Android stops and the server drops it: not the user's doing.
    auto.look(on());
    assert_eq!(auto.look(on()), AutoConnectState::Attached);
    auto.look(stopped);
    server.forget(SERIAL);
    auto.look(stopped);
    auto.look(on());
    assert_eq!(server.requests_starting("host:connect:").len(), 2);
}

#[test]
fn fr20_nothing_is_sent_when_auto_connect_is_off() {
    let server = FakeAdbServer::start();
    let mut auto = AutoConnect::new(server.link());
    let off = Wanted {
        auto_connect: false,
        ..on()
    };
    for _ in 0..3 {
        assert_eq!(auto.look(off), AutoConnectState::Off);
    }
    // Developer mode turning off with auto-connect off sends nothing either.
    auto.look(Wanted {
        developer_mode_port: None,
        ..off
    });
    assert_eq!(server.connections(), 0);
    assert!(server.requests().is_empty());
}

/// Whether `watcher` comes to `state` within 10 s, looking again each time its state changes
/// ([`AutoConnectWatcher::on_change`]).
fn wait_for(watcher: &AutoConnectWatcher, state: AutoConnectState) -> bool {
    let changed = Bell::new();
    let told = changed.clone();
    watcher.on_change(Box::new(move || told.ring()));
    let deadline = Instant::now() + Duration::from_secs(10);
    // Told from now on, so a change after the first look is not missed.
    let mut seen = 0;
    while Instant::now() < deadline {
        if watcher.state() == state {
            return true;
        }
        changed.wait_until(&mut seen, Some(deadline));
    }
    watcher.state() == state
}

#[test]
fn fr20_the_watcher_attaches_on_enable_and_detaches_on_disable() {
    let server = FakeAdbServer::start();
    let watcher = AutoConnectWatcher::start(
        server.link(),
        std::sync::Arc::new(|| true),
        Duration::from_millis(20),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(server.connections(), 0, "developer mode starts off");
    watcher.set_developer_mode(Some(PORT));
    assert!(wait_for(&watcher, AutoConnectState::Attached));
    watcher.set_developer_mode(None);
    assert!(wait_for(&watcher, AutoConnectState::Off));
    assert_eq!(
        server.requests_starting("host:disconnect:"),
        vec![DISCONNECT]
    );
}

#[test]
fn fr20_the_watcher_sends_nothing_while_auto_connect_is_off() {
    let server = FakeAdbServer::start();
    let watcher = AutoConnectWatcher::start(
        server.link(),
        std::sync::Arc::new(|| true),
        Duration::from_millis(20),
    )
    .unwrap();
    watcher.set_auto_connect(false);
    watcher.set_developer_mode(Some(PORT));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(watcher.state(), AutoConnectState::Off);
    drop(watcher);
    assert_eq!(server.connections(), 0);
}

#[test]
fn fr20_ending_the_watcher_detaches_dsa() {
    let server = FakeAdbServer::start();
    let watcher = AutoConnectWatcher::start(
        server.link(),
        std::sync::Arc::new(|| true),
        Duration::from_millis(20),
    )
    .unwrap();
    watcher.set_developer_mode(Some(PORT));
    assert!(wait_for(&watcher, AutoConnectState::Attached));
    drop(watcher);
    assert_eq!(
        server.requests_starting("host:disconnect:"),
        vec![DISCONNECT]
    );
}

/// Longer than any test runs: a watcher that needed its timer would never get there.
const NEVER: Duration = Duration::from_secs(3600);

#[test]
fn nfr3_with_an_adb_server_running_the_watcher_looks_only_when_something_changes() {
    let server = FakeAdbServer::start();
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guest_ready = {
        let ready = std::sync::Arc::clone(&ready);
        std::sync::Arc::new(move || ready.load(std::sync::atomic::Ordering::SeqCst))
    };
    let watcher = AutoConnectWatcher::start(server.link(), guest_ready, NEVER).unwrap();
    watcher.set_developer_mode(Some(PORT));
    assert!(wait_for(&watcher, AutoConnectState::WaitingForAndroid));
    // Android became ready: its state's bell makes the watcher look, with no timer.
    ready.store(true, std::sync::atomic::Ordering::SeqCst);
    watcher.bell().ring();
    assert!(wait_for(&watcher, AutoConnectState::Attached));
    // The user detaches it: the server's new list wakes the watcher.
    server.forget(SERIAL);
    assert!(wait_for(&watcher, AutoConnectState::Detached));
    // The server ends: its tracking connection's end wakes the watcher.
    server.stop();
    assert!(wait_for(&watcher, AutoConnectState::WaitingForServer));
}
