//! A stream that sends its parameter sets the way Firefox (GeckoView) does: never as codec
//! configuration, only in front of the first key frame after its decoder starts or is flushed,
//! in the same packet and with no flag on it, and every later key frame without them. The host
//! keeps those sets, so a decoder it opens again after an idle spell can decode the stream.
//! The decoder is a fake that needs an SPS and a PPS before it decodes anything, as an H.264
//! decoder does, and keeps one reference picture; the connection is the in-memory transport.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::video::{
    serve_connection_idle, Codec, CodecSupport, Packet, Picture, StreamStats, VideoDecoder,
    VideoDecoders, VideoEnd, STATS_INTERVAL,
};
use dsa_host_core::video_keyframe::{inline_parameter_sets, Access};
use dsa_host_core::video_restore::{Restore, MAX_RESTORE_PACKETS};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, Role, VideoCodec, VideoDecoderOpen, VideoFrame, VideoPacket,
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
const IDLE: Duration = Duration::from_millis(100);

/// What a delta frame decodes to on a decoder that holds no reference picture.
const GARBAGE: u8 = 0xee;

/// The Cb and Cr of a picture with no colour.
const NEUTRAL_CHROMA: u8 = 128;

const SPS: [u8; 3] = [0x67, 0x42, 0xc0];
const PPS: [u8; 2] = [0x68, 0xce];

/// The NAL units of a packet built by [`units`]: what follows each four-byte start code.
fn split(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= data.len() {
        if data[at..at + 4] != [0, 0, 0, 1] {
            at += 1;
            continue;
        }
        let start = at + 4;
        let end = (start..data.len().saturating_sub(3))
            .find(|&i| data[i..i + 4] == [0, 0, 0, 1])
            .unwrap_or(data.len());
        out.push(&data[start..end]);
        at = end;
    }
    out
}

/// An Annex B packet of `units`.
fn units(units: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    }
    out
}

