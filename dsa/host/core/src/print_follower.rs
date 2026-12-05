//! The follower that shows the host's print dialog for the print jobs of the user's Android,
//! the same on every host.
//!
//! It watches the print jobs over the local API, with no time limit, and reconnects whenever
//! the connection ends; the stop ends the watch at once through the connection's closer. Each
//! job an app starts gets a [`PrintJobLink`] and a thread of its own, on which the host's
//! [`PrintRun`] shows its dialog, so the watch goes on while a dialog is open. The dialog asks
//! for the app's document through the link each time the user's choices change it, and waits
//! for it there; the follower hands each document, failed layout and withdrawal that comes on
//! the watch to the link of its job, which wakes the dialog. What became of the job goes back to
//! Android through a new connection.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use dsa_transport::{Connector, Stop};

use crate::follower::wait;
use crate::host_api::{ClientError, HostApiClient, UNTIL_CLOSED};
use crate::print::{PrintDocument, PrintEvent, PrintLayout, PrintOutcome, PrintRequest};

/// Shows the host's print dialog for one job and prints it, and says what became of it. It
/// asks for the document through the link, and may block until the user answers.
pub type PrintRun = Arc<dyn Fn(Arc<PrintJobLink>) -> PrintOutcome + Send + Sync>;

/// Where a message to the log goes.
pub type PrintLog = Arc<dyn Fn(&str) + Send + Sync>;

/// The connector to the service that the follower and its jobs share; each connection is made
/// while it is held, and used without it.
pub type PrintConnect = Arc<Mutex<Box<dyn Connector>>>;

/// A new connection to the service.
fn client(
    connect: &PrintConnect,
    following: &PrintFollowing,
) -> Result<HostApiClient, ClientError> {
    let mut connector = connect.lock().unwrap_or_else(|e| e.into_inner());
    HostApiClient::connect(&mut **connector, following.build, following.answer)
}

/// Asks Android for a layout of the job: the layout's number and the layout.
type Ask = Box<dyn Fn(u32, &PrintLayout) -> Result<(), String> + Send + Sync>;

/// How a host's follower talks to the service.
pub struct PrintFollowing {
    /// What the follower calls itself to the service.
    pub build: &'static str,
    /// How long a request to the service is waited for.
    pub answer: Duration,
    /// How long to wait before connecting again after the service could not be reached. There
    /// is no event for a port that opens; the stop ends the wait at once.
    pub retry: Duration,
    /// The name of each job's thread.
    pub thread_name: &'static str,
}

/// Why a layout's document did not come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    /// The job is gone from Android: canceled there, or Android or the service stopped.
    Withdrawn,
    /// The dialog asked for a newer layout before this one's document came.
    Superseded,
    /// Android could not be asked, or the app could not make the document; the reason.
    Failed(String),
}

impl LinkError {
    /// What became of the job when its dialog stops for this error.
    pub fn outcome(self) -> PrintOutcome {
        match self {
            LinkError::Withdrawn | LinkError::Superseded => PrintOutcome::Canceled,
            LinkError::Failed(why) => PrintOutcome::Failed(why),
        }
    }
}

#[derive(Default)]
struct LinkState {
    /// The number of the newest layout asked for; 0 before the first.
    latest: u32,
    /// The newest document that came.
    document: Option<Arc<PrintDocument>>,
    /// The newest layout the app could not make, and why.
    failed: Option<(u32, String)>,
    withdrawn: bool,
}

