//! How a host's windows keep up with the user's key maps: they watch them on the service's
//! local API ([`HostApiClient::watch_key_maps`]), so a change made on the Games page, from
//! `dsa keymap` or by another window reaches every open window at once, and they keep the maps
//! the user makes on the game ([`KeyMapSaver`]).
//!
//! One thread waits on the watch and does nothing else. Saving runs on a thread of its own only
//! while a map waits to be kept, and ends with the last one, or when the service cannot be
//! reached; the next watch that begins starts it again. Nothing waits on a timer.
//!
//! Nothing here names a host operating system API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_transport::{Connector, Stop};

use crate::follower::{Reconnect, ServiceStarts};
use crate::host_api::{ClientError, HostApiClient};
use crate::key_map::KeyMap;

/// Makes a connection to the service's local API.
pub type Connect = Arc<dyn Fn() -> Box<dyn Connector> + Send + Sync>;

/// Writes a line to the host's log.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// How long reading or saving the maps waits for the service.
const API_TIMEOUT: Duration = Duration::from_secs(5);

/// Watches the user's key maps on a thread named `thread`, as `build`: `on_maps` gets every map
/// once the watch begins (and again after the service comes back) and each time one changes.
/// The watch is made again as [`Reconnect`] says: at once after a watch that ended, and after
/// a try that could not reach the service only once `starts` says the service listens, so a
/// service that is away wakes nothing. Each watch that begins, and each change it brings,
/// tells `saver` the service is there, so a map it could not keep is kept then. The thread
/// lives as long as the process.
pub fn follow(
    connect: Connect,
    mut starts: Box<dyn ServiceStarts>,
    build: &'static str,
    thread: &str,
    on_maps: Box<dyn Fn(Vec<KeyMap>) + Send>,
    saver: KeyMapSaver,
    log: Log,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            // The watch follows the maps for as long as the process runs.
            let never = Stop::new();
            let mut reach = Reconnect::new(&mut *starts);
            let mut warned = false;
            while reach.next(&never) {
                let mut connector = connect();
                let watch = HostApiClient::connect(&mut *connector, build, API_TIMEOUT)
                    .and_then(|client| client.watch_key_maps());
                let (maps, mut changes) = match watch {
                    Ok(watch) => watch,
                    Err(why) => {
                        if !warned {
                            log(&format!("key map: cannot reach the service: {why}"));
                            warned = true;
                        }
                        continue;
                    }
                };
                warned = false;
                on_maps(maps);
                saver.resume();
                loop {
                    match changes.changed() {
                        Ok(maps) => {
                            on_maps(maps);
                            saver.resume();
                        }
                        Err(why) => {
                            log(&format!("key map: the watch of the maps ended: {why}"));
                            break;
                        }
                    }
                }
                reach.ended();
            }
        })
        .map(|_| ())
}

struct Saving {
    /// The latest map of each app waiting to be kept.
    waiting: Vec<KeyMap>,
    /// Whether a thread is keeping them.
    running: bool,
}

/// Keeps the maps the user makes on the game in the service, in order, the latest of each app
/// winning; a thread runs only while one waits.
#[derive(Clone)]
pub struct KeyMapSaver {
    connect: Connect,
    build: &'static str,
    log: Log,
    saving: Arc<Mutex<Saving>>,
}

impl KeyMapSaver {
    pub fn new(connect: Connect, build: &'static str, log: Log) -> KeyMapSaver {
        KeyMapSaver {
            connect,
            build,
            log,
            saving: Arc::new(Mutex::new(Saving {
                waiting: Vec::new(),
                running: false,
            })),
        }
    }

    /// Keeps `map` in the service, after any map handed in before it.
    pub fn save(&self, map: KeyMap) {
        let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        saving
            .waiting
            .retain(|known| known.package_name != map.package_name);
        saving.waiting.push(map);
        self.start(saving);
    }

    /// The service is there (a watch of the maps began, or brought a change): keeps the maps
    /// that could not be kept while it was away.
    pub fn resume(&self) {
        let saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        if !saving.waiting.is_empty() {
            self.start(saving);
        }
    }

    /// Starts the thread that keeps the waiting maps, unless it runs already.
    fn start(&self, mut saving: std::sync::MutexGuard<'_, Saving>) {
        if saving.running {
            return;
        }
        saving.running = true;
        drop(saving);
        let saver = self.clone();
        let started = std::thread::Builder::new()
            .name("dsa-key-map-save".into())
            .spawn(move || saver.run());
        if let Err(why) = started {
            (self.log)(&format!("key map: could not start keeping the map: {why}"));
            self.saving
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .running = false;
        }
    }

    /// Whether maps wait to be kept, for a test.
    pub fn waiting(&self) -> usize {
        self.saving
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiting
            .len()
    }

    fn run(&self) {
        loop {
            let next = {
                let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
                if saving.waiting.is_empty() {
                    saving.running = false;
                    return;
                }
                saving.waiting.remove(0)
            };
            let mut connector = (self.connect)();
            let saved = HostApiClient::connect(&mut *connector, self.build, API_TIMEOUT)
                .and_then(|mut client| client.set_key_map(&next));
            match saved {
                Ok(_) => {}
                // The service read the map and turned it down: trying it again changes nothing.
                Err(ClientError::Service { detail, .. }) => (self.log)(&format!(
                    "key map: the service did not keep the map: {detail}"
                )),
                Err(why) => {
                    (self.log)(&format!("key map: the map was not kept yet: {why}"));
                    // Kept for when the watch of the maps says the service is there again,
                    // unless a newer map of the app came meanwhile; the thread ends until then.
                    let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
                    if !saving
                        .waiting
                        .iter()
                        .any(|known| known.package_name == next.package_name)
                    {
                        saving.waiting.insert(0, next);
                    }
                    saving.running = false;
                    return;
                }
            }
        }
    }
}