/// A decoder that, as an H.264 decoder does, decodes nothing before it has seen an SPS and a
/// PPS, from whatever packet they came in, and keeps one reference picture. A key frame's
/// picture is its slice's last byte; a delta frame's is the reference plus its last byte.
struct ParameterSetDecoder {
    sps: bool,
    pps: bool,
    reference: Option<u8>,
    events: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoder for ParameterSetDecoder {
    fn decode(&mut self, packet: Packet) -> Result<Vec<Picture>, String> {
        let mut out = Vec::new();
        for unit in split(&packet.data) {
            match unit[0] & 0x1f {
                7 => self.sps = true,
                8 => self.pps = true,
                kind @ (1 | 5) => {
                    if !(self.sps && self.pps) {
                        return Err("the decoder has no parameter sets".into());
                    }
                    let value = *unit.last().expect("a slice with data");
                    let shown = if kind == 5 {
                        self.reference = Some(value);
                        value
                    } else if let Some(reference) = self.reference {
                        let next = reference.wrapping_add(value);
                        self.reference = Some(next);
                        next
                    } else {
                        GARBAGE
                    };
                    // The value is the luma; the chroma is neutral, as in any picture a
                    // decoder writes. A luma of 0 over a chroma of 0 is what a surface holds
                    // before anything is decoded into it, and the host drops it.
                    let mut nv12 = vec![shown; 4];
                    nv12.extend_from_slice(&[NEUTRAL_CHROMA; 2]);
                    out.push(Picture {
                        id: packet.id,
                        width: 2,
                        height: 2,
                        stride: 2,
                        nv12,
                        slot: None,
                    });
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn drain(&mut self) -> Result<Vec<Picture>, String> {
        Ok(Vec::new())
    }

    fn flush(&mut self) {
        self.reference = None;
    }

    fn release(&mut self) -> Option<String> {
        self.events.lock().unwrap().push("released".into());
        changed().ring();
        None
    }
}

struct ParameterSetDecoders {
    events: Arc<Mutex<Vec<String>>>,
}

impl VideoDecoders for ParameterSetDecoders {
    fn capabilities(&self) -> Vec<CodecSupport> {
        vec![CodecSupport {
            codec: Codec::H264,
            max_width: 1920,
            max_height: 1088,
        }]
    }

    fn open(&self, _: Codec, _: u32, _: u32) -> Result<Box<dyn VideoDecoder>, String> {
        self.events.lock().unwrap().push("opened".into());
        changed().ring();
        Ok(Box::new(ParameterSetDecoder {
            sps: false,
            pps: false,
            reference: None,
            events: Arc::clone(&self.events),
        }))
    }
}

type Stream = (
    Box<dyn Connection>,
    thread::JoinHandle<VideoEnd>,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<String>>>,
);

fn stream() -> Stream {
    let (mut listener, mut connector) = memory::pair();
    let events = Arc::new(Mutex::new(Vec::new()));
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let decoders = ParameterSetDecoders {
        events: Arc::clone(&events),
    };
    let host = {
        let lines = Arc::clone(&lines);
        thread::spawn(move || {
            let connection = listener.accept(Some(WAIT)).expect("accepts");
            serve_connection_idle(
                connection,
                &decoders,
                "dsa-host test",
                &|line: &str| lines.lock().unwrap().push(line.to_string()),
                IDLE,
            )
        })
    };
    let mut guest = connector.connect(WAIT).expect("connects");
    send(
        guest.as_mut(),
        Body::Hello(local_hello(Role::GuestVideo, "dsa-codec2 test")),
    );
    assert!(matches!(next(guest.as_mut()), Body::HelloAccepted(_)));
    assert!(matches!(next(guest.as_mut()), Body::VideoCapabilities(_)));
    send(
        guest.as_mut(),
        Body::VideoDecoderOpen(VideoDecoderOpen {
            codec: VideoCodec::H264 as i32,
            width: 384,
            height: 288,
            picture_region_id: 0,
        }),
    );
    assert!(matches!(next(guest.as_mut()), Body::VideoDecoderOpened(o) if o.ok));
    (guest, host, events, lines)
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

fn frame(connection: &mut dyn Connection) -> VideoFrame {
    match next(connection) {
        Body::VideoFrame(frame) => frame,
        other => panic!("expected a picture, got {other:?}"),
    }
}

fn value(frame: &VideoFrame) -> Option<u8> {
    frame.nv12.first().copied()
}

/// A packet as Firefox queues it: never flagged as codec configuration.
fn packet(frame_index: u64, data: Vec<u8>) -> Body {
    Body::VideoPacket(VideoPacket {
        frame_index,
        timestamp_us: frame_index as i64 * 40_000,
        data,
        codec_config: false,
        end_of_stream: false,
    })
}

/// The first key frame after the decoder starts or is flushed: the SPS and PPS in front of
/// the IDR slice, in one packet.
fn first_key(frame_index: u64, value: u8) -> Body {
    packet(frame_index, units(&[&SPS, &PPS, &[0x65, 0x88, value]]))
}

/// A later key frame, without parameter sets.
fn key(frame_index: u64, value: u8) -> Body {
    packet(frame_index, units(&[&[0x65, 0x88, value]]))
}

fn delta(frame_index: u64, value: u8) -> Body {
    packet(frame_index, units(&[&[0x41, 0x9a, value]]))
}

fn wait_for(events: &Mutex<Vec<String>>, entry: &str, count: usize) {
    let deadline = Instant::now() + WAIT;
    // A ring counted after the look makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    while events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| *e == entry)
        .count()
        < count
    {
        assert!(Instant::now() < deadline, "{:?}", events.lock().unwrap());
        changed().wait_until(&mut seen, Some(deadline));
    }
}

#[test]
fn pr4_firefox_inline_parameter_sets_are_found_in_its_first_key_frame() {
    let sets = inline_parameter_sets(Codec::H264, &units(&[&SPS, &PPS, &[0x65, 0x88, 1]]))
        .expect("the SPS and PPS in front of the IDR slice");
    assert_eq!(sets.data, units(&[&SPS, &PPS]));
    assert!(sets.complete);
    // A PPS alone is a partial set; a picture with none has none; VP9 and AV1 carry none.
    let pps = inline_parameter_sets(Codec::H264, &units(&[&PPS, &[0x41, 0x9a, 1]])).unwrap();
    assert!(!pps.complete);
    assert_eq!(
        inline_parameter_sets(Codec::H264, &units(&[&[0x65, 0x88, 1]])),
        None
    );
    assert_eq!(inline_parameter_sets(Codec::Vp9, &[0x82, 0x49, 0x83]), None);
    // HEVC: VPS, SPS and PPS in front of an IDR_W_RADL picture.
    let hevc = units(&[
        &[0x40, 0x01, 1],
        &[0x42, 0x01, 1],
        &[0x44, 0x01, 1],
        &[0x26, 0x01, 1],
    ]);
    let sets = inline_parameter_sets(Codec::Hevc, &hevc).unwrap();
    assert!(sets.complete);
    assert_eq!(split(&sets.data).len(), 3);
}

#[test]
fn pr4_firefox_inline_parameter_sets_become_the_streams_configuration() {
    let picture = |id: u64, data: Vec<u8>| Packet {
        id,
        data,
        codec_config: false,
        timestamp_us: id as i64,
    };
    let sets = |id: u64, data: Vec<u8>| Packet {
        id,
        data,
        codec_config: true,
        timestamp_us: id as i64,
    };
    let mut restore = Restore::new();
    restore.inline_configuration(sets(0, units(&[&SPS, &PPS])), true);
    restore.decoded(
        &picture(0, units(&[&SPS, &PPS, &[0x65, 0x88, 1]])),
        Access::Key,
    );
    restore.decoded(&picture(1, units(&[&[0x41, 0x9a, 1]])), Access::Delta);
    // A later key frame without sets: the sets in effect are still given first.
    restore.decoded(&picture(2, units(&[&[0x65, 0x88, 2]])), Access::Key);
    let given = restore.packets();
    assert_eq!(given[0].data, units(&[&SPS, &PPS]));
    assert!(given[0].codec_config);
    assert_eq!(given.len(), 2);
    assert_eq!(restore.config_packets().len(), 1);
    // The same sets again (a stream that repeats them at every key frame) are kept once.
    restore.inline_configuration(sets(3, units(&[&SPS, &PPS])), true);
    assert_eq!(restore.config_packets().len(), 1);
    // After a flush nothing can be restored, but the sets stay for the next decoder.
    restore.lost();
    assert!(!restore.can_restore());
    assert_eq!(restore.config_packets()[0].data, units(&[&SPS, &PPS]));
}

#[test]
fn pr4_firefox_stream_resumes_after_its_decoder_was_released() {
    // Firefox paused past the idle time. The stream's last key frame came without parameter
    // sets; the decoder opened again is given the sets from the first one, and the stream
    // goes on from the picture it paused at.
    let (mut guest, host, events, lines) = stream();
    send(guest.as_mut(), first_key(0, 10));
    send(guest.as_mut(), delta(1, 1));
    send(guest.as_mut(), key(2, 20));
    send(guest.as_mut(), delta(3, 2));
    let shown: Vec<_> = (0..4).map(|_| value(&frame(guest.as_mut()))).collect();
    assert_eq!(shown, [Some(10), Some(11), Some(20), Some(22)]);
    wait_for(&events, "released", 1);
    send(guest.as_mut(), delta(4, 3));
    let resumed = frame(guest.as_mut());
    assert_eq!((resumed.frame_index, value(&resumed)), (4, Some(25)));
    send(guest.as_mut(), delta(5, 1));
    let after = frame(guest.as_mut());
    assert_eq!((after.frame_index, value(&after)), (5, Some(26)));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
    let lines = lines.lock().unwrap();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("opened its decoder again where it stood")),
        "{lines:?}"
    );
}

#[test]
fn pr4_firefox_stream_decodes_its_next_key_frame_on_a_decoder_opened_again() {
    // The stream decoded more since its last key frame than is kept, so the decoder opened
    // again after the pause starts at the next key frame, which Firefox sends without
    // parameter sets. Before the host kept the sets it found in the first key frame, that
    // decoder failed on every key frame, and the picture stayed still for good while the
    // sound played on.
    let (mut guest, host, events, _lines) = stream();
    send(guest.as_mut(), first_key(0, 10));
    assert_eq!(value(&frame(guest.as_mut())), Some(10));
    let deltas = MAX_RESTORE_PACKETS as u64 + 1;
    for index in 1..=deltas {
        send(guest.as_mut(), delta(index, 1));
        assert!(value(&frame(guest.as_mut())).is_some());
    }
    wait_for(&events, "released", 1);
    // A delta frame after the pause has nothing to stand on: no picture, no error.
    send(guest.as_mut(), delta(deltas + 1, 1));
    let skipped = frame(guest.as_mut());
    assert_eq!(skipped.frame_index, deltas + 1);
    assert_eq!(value(&skipped), None);
    // The next key frame decodes.
    send(guest.as_mut(), key(deltas + 2, 30));
    let keyed = frame(guest.as_mut());
    assert_eq!((keyed.frame_index, value(&keyed)), (deltas + 2, Some(30)));
    send(guest.as_mut(), delta(deltas + 3, 2));
    assert_eq!(value(&frame(guest.as_mut())), Some(32));
    guest.close();
    assert_eq!(host.join().unwrap(), VideoEnd::Closed);
}

#[test]
fn pr4_pictures_out_of_presentation_order_are_counted_in_the_streams_line() {
    // Firefox keeps only a picture later than the last it showed. A decoder that gives its
    // pictures in decode order (I0 P3 B1 B2) gets most of them dropped there, so the host's
    // line says how many went out of order, and a flush or a seek back is not counted.
    let mut stats = StreamStats::default();
    let start = Instant::now();
    stats.decoded(start, Duration::from_millis(1), 1);
    for timestamp in [0, 120_000, 40_000, 80_000, 240_000] {
        stats.presented(timestamp);
    }
    assert_eq!(stats.out_of_order(), 1);
    stats.order_reset();
    stats.presented(0);
    assert_eq!(stats.out_of_order(), 1);
    let line = stats
        .report(start + STATS_INTERVAL, Codec::H264)
        .expect("a line once the interval has passed");
    assert!(
        line.contains("; 1 went out after a later picture (out of presentation order); average ms"),
        "{line}"
    );
    // The count starts again, the order does not: a picture earlier than the last still counts.
    assert_eq!(stats.out_of_order(), 0);
    stats.presented(40_000);
    stats.presented(0);
    assert_eq!(stats.out_of_order(), 1);
    // A stream in order says nothing of it.
    let mut ordered = StreamStats::default();
    ordered.decoded(start, Duration::from_millis(1), 1);
    for timestamp in [0, 40_000, 80_000] {
        ordered.presented(timestamp);
    }
    let line = ordered.report(start + STATS_INTERVAL, Codec::H264).unwrap();
    assert!(!line.contains("presentation order"), "{line}");
}
