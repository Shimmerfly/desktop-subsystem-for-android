//! The video port: the handshake, the open, and packets in and pictures out, with a fake
//! decoder standing in for the platform's hardware decoder.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::video::{
    serve_connection, Codec, CodecSupport, DecoderReport, Packet, Picture, StreamStats,
    VideoDecoder, VideoDecoders, VideoEnd, PICTURES_IN_FLIGHT, STATS_INTERVAL,
};
use dsa_host_core::video_layout::nv12_holds_no_picture;
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, Hello, Role, VideoCodec, VideoDecoderOpen, VideoFlush, VideoFrame, VideoPacket,
};
use dsa_protocol::handshake::local_hello;
use dsa_protocol::{decode, encode};
use dsa_transport::memory;
use dsa_transport::{Connection, Connector, Listener};

const WAIT: Duration = Duration::from_secs(5);

/// Rung after the fake decoders record an event. Shared by the tests of this file, which only
/// makes a wait look once more than it needs to.
fn changed() -> &'static dsa_host_core::queue::Bell {
    static CHANGED: std::sync::OnceLock<dsa_host_core::queue::Bell> = std::sync::OnceLock::new();
    CHANGED.get_or_init(dsa_host_core::queue::Bell::new)
}
/// A decoder that turns each packet into a 2x2 picture holding the packet's first byte, and
/// holds back one picture to show that output can lag input, as a real decoder's does.
#[derive(Default)]
struct FakeDecoder {
    held: Option<Picture>,
    log: Arc<Mutex<Vec<String>>>,
}

fn picture(id: u64, value: u8) -> Picture {
    Picture {
        id,
        width: 2,
        height: 2,
        stride: 2,
        nv12: vec![value; 6],
        slot: None,
    }
}

impl VideoDecoder for FakeDecoder {
    fn decode(&mut self, packet: Packet) -> Result<Vec<Picture>, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("decode {}", packet.id));
        if packet.data == b"bad" {
            return Err("the stream is corrupt".into());
        }
        if packet.codec_config {
            return Ok(Vec::new());
        }
        let next = picture(packet.id, packet.data[0]);
        Ok(self.held.replace(next).into_iter().collect())
    }

    fn drain(&mut self) -> Result<Vec<Picture>, String> {
        self.log.lock().unwrap().push("drain".into());
        Ok(self.held.take().into_iter().collect())
    }

    fn flush(&mut self) {
        self.log.lock().unwrap().push("flush".into());
        self.held = None;
    }
}

struct FakeDecoders {
    log: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoders for FakeDecoders {
    fn capabilities(&self) -> Vec<CodecSupport> {
        vec![CodecSupport {
            codec: Codec::H264,
            max_width: 1920,
            max_height: 1088,
        }]
    }

    fn open(&self, codec: Codec, width: u32, height: u32) -> Result<Box<dyn VideoDecoder>, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("open {} {width}x{height}", codec.name()));
        Ok(Box::new(FakeDecoder {
            held: None,
            log: Arc::clone(&self.log),
        }))
    }
}

fn send(connection: &mut dyn Connection, body: Body) {
    connection
        .send(&encode(&Envelope { body: Some(body) }))
        .expect("send");
}

fn next(connection: &mut dyn Connection) -> Body {
    let frame = connection
        .recv(Some(WAIT))
        .expect("a message from the host");
    decode(&frame).expect("decodes").body.expect("has a body")
}

/// Starts the host's end of one connection and returns the guest's end, past the
/// handshake and the capabilities, with the log of what the decoder was asked.
/// The guest's end, the host's thread, and the log of what the decoder was asked.
type Connected = (
    Box<dyn Connection>,
    thread::JoinHandle<VideoEnd>,
    Arc<Mutex<Vec<String>>>,
);

fn connect(role: Role) -> Connected {
    let (mut listener, mut connector) = memory::pair();
    let log = Arc::new(Mutex::new(Vec::new()));
    let decoders = FakeDecoders {
        log: Arc::clone(&log),
    };
    let host = thread::spawn(move || {
        let connection = listener.accept(Some(WAIT)).expect("accepts");
        serve_connection(connection, &decoders, "dsa-host test")
    });
    let mut guest = connector.connect(WAIT).expect("connects");
    let hello: Hello = local_hello(role, "dsa-codec2 test");
    send(guest.as_mut(), Body::Hello(hello));
    (guest, host, log)
}

