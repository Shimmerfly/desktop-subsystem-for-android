//! The print jobs of the user's Android, printed on the Mac.
//!
//! The follower watches the print jobs over the local API ([`serve`]). When an app starts
//! printing, the [`Print`] function opens the print panel at once (on a Mac, `NSPrintOperation`
//! with PDFKit), and the app lays its document out for the paper and orientation the panel
//! shows, through the job's link. What became of the job goes back to Android: printed,
//! canceled in the panel, or failed with the reason. A job Android withdraws closes its panel.
//! Nothing about a job ends the follower.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::print::{Duplex, PrintLayout, PrintOutcome};
use dsa_host_core::print_follower::{
    follow_print_jobs, PrintConnect, PrintFollowing, PrintJobLink, PrintRegions, PrintRun,
};
use dsa_transport::Connector;

use super::Log;

/// How the follower talks to the service.
static FOLLOWING: PrintFollowing = PrintFollowing {
    build: "dsa-devices print",
    answer: Duration::from_secs(5),
    thread_name: "dsa-print-job",
};

/// Points in an inch, the unit of the Mac's paper sizes.
const POINTS_PER_INCH: f64 = 72.0;

/// Shows the print panel for one job, asks for the app's document through its link, prints,
/// and says what became of the job. It may block until the user answers.
pub type Print = Arc<dyn Fn(Arc<PrintJobLink>) -> PrintOutcome + Send + Sync>;

/// The layout the app is asked for when the panel's paper is `width` by `height` points, turned
/// on its side when `landscape`. The panel prints the pages the user picked from the app's
/// whole document, so every page is asked for; it is for the preview and the printer alike.
pub fn layout_for_paper(width: f64, height: f64, landscape: bool) -> PrintLayout {
    let mils = |points: f64| ((points.max(0.0) / POINTS_PER_INCH) * 1000.0).round() as u32;
    PrintLayout {
        media_width_mils: mils(width.min(height)),
        media_height_mils: mils(width.max(height)),
        landscape,
        color: true,
        duplex: Duplex::None,
        dpi: 0,
        preview: false,
        pages: Vec::new(),
    }
}

/// Shows the print panel for the jobs of the user's Android until `stop`, reconnecting to the
/// service whenever the connection ends. Each panel's job waits on a thread of its own.
pub fn serve(
    connector: Box<dyn Connector>,
    mut starts: Box<dyn dsa_host_core::follower::ServiceStarts>,
    print: Print,
    stop: dsa_transport::Stop,
    log: Log,
) {
    let run: PrintRun = Arc::new(move |link| print(link));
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

/// This user's view of the memory the service shares with the VM for print documents (macOS 27
/// and later): a document that lies there is read where the agent wrote it. Off macOS (where
/// this crate is only checked, never run) no memory is shared for print documents, so every
/// document comes in pieces.
fn print_regions() -> PrintRegions {
    #[cfg(target_os = "macos")]
    {
        use dsa_host_unix::shared_region::{RegionPlace, SharedFileRegion};
        PrintRegions::new(Arc::new(|| {
            // SAFETY: no arguments.
            let uid = unsafe { libc::geteuid() };
            let region = SharedFileRegion::open(&RegionPlace::print_documents(uid))
                .map_err(|e| format!("the service shares no memory for print documents ({e})"))?;
            Ok(Arc::new(region) as Arc<dyn dsa_host_core::video_slots::SharedRegion>)
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        PrintRegions::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_panels_paper_reaches_the_apps_layout_upright_with_its_orientation() {
        // A4 turned on its side, as the panel's print info gives it.
        let a4 = layout_for_paper(842.0, 595.0, true);
        assert_eq!((a4.media_width_mils, a4.media_height_mils), (8264, 11694));
        assert!(a4.landscape);
        // US Letter upright.
        let letter = layout_for_paper(612.0, 792.0, false);
        assert_eq!(
            (letter.media_width_mils, letter.media_height_mils),
            (8500, 11000)
        );
        assert!(!letter.landscape && letter.pages.is_empty());
    }
}
