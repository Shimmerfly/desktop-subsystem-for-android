//! Printing from the apps in the user's Android as a Linux desktop app prints.
//!
//! The follower watches the print jobs of the user's Android over the local API ([`serve`]).
//! When an app starts printing, the desktop's print dialog opens at once through the print
//! portal (`org.freedesktop.portal.Print`, `PreparePrint`): the user picks the printer, copies,
//! pages, paper and orientation there. Nothing of Android's own print screen shows. The app then
//! lays its document out for the paper and settings the user picked and writes it, and the PDF
//! goes to the portal unchanged (`Print`), with the dialog's settings: the printing system
//! receives it as vector. Where no portal answers, the job goes to the default CUPS printer with
//! `lp`, laid out for that printer's paper.
//!
//! The PDF is read where it lies: in the memory the VM shares for print documents (a file in
//! `/dev/shm`), where the guest's agent wrote it, when it came that way. The portal and `lp` take
//! it through a pipe whose pages are the document's own (`vmsplice`): nothing here copies it,
//! and the reader copies it out as it reads. The portal reads the pipe while the call that hands
//! it over waits, so the pipe is fed on a thread of its own for as long as that call lasts.
//!
//! The portal applies the pages the user picked to the document it is given, so the app is
//! asked for every page here: asking it for only the picked pages would have the portal pick
//! from those again.
//!
//! What became of the job goes back to Android: printed, canceled in the dialog, or failed with
//! the reason. A job Android withdraws closes the dialog. Nothing about a job ends the follower.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::print::{Duplex, PrintLayout, PrintOutcome};
use dsa_host_core::print_follower::{
    follow_print_jobs, LinkError, PrintConnect, PrintFollowing, PrintJobLink, PrintRegions,
    PrintRun,
};
use dsa_transport::{Connector, Stop};
use zbus::blocking::Connection;
use zbus::zvariant::{Fd, OwnedObjectPath, OwnedValue, Value};

use super::dbus::proxy;
use super::Log;

/// How the follower talks to the service.
static FOLLOWING: PrintFollowing = PrintFollowing {
    build: "dsa-devices print",
    answer: Duration::from_secs(5),
    thread_name: "dsa-print-job",
};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PRINT: &str = "org.freedesktop.portal.Print";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// Millimetres in an inch.
const MM_PER_INCH: f64 = 25.4;

/// Shows the print dialog for one job and prints it.
pub trait Printer: Send + Sync {
    /// Shows the dialog for the job of `link`, asks for the app's document through it, prints,
    /// and says what became of the job. It closes when the job is withdrawn.
    fn print(&self, link: Arc<PrintJobLink>) -> PrintOutcome;
}

/// Shows the print dialog for the jobs of the user's Android until `stop`, reconnecting to the
/// service whenever the connection ends. Each dialog runs on a thread of its own.
pub fn serve(
    connector: Box<dyn Connector>,
    mut starts: Box<dyn dsa_host_core::follower::ServiceStarts>,
    printer: Arc<dyn Printer>,
    stop: Stop,
    log: Log,
) {
    let run: PrintRun = Arc::new(move |link| printer.print(link));
    let connect: PrintConnect = Arc::new(Mutex::new(connector));
    follow_print_jobs(
        connect,
        &mut *starts,
        &FOLLOWING,
        &run,
        &stop,
        &log,
        print_regions(),
    );
}

/// This user's view of the memory the service made for print documents.
fn print_regions() -> PrintRegions {
    use dsa_host_unix::shared_region::{RegionPlace, SharedFileRegion};
    PrintRegions::new(Arc::new(|| {
        // SAFETY: no arguments.
        let uid = unsafe { libc::geteuid() };
        let region = SharedFileRegion::open(&RegionPlace::print_documents(uid))
            .map_err(|e| format!("the service made no memory for print documents ({e})"))?;
        Ok(Arc::new(region) as Arc<dyn dsa_host_core::video_slots::SharedRegion>)
    }))
}

/// The desktop's print dialog through the print portal, else CUPS' default printer.
pub struct DesktopPrinter;