fn open(guest: &mut dyn Connection, codec: VideoCodec, width: u32, height: u32) {
    assert!(matches!(next(guest), Body::HelloAccepted(_)));
    match next(guest) {
        Body::VideoCapabilities(caps) => {
            assert_eq!(caps.codecs.len(), 1);
            assert_eq!(caps.codecs[0].codec, VideoCodec::H264 as i32);
            assert_eq!(caps.codecs[0].max_width, 1920);
        }
        other => panic!("expected the capabilities, got {other:?}"),
    }
    send(
        guest,
        Body::VideoDecoderOpen(VideoDecoderOpen {
            codec: codec as i32,
            width,
            height,
            picture_region_id: 0,
        }),
    );
}

fn packet(frame_index: u64, data: &[u8]) -> Body {
    Body::VideoPacket(VideoPacket {
        frame_index,
        timestamp_us: frame_index as i64 * 33_333,
        data: data.to_vec(),
        codec_config: false,
        end_of_stream: false,
    })
}

fn frame(body: Body) -> VideoFrame {
    match body {
        Body::VideoFrame(frame) => frame,
        other => panic!("expected a picture, got {other:?}"),
    }
}

#[test]
fn pr4_a_guest_h264_stream_decodes_on_the_host_in_order() {
    let (mut guest, host, log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 1280, 720);
    match next(guest.as_mut()) {
        Body::VideoDecoderOpened(opened) => assert!(opened.ok, "{}", opened.error),
        other => panic!("expected the answer, got {other:?}"),
    }
    send(
        guest.as_mut(),
        Body::VideoPacket(VideoPacket {
            frame_index: 0,
            timestamp_us: 0,
            data: vec![0, 0, 0, 1, 0x67],
            codec_config: true,
            end_of_stream: false,
        }),
    );
    send(guest.as_mut(), packet(1, &[10]));
    send(guest.as_mut(), packet(2, &[20]));
    let first = frame(next(guest.as_mut()));
    assert_eq!(first.frame_index, 1);
    assert_eq!(first.timestamp_us, 33_333);
    assert_eq!((first.width, first.height, first.stride), (2, 2, 2));
    assert_eq!(first.nv12, vec![10; 6]);

    // The end of the stream brings out the picture held, then the end.
    send(
        guest.as_mut(),
        Body::VideoPacket(VideoPacket {
            frame_index: 3,
            timestamp_us: 99_999,
            data: Vec::new(),
            codec_config: false,
            end_of_stream: true,
        }),
    );
    let second = frame(next(guest.as_mut()));
    assert_eq!(second.frame_index, 2);
    assert_eq!(second.nv12, vec![20; 6]);
    let end = frame(next(guest.as_mut()));
    assert!(end.end_of_stream);
    assert!(end.nv12.is_empty());

    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "open H.264 1280x720",
            "decode 0",
            "decode 1",
            "decode 2",
            "drain"
        ]
    );
}

#[test]
fn pr4_a_flush_drops_what_the_decoder_held() {
    let (mut guest, host, log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 0, 0);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    send(guest.as_mut(), packet(1, &[10]));
    send(guest.as_mut(), Body::VideoFlush(VideoFlush {}));
    assert!(matches!(next(guest.as_mut()), Body::VideoFlushed(_)));
    send(guest.as_mut(), packet(7, &[70]));
    send(guest.as_mut(), packet(8, &[80]));
    // Nothing from before the flush comes out.
    assert_eq!(frame(next(guest.as_mut())).frame_index, 7);
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    assert!(log.lock().unwrap().contains(&"flush".to_string()));
}

#[test]
fn pr4_a_corrupt_packet_is_an_error_on_that_stream_only() {
    let (mut guest, host, _log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 0, 0);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    send(guest.as_mut(), packet(1, b"bad"));
    match next(guest.as_mut()) {
        Body::VideoError(error) => assert_eq!(error.error, "the stream is corrupt"),
        other => panic!("expected an error, got {other:?}"),
    }
    // The stream goes on.
    send(guest.as_mut(), packet(2, &[20]));
    send(guest.as_mut(), packet(3, &[30]));
    assert_eq!(frame(next(guest.as_mut())).frame_index, 2);
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
}

