//! When the daemon tells the host how much memory the guest has.

use std::time::Duration;

use dsa_guest_channeld::pressure::{
    watch, PressureEvents, PressureWake, PressureWatch, Report, ReportRequests, Sample,
    CALM_STALL_PERCENT, SAMPLE_INTERVAL, STALL_TRIGGER, STALL_TRIGGER_UNPRIVILEGED,
};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::MemoryReportReason;

const MEMINFO: &str = "MemTotal:        2969600 kB\nMemFree:          102400 kB\n\
                       MemAvailable:     409600 kB\nCached:           300000 kB\n";
const PSI: &str = "some avg10=12.50 avg60=3.00 avg300=1.00 total=123\n\
                   full avg10=1.00 avg60=0.00 avg300=0.00 total=12\n";

#[test]
fn nfr2_a_sample_reads_the_total_the_available_memory_and_the_stall() {
    let sample = Sample::parse(MEMINFO, PSI);
    assert_eq!(sample.mem_total_kb, 2_969_600);
    assert_eq!(sample.mem_available_kb, 409_600);
    assert_eq!(sample.stall_percent, 12.5);
    let report = Report {
        sample,
        reason: MemoryReportReason::Stall,
        given_back_kb: 0,
        stalled: true,
    };
    let Some(Body::GuestMemoryPressure(report)) =
        dsa_protocol::decode(&report.frame()).unwrap().body
    else {
        panic!("not a pressure report");
    };
    assert_eq!(report.reason(), MemoryReportReason::Stall);
    assert_eq!(report.given_back_kb, 0);
    assert!(report.stalled);
    assert_eq!(report.stall_centipercent, 1250);
    assert_eq!(report.mem_available_kb, 409_600);
}

/// The kernel and `/proc`, faked: the wakes come from a script, and every read is counted.
struct FakeKernel {
    wakes: std::collections::VecDeque<PressureWake>,
    samples: std::collections::VecDeque<Sample>,
    /// The timeout of each wait, in order.
    waited: Vec<Option<Duration>>,
    reads: usize,
}

impl FakeKernel {
    fn new(wakes: &[PressureWake], samples: &[Sample]) -> FakeKernel {
        FakeKernel {
            wakes: wakes.iter().copied().collect(),
            samples: samples.iter().copied().collect(),
            waited: Vec::new(),
            reads: 0,
        }
    }
}

impl PressureEvents for FakeKernel {
    fn wait(&mut self, timeout: Option<Duration>) -> Option<PressureWake> {
        self.waited.push(timeout);
        self.wakes.pop_front()
    }

    fn read(&mut self) -> Option<Sample> {
        self.reads += 1;
        self.samples.pop_front()
    }
}

fn sample(available_mib: u64, stall_percent: f64) -> Sample {
    Sample {
        mem_total_kb: 4 * 1024 * 1024,
        mem_available_kb: available_mib * 1024,
        stall_percent,
    }
}

#[test]
fn nfr3_a_calm_guest_reads_nothing_and_waits_without_a_limit() {
    // One report at the start, then nothing: the first wait has no limit and the watch reads
    // no file until the kernel wakes it.
    let mut kernel = FakeKernel::new(&[], &[sample(3000, 0.0)]);
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    assert_eq!(kernel.reads, 1);
    assert_eq!(sent.len(), 1);
    assert_eq!(kernel.waited, vec![None]);
}

#[test]
fn nfr2_a_stall_trigger_starts_reports_until_the_stall_has_died_down() {
    let mut kernel = FakeKernel::new(
        &[
            PressureWake::Stall,
            PressureWake::Timeout,
            PressureWake::Timeout,
        ],
        &[
            sample(3000, 0.0),
            sample(300, 12.0),
            sample(300, 6.0),
            sample(1500, 0.5),
        ],
    );
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    // The start, the stall, the stall still going, and the calm that lets the host shrink.
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[1].sample.stall_percent, 12.0);
    assert!(sent[3].sample.stall_percent < CALM_STALL_PERCENT);
    assert_eq!(kernel.reads, 4);
    // Calm: no limit. During the stall: every two seconds. Calm again: no limit.
    assert_eq!(
        kernel.waited,
        vec![None, Some(SAMPLE_INTERVAL), Some(SAMPLE_INTERVAL), None]
    );
}