impl Printer for DesktopPrinter {
    fn print(&self, link: Arc<PrintJobLink>) -> PrintOutcome {
        match portal_print(&link) {
            Ok(outcome) => outcome,
            Err(PortalError::NoPortal(why)) => {
                eprintln!("print: no print dialog ({why}); printing on the default printer");
                lp_print(&link)
            }
            Err(PortalError::Failed(why)) => PrintOutcome::Failed(why),
        }
    }
}

enum PortalError {
    /// No portal answered; another way may still print.
    NoPortal(String),
    /// The portal took the job and failed it.
    Failed(String),
}

/// The layout the app is asked for: the paper of `width` by `height` millimetres as it stands
/// upright, turned as `orientation` says (GTK's names), with the dialog's settings (GTK's print
/// settings, as the portal returns them). Every page is asked for; the portal applies the
/// pages the user picked.
pub fn layout_for(
    width_mm: f64,
    height_mm: f64,
    orientation: &str,
    settings: &HashMap<String, String>,
) -> PrintLayout {
    let mils = |mm: f64| ((mm.max(0.0) / MM_PER_INCH) * 1000.0).round() as u32;
    let (narrow, long) = (mils(width_mm.min(height_mm)), mils(width_mm.max(height_mm)));
    let landscape = orientation.contains("landscape");
    let setting = |key: &str| settings.get(key).map(String::as_str).unwrap_or("");
    let duplex = match setting("duplex") {
        "horizontal" if landscape => Duplex::ShortEdge,
        "horizontal" => Duplex::LongEdge,
        "vertical" if landscape => Duplex::LongEdge,
        "vertical" => Duplex::ShortEdge,
        _ => Duplex::None,
    };
    let dpi = setting("resolution").parse().unwrap_or(0);
    PrintLayout {
        media_width_mils: narrow,
        media_height_mils: long,
        landscape,
        color: setting("use-color") != "false",
        duplex,
        dpi,
        preview: false,
        pages: Vec::new(),
    }
}

/// The paper of CUPS' default printer, in millimetres, from `lpoptions`' `media` option (an IPP
/// media name such as `iso_a4_210x297mm` or `na_letter_8.5x11in`). None when it does not say.
pub fn media_of(lpoptions: &str) -> Option<(f64, f64)> {
    let media = lpoptions
        .split_whitespace()
        .find_map(|option| option.strip_prefix("media="))?;
    let size = media.rsplit('_').next()?;
    let (unit, scale) = if let Some(size) = size.strip_suffix("mm") {
        (size, 1.0)
    } else if let Some(size) = size.strip_suffix("in") {
        (size, MM_PER_INCH)
    } else {
        return None;
    };
    let (width, height) = unit.split_once('x')?;
    let width: f64 = width.parse().ok()?;
    let height: f64 = height.parse().ok()?;
    (width > 0.0 && height > 0.0).then_some((width * scale, height * scale))
}

/// The `lp` options that print the app's document, which comes on `lp`'s input, as it was laid out.
pub fn lp_arguments(title: &str, layout: &PrintLayout) -> Vec<String> {
    vec![
        "-t".to_string(),
        title.to_string(),
        "-o".to_string(),
        format!(
            "sides={}",
            match layout.duplex {
                Duplex::None => "one-sided",
                Duplex::LongEdge => "two-sided-long-edge",
                Duplex::ShortEdge => "two-sided-short-edge",
            }
        ),
        "-o".to_string(),
        format!(
            "print-color-mode={}",
            if layout.color { "color" } else { "monochrome" }
        ),
        "-o".to_string(),
        format!(
            "media=Custom.{:.2}x{:.2}in",
            f64::from(layout.media_width_mils) / 1000.0,
            f64::from(layout.media_height_mils) / 1000.0
        ),
    ]
}