#[test]
fn pr4_a_format_the_host_cannot_decode_is_refused_with_the_reason() {
    let (mut guest, host, log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::Av1, 1920, 1080);
    match next(guest.as_mut()) {
        Body::VideoDecoderOpened(opened) => {
            assert!(!opened.ok);
            assert!(opened.error.contains("AV1"), "{}", opened.error);
        }
        other => panic!("expected the refusal, got {other:?}"),
    }
    assert!(matches!(host.join().unwrap(), VideoEnd::Failed(_)));
    assert!(log.lock().unwrap().is_empty(), "no decoder was opened");
}

#[test]
fn pr4_a_stream_larger_than_the_decoder_takes_is_refused() {
    let (mut guest, host, _log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 3840, 2160);
    match next(guest.as_mut()) {
        Body::VideoDecoderOpened(opened) => assert!(!opened.ok),
        other => panic!("expected the refusal, got {other:?}"),
    }
    assert!(matches!(host.join().unwrap(), VideoEnd::Failed(_)));
}

#[test]
fn pr4_the_video_port_refuses_any_other_role() {
    let (mut guest, host, _log) = connect(Role::Guest);
    assert!(matches!(next(guest.as_mut()), Body::HelloRejected(_)));
    assert!(matches!(host.join().unwrap(), VideoEnd::Failed(_)));
}

#[test]
fn pr4_an_nv12_picture_is_a_luma_plane_and_half_as_many_chroma_rows() {
    assert_eq!(Picture::nv12_len(1920, 1080, 1920), Some(1920 * 1620));
    assert_eq!(Picture::nv12_len(5, 5, 8), Some(8 * 8));
    assert_eq!(Picture::nv12_len(8, 4, 4), None);
    assert_eq!(Picture::nv12_len(0, 4, 4), None);
}

/// Records the presentation time each packet reaches the decoder with.
struct TimedDecoders {
    times: Arc<Mutex<Vec<(u64, i64)>>>,
}

struct TimedDecoder {
    times: Arc<Mutex<Vec<(u64, i64)>>>,
}

impl VideoDecoder for TimedDecoder {
    fn decode(&mut self, packet: Packet) -> Result<Vec<Picture>, String> {
        self.times
            .lock()
            .unwrap()
            .push((packet.id, packet.timestamp_us));
        Ok(Vec::new())
    }
    fn drain(&mut self) -> Result<Vec<Picture>, String> {
        Ok(Vec::new())
    }
    fn flush(&mut self) {}
}

impl VideoDecoders for TimedDecoders {
    fn capabilities(&self) -> Vec<CodecSupport> {
        FakeDecoders {
            log: Arc::default(),
        }
        .capabilities()
    }
    fn open(&self, _: Codec, _: u32, _: u32) -> Result<Box<dyn VideoDecoder>, String> {
        Ok(Box::new(TimedDecoder {
            times: Arc::clone(&self.times),
        }))
    }
}

#[test]
fn pr4_each_packet_reaches_the_decoder_with_its_presentation_time() {
    let (mut listener, mut connector) = memory::pair();
    let times = Arc::new(Mutex::new(Vec::new()));
    let decoders = TimedDecoders {
        times: Arc::clone(&times),
    };
    let host = thread::spawn(move || {
        let connection = listener.accept(Some(WAIT)).expect("accepts");
        serve_connection(connection, &decoders, "dsa-host test")
    });
    let mut guest = connector.connect(WAIT).expect("connects");
    send(
        guest.as_mut(),
        Body::Hello(local_hello(Role::GuestVideo, "dsa-codec2 test")),
    );
    open(guest.as_mut(), VideoCodec::H264, 1280, 720);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    // Decode order is not presentation order: a B frame comes after the frame it precedes.
    send(guest.as_mut(), packet(1, &[10]));
    send(guest.as_mut(), packet(3, &[30]));
    send(guest.as_mut(), packet(2, &[20]));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    let times: Vec<i64> = times.lock().unwrap().iter().map(|(_, t)| *t).collect();
    assert_eq!(times, [33_333, 99_999, 66_666]);
}