#[test]
fn nfr2_an_exit_that_frees_memory_is_reported_and_a_small_one_is_not() {
    let mut kernel = FakeKernel::new(
        &[PressureWake::Exited, PressureWake::Exited],
        &[sample(2000, 0.0), sample(2050, 0.0), sample(2600, 0.0)],
    );
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    // Each exit reads once; only the one that freed FREED_KB or more is news for the host.
    assert_eq!(kernel.reads, 3);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].sample.mem_available_kb, 2600 * 1024);
    assert_eq!(kernel.waited, vec![None, None, None]);
}

#[test]
fn nfr3_a_timeout_while_calm_reads_nothing() {
    let mut watch = PressureWatch::default();
    let mut reads = 0;
    let report = watch.wake(PressureWake::Timeout, || {
        reads += 1;
        Some(sample(3000, 0.0))
    });
    assert_eq!(report, None);
    assert_eq!(reads, 0);
    assert_eq!(watch.timeout(), None);
}

#[test]
fn nfr1_a_report_of_a_stall_or_of_its_end_says_nothing_was_given_back() {
    // The trigger fires at 50 ms of waiting in a second, which the 10 second average shows as
    // well under 1%: the stall's own report reads as calm as the one that ends it. Memory that
    // comes free meanwhile (the kernel's reclaim) is told by neither.
    let mut kernel = FakeKernel::new(
        &[PressureWake::Stall, PressureWake::Timeout],
        &[sample(1200, 0.0), sample(1300, 0.6), sample(1500, 0.5)],
    );
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    let said: Vec<_> = sent.iter().map(|r| (r.reason, r.given_back_kb)).collect();
    assert_eq!(
        said,
        [
            (MemoryReportReason::Started, 0),
            (MemoryReportReason::Stall, 0),
            (MemoryReportReason::StallEnded, 0),
        ]
    );
}

/// What `watch` reports of a process that exits, with `sample` read after it.
fn exit(watch: &mut PressureWatch, sample: Sample) -> Option<(MemoryReportReason, u64)> {
    watch
        .wake(PressureWake::Exited, || Some(sample))
        .map(|r| (r.reason, r.given_back_kb))
}

/// The thread that gave `mib` back asks for a report, which finds `sample`.
fn requested(watch: &mut PressureWatch, reason: MemoryReportReason, mib: u64, sample: Sample) {
    let report = watch
        .wake(PressureWake::Requested(reason, mib * 1024), || Some(sample))
        .expect("what gave memory back is always reported");
    assert_eq!((report.reason, report.given_back_kb), (reason, mib * 1024));
}

#[test]
fn nfr1_an_exit_says_what_it_freed_and_not_what_another_report_already_said() {
    let (mut watch, _) = PressureWatch::start(sample(1000, 0.0));
    assert_eq!(
        exit(&mut watch, sample(1300, 0.0)),
        Some((MemoryReportReason::AppExit, 300 * 1024))
    );
    // A reclaim gave 500 MiB back and its own report said so. A process that exits right after
    // it freed nothing of that.
    requested(
        &mut watch,
        MemoryReportReason::Reclaim,
        500,
        sample(1800, 0.0),
    );
    assert_eq!(exit(&mut watch, sample(1810, 0.0)), None);
    // The host added 512 MiB to the VM: more to have, and nothing given back.
    let grown = Sample {
        mem_total_kb: (4 * 1024 + 512) * 1024,
        ..sample(1800 + 512, 0.0)
    };
    assert_eq!(
        exit(&mut watch, grown),
        Some((MemoryReportReason::AppExit, 0))
    );
}