/// Prints on CUPS' default printer, laid out for its paper, A4 when it does not say.
fn lp_print(link: &PrintJobLink) -> PrintOutcome {
    let media = Command::new("lpoptions")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| media_of(&String::from_utf8_lossy(&output.stdout)));
    let (width, height) = media.unwrap_or((210.0, 297.0));
    let layout = layout_for(width, height, "portrait", &HashMap::new());
    let document = match link.lay_out_and_wait(&layout) {
        Ok(document) => document,
        Err(error) => return error.outcome(),
    };
    let child = Command::new("lp")
        .args(lp_arguments(&link.request().title(), &layout))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            return PrintOutcome::Failed(format!(
                "no print dialog answered, and CUPS' lp cannot run: {error}"
            ))
        }
    };
    if let Some(input) = child.stdin.take() {
        // lp reads its standard input on its own, so the pipe is fed here, by reference.
        if let Err(error) = splice_into(&input, &document.pdf) {
            let _ = child.kill();
            return PrintOutcome::Failed(format!("CUPS did not take the document: {error}"));
        }
    }
    match child.wait_with_output() {
        Ok(output) if output.status.success() => PrintOutcome::Printed,
        Ok(output) => PrintOutcome::Failed(format!(
            "CUPS did not take the job: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(error) => PrintOutcome::Failed(format!("CUPS did not take the job: {error}")),
    }
}

/// The path of the request object the portal makes for `token`, so its answer is watched for
/// before the call that makes it.
pub fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

/// Calls `method` on the print portal and waits for its answer: the response code (0 done,
/// 1 canceled, 2 failed) and the results. The wait ends early when the connection is closed.
fn portal_request(
    connection: &Connection,
    method: &str,
    token: &str,
    call: impl FnOnce(&zbus::blocking::Proxy<'_>) -> zbus::Result<OwnedObjectPath>,
) -> Result<(u32, HashMap<String, OwnedValue>), PortalError> {
    let unique = connection
        .unique_name()
        .map(|n| n.to_string())
        .ok_or_else(|| PortalError::NoPortal("the session bus gave no name".into()))?;
    let request = proxy(connection, PORTAL, request_path(&unique, token), REQUEST)
        .map_err(PortalError::NoPortal)?;
    let mut responses = request
        .receive_signal("Response")
        .map_err(|e| PortalError::NoPortal(e.to_string()))?;
    let print =
        proxy(connection, PORTAL, PORTAL_PATH.into(), PRINT).map_err(PortalError::NoPortal)?;
    call(&print).map_err(|e| PortalError::NoPortal(format!("{method}: {e}")))?;
    let message = responses
        .next()
        .ok_or_else(|| PortalError::Failed("the print dialog went away".into()))?;
    message
        .body()
        .deserialize::<(u32, HashMap<String, OwnedValue>)>()
        .map_err(|e| PortalError::Failed(format!("the print dialog's answer is unreadable: {e}")))
}

/// A value of a dictionary the portal returned: GTK's print settings are text, the page
/// setup's sizes are numbers.
#[derive(Debug, Clone, PartialEq)]
enum Entry {
    Text(String),
    Number(f64),
}

fn entry(value: &Value<'_>) -> Option<Entry> {
    match value {
        Value::Value(inner) => entry(inner),
        Value::Str(text) => Some(Entry::Text(text.to_string())),
        Value::F64(number) => Some(Entry::Number(*number)),
        Value::I32(number) => Some(Entry::Number(f64::from(*number))),
        Value::U32(number) => Some(Entry::Number(f64::from(*number))),
        _ => None,
    }
}

/// A dictionary the portal returned inside its results, by name.
fn dictionary(results: &HashMap<String, OwnedValue>, key: &str) -> HashMap<String, Entry> {
    let Some(value) = results.get(key) else {
        return HashMap::new();
    };
    let mut value: &Value<'_> = value;
    while let Value::Value(inner) = value {
        value = &**inner;
    }
    let Value::Dict(dict) = value else {
        return HashMap::new();
    };
    dict.iter()
        .filter_map(|(key, value)| match (key, entry(value)) {
            (Value::Str(key), Some(entry)) => Some((key.to_string(), entry)),
            _ => None,
        })
        .collect()
}

/// The text values of a dictionary.
fn texts(values: &HashMap<String, Entry>) -> HashMap<String, String> {
    values
        .iter()
        .filter_map(|(key, value)| match value {
            Entry::Text(text) => Some((key.clone(), text.clone())),
            Entry::Number(_) => None,
        })
        .collect()
}

/// Puts `pdf` into the pipe `into` by reference: the pipe holds the document's own pages
/// (`vmsplice`), so nothing copies them on the way in, and the reader copies them out as it
/// reads. Waits while the pipe is full, until the reader has taken room.
fn splice_into(into: &impl std::os::fd::AsRawFd, pdf: &[u8]) -> std::io::Result<()> {
    let mut at = 0;
    while at < pdf.len() {
        let rest = &pdf[at..];
        let piece = libc::iovec {
            iov_base: rest.as_ptr() as *mut libc::c_void,
            iov_len: rest.len(),
        };
        // SAFETY: one iovec over bytes that outlive the call, and stay unchanged while the pipe
        // holds them: the document is held until its job is over, after the reader has read.
        let moved = unsafe { libc::vmsplice(into.as_raw_fd(), &piece, 1, 0) };
        if moved < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if moved == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        at += moved as usize;
    }
    Ok(())
}

/// A pipe whose read end the portal takes, and its write end.
fn pipe() -> Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd), String> {
    use std::os::fd::FromRawFd;
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: two descriptors to fill.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(format!(
            "no pipe could be made for the document: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the two descriptors were just made, and nothing else owns them.
    Ok(unsafe {
        (
            std::os::fd::OwnedFd::from_raw_fd(ends[0]),
            std::os::fd::OwnedFd::from_raw_fd(ends[1]),
        )
    })
}

fn portal_print(link: &PrintJobLink) -> Result<PrintOutcome, PortalError> {
    let connection = Connection::session().map_err(|e| PortalError::NoPortal(e.to_string()))?;
    // Android ending the job closes the dialog: the connection the dialog's answer comes on
    // ends, which ends the wait for it.
    {
        let closing = connection.clone();
        link.on_withdrawn(move || {
            let _ = closing.close();
        });
    }
    let title = link.request().title();
    let token = format!("dsa_print_{}", link.request().job_id);
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    let settings: HashMap<&str, Value<'_>> = HashMap::new();
    let page_setup: HashMap<&str, Value<'_>> = HashMap::new();
    let prepared = portal_request(&connection, "PreparePrint", &token, |print| {
        print.call(
            "PreparePrint",
            &("", title.as_str(), settings, page_setup, options),
        )
    });
    if link.is_withdrawn() {
        return Ok(PrintOutcome::Canceled);
    }
    let (code, mut results) = prepared?;
    match code {
        0 => {}
        1 => return Ok(PrintOutcome::Canceled),
        _ => return Err(PortalError::Failed("the print dialog failed".into())),
    }
    let print_token = results
        .remove("token")
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| PortalError::Failed("the print dialog gave no job token".into()))?;
    let settings = texts(&dictionary(&results, "settings"));
    let page = dictionary(&results, "page-setup");
    let size = |key: &str| match page.get(key) {
        Some(Entry::Number(mm)) if *mm > 0.0 => Some(*mm),
        _ => None,
    };
    let (width, height) = match (size("Width"), size("Height")) {
        (Some(width), Some(height)) => (width, height),
        _ => (210.0, 297.0),
    };
    let orientation = texts(&page).remove("Orientation").unwrap_or_default();
    let layout = layout_for(width, height, &orientation, &settings);

    // The app lays its document out for the paper and settings the user picked.
    let document = match link.lay_out_and_wait(&layout) {
        Ok(document) => document,
        Err(LinkError::Failed(why)) => return Err(PortalError::Failed(why)),
        Err(error) => return Ok(error.outcome()),
    };
    let (reading, writing) = pipe().map_err(PortalError::Failed)?;
    let token = format!("{token}_send");
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("token", Value::from(print_token));
    // The portal reads the pipe while the call waits: it is fed beside the call, and its end
    // closes once the whole document is in, which tells the portal the document ends there.
    let sent = std::thread::scope(|scope| {
        let pdf: &[u8] = &document.pdf;
        let feeding = scope.spawn(move || {
            let fed = splice_into(&writing, pdf);
            drop(writing);
            fed
        });
        let sent = portal_request(&connection, "Print", &token, |print| {
            use std::os::fd::AsFd;
            print.call(
                "Print",
                &("", title.as_str(), Fd::from(reading.as_fd()), options),
            )
        });
        // The portal has the read end of its own; this one goes, so a portal that stopped
        // reading ends the feeding with a broken pipe instead of a wait.
        drop(reading);
        if let Ok(Err(error)) = feeding.join() {
            if sent.is_ok() {
                return Err(PortalError::Failed(format!(
                    "the document did not reach the printer: {error}"
                )));
            }
        }
        sent
    });
    if link.is_withdrawn() {
        return Ok(PrintOutcome::Canceled);
    }
    let (code, _) = sent?;
    Ok(match code {
        0 => PrintOutcome::Printed,
        1 => PrintOutcome::Canceled,
        _ => PrintOutcome::Failed("the printer did not take the document".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn fr26_the_dialogs_paper_and_settings_reach_the_apps_layout() {
        let layout = layout_for(
            210.0,
            297.0,
            "landscape",
            &settings(&[
                ("use-color", "false"),
                ("duplex", "vertical"),
                ("resolution", "600"),
            ]),
        );
        assert_eq!(
            (layout.media_width_mils, layout.media_height_mils),
            (8268, 11693)
        );
        assert!(layout.landscape && !layout.color && !layout.preview);
        assert_eq!(layout.duplex, Duplex::LongEdge);
        assert_eq!(layout.dpi, 600);
        assert!(layout.pages.is_empty(), "the portal picks the pages");
        let letter = layout_for(
            215.9,
            279.4,
            "portrait",
            &settings(&[("duplex", "horizontal")]),
        );
        assert_eq!(
            (letter.media_width_mils, letter.media_height_mils),
            (8500, 11000)
        );
        assert!(letter.color && !letter.landscape);
        assert_eq!(letter.duplex, Duplex::LongEdge);
    }

    #[test]
    fn fr26_cups_default_paper_is_read_from_its_media_name() {
        assert_eq!(
            media_of("copies=1 media=iso_a4_210x297mm sides=one-sided"),
            Some((210.0, 297.0))
        );
        let (width, height) = media_of("media=na_letter_8.5x11in").unwrap();
        assert!((width - 215.9).abs() < 0.01 && (height - 279.4).abs() < 0.01);
        assert_eq!(media_of("copies=1"), None);
        assert_eq!(media_of("media=Letter"), None);
    }

    #[test]
    fn fr26_the_apps_layout_reaches_cups() {
        let layout = layout_for(
            215.9,
            279.4,
            "portrait",
            &settings(&[("duplex", "horizontal")]),
        );
        let line = lp_arguments("Report", &layout).join(" ");
        assert!(line.starts_with("-t Report "), "{line}");
        assert!(line.contains("sides=two-sided-long-edge"), "{line}");
        assert!(line.contains("print-color-mode=color"), "{line}");
        assert!(line.contains("media=Custom.8.50x11.00in"), "{line}");
    }

    #[test]
    fn fr26_the_portals_request_path_is_known_before_the_call() {
        assert_eq!(
            request_path(":1.42", "dsa_print_3"),
            "/org/freedesktop/portal/desktop/request/1_42/dsa_print_3"
        );
    }

    #[test]
    fn nfr3_the_document_reaches_the_reader_through_a_pipe_of_its_own_pages_unchanged() {
        use std::io::Read;
        // Larger than a pipe holds at once, so the feeding waits for the reader.
        let pdf: Vec<u8> = b"%PDF-1.7 "
            .iter()
            .copied()
            .chain((0..300_000).map(|i| (i % 251) as u8))
            .collect();
        let (reading, writing) = pipe().unwrap();
        let read = std::thread::scope(|scope| {
            let reader = scope.spawn(move || {
                let mut read = Vec::new();
                std::fs::File::from(reading).read_to_end(&mut read).unwrap();
                read
            });
            splice_into(&writing, &pdf).unwrap();
            drop(writing);
            reader.join().unwrap()
        });
        assert_eq!(read, pdf);
    }
}