/// Decoders that record when each decoder is dropped and when the host says every one is
/// closed.
struct ReleasedDecoders {
    events: Arc<Mutex<Vec<String>>>,
}

struct ReleasedDecoder {
    events: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoder for ReleasedDecoder {
    fn decode(&mut self, _: Packet) -> Result<Vec<Picture>, String> {
        Ok(Vec::new())
    }
    fn drain(&mut self) -> Result<Vec<Picture>, String> {
        Ok(Vec::new())
    }
    fn flush(&mut self) {}
}

impl Drop for ReleasedDecoder {
    fn drop(&mut self) {
        self.events.lock().unwrap().push("dropped".into());
        changed().ring();
    }
}

impl VideoDecoders for ReleasedDecoders {
    fn capabilities(&self) -> Vec<CodecSupport> {
        FakeDecoders {
            log: Arc::default(),
        }
        .capabilities()
    }
    fn open(&self, _: Codec, _: u32, _: u32) -> Result<Box<dyn VideoDecoder>, String> {
        self.events.lock().unwrap().push("opened".into());
        changed().ring();
        Ok(Box::new(ReleasedDecoder {
            events: Arc::clone(&self.events),
        }))
    }
    fn all_closed(&self) {
        self.events.lock().unwrap().push("all closed".into());
        changed().ring();
    }
}

/// Waits until `events` holds `count` entries, or the wait runs out.
fn wait_for(events: &Mutex<Vec<String>>, count: usize) -> Vec<String> {
    let deadline = std::time::Instant::now() + WAIT;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    loop {
        let now = events.lock().unwrap().clone();
        if now.len() >= count || std::time::Instant::now() > deadline {
            return now;
        }
        changed().wait_until(&mut seen, Some(deadline));
    }
}

#[test]
fn nfr2_the_platform_hears_once_the_last_decoder_closed_so_it_lets_its_device_go() {
    use dsa_transport::Stop;
    let (listener, connector) = memory::pair();
    let events = Arc::new(Mutex::new(Vec::new()));
    let decoders: Arc<dyn VideoDecoders> = Arc::new(ReleasedDecoders {
        events: Arc::clone(&events),
    });
    let stop = Stop::new();
    let host = {
        let stop = stop.clone();
        thread::spawn(move || {
            dsa_host_core::video::serve(
                Box::new(listener),
                decoders,
                "dsa-host test".into(),
                stop,
                Arc::new(|_: &str| {}),
            )
        })
    };
    let mut guests = Vec::new();
    for _ in 0..2 {
        let mut guest = connector.clone().connect(WAIT).expect("connects");
        send(
            guest.as_mut(),
            Body::Hello(local_hello(Role::GuestVideo, "dsa-codec2 test")),
        );
        open(guest.as_mut(), VideoCodec::H264, 1280, 720);
        assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
        guests.push(guest);
    }
    assert_eq!(wait_for(&events, 2), ["opened", "opened"]);

    // One video closes while the other still plays: the platform keeps what it shares.
    guests[0].close();
    assert_eq!(wait_for(&events, 3), ["opened", "opened", "dropped"]);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        events.lock().unwrap().len(),
        3,
        "{:?}",
        events.lock().unwrap()
    );

    // The last one closes: its decoder is gone first, then the platform hears it.
    guests[1].close();
    assert_eq!(
        wait_for(&events, 5),
        ["opened", "opened", "dropped", "dropped", "all closed"]
    );
    stop.stop();
    host.join().unwrap();
}