/// One print job's line between its dialog and Android: the dialog asks for layouts and waits
/// for their documents; the follower delivers what comes. Waiting sleeps until something is
/// delivered: nothing wakes it on a timer.
pub struct PrintJobLink {
    request: PrintRequest,
    ask: Ask,
    state: Mutex<LinkState>,
    changed: Condvar,
    /// Runs once when the job is withdrawn, so a dialog that waits on its own window closes.
    withdrawn: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl PrintJobLink {
    /// A link for `request` whose layouts are asked for with `ask`.
    pub fn new(
        request: PrintRequest,
        ask: impl Fn(u32, &PrintLayout) -> Result<(), String> + Send + Sync + 'static,
    ) -> Arc<PrintJobLink> {
        Arc::new(PrintJobLink {
            request,
            ask: Box::new(ask),
            state: Mutex::new(LinkState::default()),
            changed: Condvar::new(),
            withdrawn: Mutex::new(None),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The job the dialog is for.
    pub fn request(&self) -> &PrintRequest {
        &self.request
    }

    /// Asks Android for the document laid out as `layout`, and returns the layout's number,
    /// which its document will carry. A newer layout replaces this one.
    pub fn lay_out(&self, layout: &PrintLayout) -> Result<u32, LinkError> {
        let layout_id = {
            let mut state = self.state();
            if state.withdrawn {
                return Err(LinkError::Withdrawn);
            }
            state.latest = state.latest.wrapping_add(1).max(1);
            state.latest
        };
        self.changed.notify_all();
        (self.ask)(layout_id, layout).map_err(LinkError::Failed)?;
        Ok(layout_id)
    }

    /// Waits for the document of the layout `layout_id`.
    pub fn document(&self, layout_id: u32) -> Result<Arc<PrintDocument>, LinkError> {
        let mut state = self.state();
        loop {
            if state.withdrawn {
                return Err(LinkError::Withdrawn);
            }
            if let Some(document) = &state.document {
                if document.layout_id == layout_id {
                    return Ok(Arc::clone(document));
                }
            }
            if let Some((failed, why)) = &state.failed {
                if *failed == layout_id {
                    return Err(LinkError::Failed(why.clone()));
                }
            }
            if state.latest != layout_id {
                return Err(LinkError::Superseded);
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Asks for the document laid out as `layout`, and waits for it.
    pub fn lay_out_and_wait(&self, layout: &PrintLayout) -> Result<Arc<PrintDocument>, LinkError> {
        let layout_id = self.lay_out(layout)?;
        self.document(layout_id)
    }

    /// The newest document that came, if any.
    pub fn latest_document(&self) -> Option<Arc<PrintDocument>> {
        self.state().document.clone()
    }

    /// Whether the job is gone from Android.
    pub fn is_withdrawn(&self) -> bool {
        self.state().withdrawn
    }

    /// Runs `close` when the job is withdrawn, or at once when it already is. Only the last
    /// one set runs.
    pub fn on_withdrawn(&self, close: impl FnOnce() + Send + 'static) {
        let already = {
            let state = self.state();
            if !state.withdrawn {
                *self.withdrawn.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(close));
                return;
            }
            close
        };
        already();
    }

    /// Hands the link what came on the watch for its job, and wakes the dialog.
    pub fn deliver(&self, event: PrintEvent) {
        let mut close = None;
        {
            let mut state = self.state();
            match event {
                PrintEvent::Document(document) => state.document = Some(Arc::new(document)),
                PrintEvent::LayoutFailed { layout_id, why, .. } => {
                    state.failed = Some((layout_id, why))
                }
                PrintEvent::Withdrawn { .. } => {
                    state.withdrawn = true;
                    close = self
                        .withdrawn
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                }
                PrintEvent::Job(_) => {}
            }
        }
        self.changed.notify_all();
        if let Some(close) = close {
            close();
        }
    }
}

/// The open jobs' links, by the service's number for the job.
type Links = Arc<Mutex<HashMap<u32, Arc<PrintJobLink>>>>;

fn links_of(links: &Links) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<PrintJobLink>>> {
    links.lock().unwrap_or_else(|e| e.into_inner())
}

/// Withdraws every open job: their dialogs close.
fn withdraw_all(links: &Links) {
    let open: Vec<(u32, Arc<PrintJobLink>)> = links_of(links).drain().collect();
    for (job_id, link) in open {
        link.deliver(PrintEvent::Withdrawn { job_id });
    }
}

/// Shows the host's print dialog for the jobs of the user's Android until `stop`, reconnecting
/// to the service whenever the connection ends.
pub fn follow_print_jobs(
    connect: PrintConnect,
    following: &'static PrintFollowing,
    run: &PrintRun,
    stop: &Stop,
    log: &PrintLog,
) {
    let links: Links = Arc::new(Mutex::new(HashMap::new()));
    let mut last_error = String::new();
    while !stop.is_stopped() {
        let stream = client(&connect, following)
            .and_then(|client| client.watch_print_jobs())
            .and_then(|stream| stream.closer().map(|closer| (stream, closer)));
        let (mut stream, closer) = match stream {
            Ok(stream) => stream,
            Err(error) => {
                let error = error.to_string();
                if error != last_error {
                    log(&format!("printing cannot reach the service: {error}"));
                    last_error = error;
                }
                wait(stop, following.retry);
                continue;
            }
        };
        last_error.clear();
        let _closing = stop.close_on_stop(closer);
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(PrintEvent::Job(request))) => {
                    let link = job_link(request, &connect, following);
                    links_of(&links).insert(link.request().job_id, Arc::clone(&link));
                    start_job(link, &connect, following, run, &links, log);
                }
                Ok(Some(PrintEvent::Withdrawn { job_id })) => {
                    let link = links_of(&links).remove(&job_id);
                    if let Some(link) = link {
                        link.deliver(PrintEvent::Withdrawn { job_id });
                    }
                }
                Ok(Some(event)) => {
                    let link = links_of(&links).get(&event.job_id()).cloned();
                    if let Some(link) = link {
                        link.deliver(event);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if !stop.is_stopped() {
                        log(&format!(
                            "the print jobs' connection to the service ended: {error}"
                        ));
                    }
                    break;
                }
            }
        }
        // The service that carried the open jobs is gone, and their documents with it.
        withdraw_all(&links);
    }
    withdraw_all(&links);
}

/// The link of a job that asks for its layouts through new connections made with `connect`.
fn job_link(
    request: PrintRequest,
    connect: &PrintConnect,
    following: &'static PrintFollowing,
) -> Arc<PrintJobLink> {
    let job_id = request.job_id;
    let connect = Arc::clone(connect);
    PrintJobLink::new(request, move |layout_id, layout| {
        client(&connect, following)
            .and_then(|mut client| client.lay_out_print_job(job_id, layout_id, layout))
            .map_err(|error| format!("Android could not be asked for the document: {error}"))
    })
}

/// Shows the dialog for one job on a thread of its own, and passes what became of it to the
/// service.
fn start_job(
    link: Arc<PrintJobLink>,
    connect: &PrintConnect,
    following: &'static PrintFollowing,
    run: &PrintRun,
    links: &Links,
    log: &PrintLog,
) {
    let job_id = link.request().job_id;
    let (connect, run, links, log) = (
        Arc::clone(connect),
        Arc::clone(run),
        Arc::clone(links),
        Arc::clone(log),
    );
    let report_log = Arc::clone(&log);
    let report = move |outcome: PrintOutcome| {
        let result = client(&connect, following)
            .and_then(|mut client| client.report_print_job(job_id, &outcome));
        if let Err(error) = result {
            report_log(&format!(
                "what became of print job {job_id} did not reach Android: {error}"
            ));
        }
    };
    let failed = report.clone();
    let spawned = thread::Builder::new()
        .name(following.thread_name.into())
        .spawn(move || {
            let title = link.request().title();
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(Arc::clone(&link))))
                    .unwrap_or_else(|_| PrintOutcome::Failed("the printing code failed".into()));
            links_of(&links).remove(&job_id);
            match &outcome {
                PrintOutcome::Failed(why) => log(&format!("{title} was not printed: {why}")),
                PrintOutcome::Canceled => log(&format!("printing {title} was canceled")),
                PrintOutcome::Printed => {}
            }
            // A withdrawn job's outcome is not wanted.
            if !link.is_withdrawn() {
                report(outcome);
            }
        });
    if let Err(error) = spawned {
        failed(PrintOutcome::Failed(format!(
            "printing could not start: {error}"
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::PageRange;

    fn request() -> PrintRequest {
        PrintRequest {
            job_id: 4,
            package_name: "com.example.docs".into(),
            app_label: "Docs".into(),
            document_name: "Report".into(),
        }
    }

    fn document(layout_id: u32) -> PrintEvent {
        PrintEvent::Document(PrintDocument {
            job_id: 4,
            layout_id,
            page_count: 1,
            written: vec![PageRange::new(0, 0)],
            pdf: Arc::new(b"%PDF-1.7".to_vec()),
        })
    }

    fn recording() -> (Arc<PrintJobLink>, Arc<Mutex<Vec<(u32, PrintLayout)>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let link = PrintJobLink::new(request(), move |id, layout| {
            seen.lock().unwrap().push((id, layout.clone()));
            Ok(())
        });
        (link, asked)
    }

    #[test]
    fn fr26_a_dialog_waits_for_the_document_of_the_layout_it_asked_for() {
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let asked_tx = Mutex::new(asked_tx);
        let link = PrintJobLink::new(request(), move |id, layout: &PrintLayout| {
            let _ = asked_tx.lock().unwrap().send((id, layout.media_width_mils));
            Ok(())
        });
        let layout = PrintLayout {
            media_width_mils: 8500,
            media_height_mils: 11000,
            preview: true,
            ..PrintLayout::default()
        };
        let waiting = Arc::clone(&link);
        let waiter = thread::spawn(move || waiting.lay_out_and_wait(&layout));
        // The document comes once the layout was asked for, as the app answers.
        let (id, width) = asked.recv().unwrap();
        assert_eq!(width, 8500);
        link.deliver(document(id));
        let got = waiter.join().unwrap().expect("the document");
        assert_eq!(got.layout_id, id);
    }

    #[test]
    fn fr26_a_newer_layout_supersedes_the_one_waited_for() {
        let (link, _) = recording();
        let first = link.lay_out(&PrintLayout::default()).unwrap();
        let second = link.lay_out(&PrintLayout::default()).unwrap();
        assert_eq!(link.document(first), Err(LinkError::Superseded));
        link.deliver(document(second));
        assert_eq!(link.document(second).unwrap().layout_id, second);
    }

    #[test]
    fn fr26_a_layout_the_app_cannot_make_ends_the_wait_with_its_reason() {
        let (link, _) = recording();
        let id = link.lay_out(&PrintLayout::default()).unwrap();
        link.deliver(PrintEvent::LayoutFailed {
            job_id: 4,
            layout_id: id,
            why: "no pages".into(),
        });
        assert_eq!(link.document(id), Err(LinkError::Failed("no pages".into())));
    }

    #[test]
    fn fr26_a_job_withdrawn_in_android_wakes_and_closes_its_dialog() {
        let (link, _) = recording();
        let id = link.lay_out(&PrintLayout::default()).unwrap();
        let closed = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&closed);
        link.on_withdrawn(move || *flag.lock().unwrap() = true);
        let waiting = Arc::clone(&link);
        let waiter = thread::spawn(move || waiting.document(id));
        link.deliver(PrintEvent::Withdrawn { job_id: 4 });
        assert_eq!(waiter.join().unwrap(), Err(LinkError::Withdrawn));
        assert!(*closed.lock().unwrap(), "the dialog was told to close");
        assert_eq!(
            link.lay_out(&PrintLayout::default()),
            Err(LinkError::Withdrawn)
        );
        // A dialog that asks to hear of it afterwards hears at once.
        let late = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&late);
        link.on_withdrawn(move || *flag.lock().unwrap() = true);
        assert!(*late.lock().unwrap());
    }

    #[test]
    fn fr26_a_layout_android_cannot_be_asked_for_fails_with_the_reason() {
        let link = PrintJobLink::new(request(), |_, _| Err("the service is gone".into()));
        assert_eq!(
            link.lay_out(&PrintLayout::default()),
            Err(LinkError::Failed("the service is gone".into()))
        );
        assert_eq!(
            LinkError::Failed("x".into()).outcome(),
            PrintOutcome::Failed("x".into())
        );
        assert_eq!(LinkError::Withdrawn.outcome(), PrintOutcome::Canceled);
    }
}