#[test]
fn nfr1_what_an_exit_freed_outlives_a_report_that_came_before_the_word_of_it() {
    // A process that held 300 MiB has exited, and before the kernel tells of it a stall is
    // reported: that report finds the memory free already and says nothing of it. The exit's
    // still says all of it.
    let (mut watch, _) = PressureWatch::start(sample(1000, 0.0));
    let stall = watch
        .wake(PressureWake::Stall, || Some(sample(1300, 0.5)))
        .unwrap();
    assert_eq!(stall.given_back_kb, 0);
    assert_eq!(
        exit(&mut watch, sample(1310, 0.0)),
        Some((MemoryReportReason::AppExit, 310 * 1024))
    );
    // Once said, it is not said again.
    assert_eq!(exit(&mut watch, sample(1310, 0.0)), None);

    // Or a pageout's report comes first. It says the 20 MiB the pageout freed, and the exit's
    // says the rest.
    let (mut watch, _) = PressureWatch::start(sample(1000, 0.0));
    requested(
        &mut watch,
        MemoryReportReason::Pageout,
        20,
        sample(1320, 0.0),
    );
    assert_eq!(
        exit(&mut watch, sample(1320, 0.0)),
        Some((MemoryReportReason::AppExit, 300 * 1024))
    );
}

#[test]
fn nfr1_small_exits_add_up_until_a_report_says_what_they_freed() {
    let (mut watch, _) = PressureWatch::start(sample(1000, 0.0));
    assert_eq!(exit(&mut watch, sample(1070, 0.0)), None);
    // A stall's report in between takes none of it.
    watch.wake(PressureWake::Stall, || Some(sample(1070, 0.5)));
    assert_eq!(
        exit(&mut watch, sample(1140, 0.0)),
        Some((MemoryReportReason::AppExit, 140 * 1024))
    );
}

#[test]
fn nfr1_the_host_hears_that_a_stall_is_over_whenever_it_heard_of_one() {
    // Tasks waited on memory for 3% of the last ten seconds and the kernel never said a stall
    // began, so nothing would say it ended: the report does not say one is under way.
    let pageout = PressureWake::Requested(MemoryReportReason::Pageout, 5 * 1024);
    let mut kernel = FakeKernel::new(&[pageout], &[sample(1000, 0.0), sample(1005, 3.0)]);
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    assert!(!sent[1].stalled);
    assert_eq!(sent[1].given_back_kb, 5 * 1024);

    // The kernel said one began. Every report says so, what another thread gave back too,
    // until the one that says it is over.
    let mut kernel = FakeKernel::new(
        &[
            PressureWake::Stall,
            pageout,
            PressureWake::Timeout,
            PressureWake::Timeout,
        ],
        &[
            sample(1000, 0.0),
            sample(1000, 0.5),
            sample(1005, 3.0),
            sample(1005, 2.0),
            sample(1005, 0.5),
        ],
    );
    let mut sent = Vec::new();
    watch(&mut kernel, |r| sent.push(*r));
    let said: Vec<_> = sent.iter().map(|r| (r.reason, r.stalled)).collect();
    assert_eq!(
        said,
        [
            (MemoryReportReason::Started, false),
            (MemoryReportReason::Stall, true),
            (MemoryReportReason::Pageout, true),
            (MemoryReportReason::Stall, true),
            (MemoryReportReason::StallEnded, false),
        ]
    );
}

#[test]
fn nfr1_every_request_to_report_is_kept_until_it_is_answered() {
    let requests = ReportRequests::new();
    assert!(!requests.any());
    assert_eq!(requests.take(), None);
    requests.ask(MemoryReportReason::Reclaim, 500);
    requests.ask(MemoryReportReason::Pageout, 20);
    assert_eq!(requests.take(), Some((MemoryReportReason::Reclaim, 500)));
    assert!(requests.any());
    assert_eq!(requests.take(), Some((MemoryReportReason::Pageout, 20)));
    assert!(!requests.any());
}

#[test]
fn nfr2_the_stall_trigger_asks_for_five_percent_of_a_window() {
    // "some <stall us> <window us>": 5% of a second, or of two seconds where only those may
    // be asked for.
    let parse = |t: &str| {
        let fields: Vec<&str> = t.split_whitespace().collect();
        assert_eq!(fields[0], "some");
        let stall: u64 = fields[1].parse().unwrap();
        let window: u64 = fields[2].parse().unwrap();
        (stall, window)
    };
    let (stall, window) = parse(STALL_TRIGGER);
    assert_eq!(stall * 20, window);
    assert!((500_000..=10_000_000).contains(&window));
    let (stall, window) = parse(STALL_TRIGGER_UNPRIVILEGED);
    assert_eq!(stall * 20, window);
    assert_eq!(window % 2_000_000, 0);
}