/// A decoder that says what it lets go of, idle and at the end, and records the order of what
/// the host asks of it and its platform.
struct FreeingDecoder {
    events: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoder for FreeingDecoder {
    fn decode(&mut self, packet: Packet) -> Result<Vec<Picture>, String> {
        Ok(vec![picture(packet.id, packet.data[0])])
    }
    fn drain(&mut self) -> Result<Vec<Picture>, String> {
        Ok(Vec::new())
    }
    fn flush(&mut self) {}
    fn release(&mut self) -> Option<String> {
        self.events.lock().unwrap().push("released".into());
        changed().ring();
        Some("its 3840x2880 NV12 staging texture (15.8 MiB)".into())
    }
}

impl Drop for FreeingDecoder {
    fn drop(&mut self) {
        self.events.lock().unwrap().push("dropped".into());
        changed().ring();
    }
}

struct FreeingDecoders {
    events: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoders for FreeingDecoders {
    fn capabilities(&self) -> Vec<CodecSupport> {
        FakeDecoders {
            log: Arc::default(),
        }
        .capabilities()
    }
    fn open(&self, _: Codec, _: u32, _: u32) -> Result<Box<dyn VideoDecoder>, String> {
        self.events.lock().unwrap().push("opened".into());
        changed().ring();
        Ok(Box::new(FreeingDecoder {
            events: Arc::clone(&self.events),
        }))
    }
    fn decoder_closed(&self) {
        self.events.lock().unwrap().push("decoder closed".into());
        changed().ring();
    }
}

type Freeing = (
    Box<dyn Connection>,
    thread::JoinHandle<VideoEnd>,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<String>>>,
);

/// A guest connected to a host whose decoder is told it is idle after `idle_after`, opened
/// and answered, with the decoder's events and the host's log lines.
fn connect_freeing(idle_after: Duration) -> Freeing {
    let (mut listener, mut connector) = memory::pair();
    let events = Arc::new(Mutex::new(Vec::new()));
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let decoders = FreeingDecoders {
        events: Arc::clone(&events),
    };
    let host = {
        let lines = Arc::clone(&lines);
        thread::spawn(move || {
            let connection = listener.accept(Some(WAIT)).expect("accepts");
            dsa_host_core::video::serve_connection_idle(
                connection,
                &decoders,
                "dsa-host test",
                &|line: &str| lines.lock().unwrap().push(line.to_string()),
                idle_after,
            )
        })
    };
    let mut guest = connector.connect(WAIT).expect("connects");
    send(
        guest.as_mut(),
        Body::Hello(local_hello(Role::GuestVideo, "dsa-codec2 test")),
    );
    open(guest.as_mut(), VideoCodec::H264, 1280, 720);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    (guest, host, events, lines)
}

#[test]
fn nfr1_a_stream_that_ends_releases_its_decoder_before_the_platform_hears_and_logs_it_once() {
    // The 4K stream's buffers went only when every video had closed; with any other video
    // open (a music app's looping cover) they stayed for as long as it played.
    let (mut guest, host, events, lines) = connect_freeing(Duration::from_secs(60));
    send(guest.as_mut(), packet(1, &[1]));
    send(guest.as_mut(), packet(2, &[2]));
    frame(next(guest.as_mut()));
    frame(next(guest.as_mut()));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    assert_eq!(
        *events.lock().unwrap(),
        ["opened", "released", "dropped", "decoder closed"]
    );
    let lines = lines.lock().unwrap();
    let ended: Vec<_> = lines.iter().filter(|l| l.contains("ended")).collect();
    assert_eq!(ended.len(), 1, "{lines:?}");
    let line = ended[0];
    assert!(
        line.starts_with(
            "video: the H.264 2x2 stream ended after 2 pictures (the guest closed it)"
        ),
        "{line}"
    );
    assert!(line.contains("pictures in flight"), "{line}");
    assert!(
        line.contains("its 3840x2880 NV12 staging texture"),
        "{line}"
    );
}

#[test]
fn nfr1_an_idle_stream_gives_back_its_buffers_once_and_plays_on_after() {
    let idle_after = Duration::from_millis(100);
    let (mut guest, host, events, lines) = connect_freeing(idle_after);
    send(guest.as_mut(), packet(1, &[1]));
    frame(next(guest.as_mut()));
    // Paused: the whole decoder goes once, not again every interval while nothing comes.
    wait_for(&events, 4);
    thread::sleep(idle_after * 4);
    assert_eq!(
        *events.lock().unwrap(),
        ["opened", "released", "dropped", "decoder closed"]
    );
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("no packet for")
                && l.contains("released its decoder")
                && l.contains("its 3840x2880 NV12 staging texture")),
        "{:?}",
        lines.lock().unwrap()
    );
    // Playing again: a decoder opens again and the stream goes on, and a second pause lets it
    // go again.
    send(guest.as_mut(), packet(2, &[7]));
    assert_eq!(frame(next(guest.as_mut())).nv12, vec![7; 6]);
    wait_for(&events, 8);
    thread::sleep(idle_after * 4);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "opened",
            "released",
            "dropped",
            "decoder closed",
            "opened",
            "released",
            "dropped",
            "decoder closed"
        ]
    );
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    // The stream's end lets go of nothing more: its decoder went while it was idle.
    assert_eq!(events.lock().unwrap().len(), 8);
}

#[test]
fn nfr1_a_stream_end_line_says_what_its_pictures_in_flight_held() {
    let line = dsa_host_core::video::stream_end_line(
        Codec::Av1,
        Some((3840, 1920)),
        900,
        &VideoEnd::Failed("the connection failed".into()),
        Some("its staging texture"),
    );
    // 3840 x 1920 x 1.5 bytes, three of them.
    assert_eq!(
        line,
        "video: the AV1 3840x1920 stream ended after 900 pictures (the connection failed); \
         let go of its decoder, up to 3 pictures in flight (31.6 MiB), its staging texture"
    );
}

#[test]
fn fr26_a_streams_numbers_go_to_the_log_every_few_seconds() {
    let start = Instant::now();
    let mut stats = StreamStats::default();
    // Nothing has happened: nothing to say.
    assert_eq!(stats.report(start + STATS_INTERVAL * 2, Codec::Av1), None);
    for i in 0..150u32 {
        let at = start + Duration::from_millis(u64::from(i) * 33);
        stats.decoded(at, Duration::from_millis(4), 1);
        stats.decoder(DecoderReport {
            readback: Duration::from_millis(1),
            readbacks: 1,
            surface: Some("640x384 NV12, pitch 640, chroma at row 384".into()),
        });
        if i < 2 {
            stats.dropped(at, true);
            continue;
        }
        stats.handed_on(at, (640, 360), Duration::from_millis(10));
        stats.sent(Duration::from_millis(1));
    }
    // Not before the interval.
    assert_eq!(
        stats.report(start + Duration::from_secs(4), Codec::Av1),
        None
    );
    let line = stats
        .report(start + STATS_INTERVAL, Codec::Av1)
        .expect("a line once the interval has passed");
    assert!(
        line.starts_with("video: AV1 640x360 over 5.0 s: 150 packets"),
        "{line}"
    );
    assert!(line.contains("150 pictures decoded (30.0/s)"), "{line}");
    assert!(line.contains("148 handed on (29.6/s)"), "{line}");
    assert!(
        line.contains(
            "2 dropped (2 flushed, 0 malformed, 0 before a key frame, 0 not written by the \
             decoder)"
        ),
        "{line}"
    );
    assert!(
        line.contains("decode 4.00 (copy out of the GPU 1.00)"),
        "{line}"
    );
    assert!(
        line.contains("waiting for the guest to take a picture 10.00"),
        "{line}"
    );
    assert!(line.contains("send 1.00"), "{line}");
    assert!(line.contains("chroma at row 384"), "{line}");
    // A new count starts: the next line comes an interval later, not at once.
    assert_eq!(
        stats.report(start + STATS_INTERVAL + Duration::from_secs(1), Codec::Av1),
        None
    );
}

#[test]
fn fr26_messages_keep_their_order_behind_the_pictures_in_flight() {
    // More pictures than may wait for the guest, then a flush: every picture comes out in
    // its order and the flush's answer after them, as the guest reads them.
    let (mut guest, host, _log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 0, 0);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    let count = PICTURES_IN_FLIGHT as u64 * 3;
    for index in 1..=count + 1 {
        send(guest.as_mut(), packet(index, &[index as u8]));
    }
    for index in 1..=count {
        let picture = frame(next(guest.as_mut()));
        assert_eq!(picture.frame_index, index);
        assert_eq!(picture.nv12, vec![index as u8; 6]);
    }
    send(guest.as_mut(), Body::VideoFlush(VideoFlush {}));
    assert!(matches!(next(guest.as_mut()), Body::VideoFlushed(_)));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
}

#[test]
fn fr26_a_picture_the_decoder_never_wrote_is_not_handed_on_and_its_work_ends() {
    // A hardware decoder may hand back a surface it never decoded into: zeros, solid green
    // in the app. Before, it went to the guest as a picture like any other, which the guest
    // wrote into a buffer of the app's surface.
    let (mut guest, host, _log) = connect(Role::GuestVideo);
    open(guest.as_mut(), VideoCodec::H264, 0, 0);
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    // The fake decoder makes a picture of each packet's first byte: 0 is a surface of zeros.
    send(guest.as_mut(), packet(1, &[10]));
    send(guest.as_mut(), packet(2, &[0]));
    send(guest.as_mut(), packet(3, &[30]));
    send(guest.as_mut(), packet(4, &[40]));
    let first = frame(next(guest.as_mut()));
    assert_eq!((first.frame_index, first.nv12.clone()), (1, vec![10; 6]));
    // Packet 2's work ends with no picture, so the app's surface keeps the last good one.
    let none = frame(next(guest.as_mut()));
    assert_eq!(none.frame_index, 2);
    assert_eq!((none.width, none.height, none.stride), (0, 0, 0));
    assert!(none.nv12.is_empty());
    assert!(!none.end_of_stream);
    // And the stream plays on.
    let third = frame(next(guest.as_mut()));
    assert_eq!((third.frame_index, third.nv12.clone()), (3, vec![30; 6]));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
}

#[test]
fn fr26_only_a_picture_with_a_part_never_written_counts_as_unwritten() {
    // 4x4 NV12, rows of 4 bytes: four luma rows, then two chroma rows of Cb, Cr pairs.
    let flat = |luma: u8, chroma: u8| {
        let mut nv12 = vec![luma; 16];
        nv12.extend(vec![chroma; 8]);
        nv12
    };
    // Every sample zero: what a surface holds before anything is decoded into it.
    assert!(nv12_holds_no_picture(&flat(0, 0), 4, 4, 4));
    // Black, in limited and in full range, and a dark green: real pictures.
    assert!(!nv12_holds_no_picture(&flat(16, 128), 4, 4, 4));
    assert!(!nv12_holds_no_picture(&flat(0, 128), 4, 4, 4));
    assert!(!nv12_holds_no_picture(&flat(1, 0), 4, 4, 4));
    // A green band: the bottom rows and their chroma never written.
    let mut band = flat(81, 90);
    band[12..16].fill(0);
    band[20..24].fill(0);
    assert!(nv12_holds_no_picture(&band, 4, 4, 4));
    // A picture shorter than its size is left to the checks of its length.
    assert!(!nv12_holds_no_picture(&flat(0, 0)[..20], 4, 4, 4));
    // A 720x1280 Short whose every row is written.
    let (width, height) = (720usize, 1280usize);
    let mut short = vec![81u8; width * height];
    short.extend(vec![90u8; width * height / 2]);
    assert!(!nv12_holds_no_picture(&short, 720, 1280, 720));
    // The same Short with its last eight rows (and their chroma) still zero.
    short[width * (height - 8)..width * height].fill(0);
    short[width * height + width * (height / 2 - 4)..].fill(0);
    assert!(nv12_holds_no_picture(&short, 720, 1280, 720));
}

#[test]
fn fr26_the_pictures_a_drain_brings_out_count_as_decoded() {
    // A Short that loops ends its stream: the drain brings out the pictures the decoder held
    // back. They were counted handed on but not decoded, so a window read "138 pictures
    // decoded, 140 handed on".
    let start = Instant::now();
    let mut stats = StreamStats::default();
    for i in 0..138u32 {
        let at = start + Duration::from_millis(u64::from(i) * 33);
        stats.decoded(at, Duration::from_millis(1), 1);
        stats.handed_on(at, (720, 1280), Duration::ZERO);
    }
    stats.drained(start, 2);
    stats.handed_on(start, (720, 1280), Duration::ZERO);
    stats.handed_on(start, (720, 1280), Duration::ZERO);
    stats.not_written(start);
    let line = stats
        .report(start + STATS_INTERVAL, Codec::Av1)
        .expect("a line once the interval has passed");
    assert!(line.contains("138 packets, 140 pictures decoded"), "{line}");
    assert!(line.contains("140 handed on"), "{line}");
    assert!(
        line.contains(
            "1 dropped (0 flushed, 0 malformed, 0 before a key frame, 1 not written by the \
             decoder)"
        ),
        "{line}"
    );
}
