//! The guest's video, decoded on the host's hardware decoder.
//!
//! The guest's codec HAL opens one connection to the video port for each decoder an app
//! creates (`MediaCodec`). It sends the stream's packets in decode order; the host decodes
//! them on its own hardware and sends each picture back, in presentation order, as 8-bit
//! 4:2:0 (NV12). The HAL copies each picture into the buffer the app (or its surface) gave
//! it, so decoded frames reach the app the way a software decoder's do, while the decoding
//! itself costs the guest nothing.
//!
//! [`serve_connection`] runs one connection: the handshake (a Hello of
//! [`Role::GuestVideo`], which needs no secret), the host's [`VideoCapabilities`], the open,
//! and then packets in and pictures out. Any guest process can reach the port, so every
//! message is checked and nothing the peer sends can take the host down: a bad stream is an
//! error on that connection only.
//!
//! After the decoder opens, after every flush and after a packet it failed on, it takes
//! packets only from a key frame on ([`crate::video_keyframe`]): a packet before one refers to
//! pictures the decoder does not hold, and its picture would be green. Such a packet gets a
//! [`VideoFrame`] with no picture (no size, no planes, not the end of the stream), so its work
//! in the guest ends at once.
//!
//! Where the host shares memory with the guest ([`crate::video_slots`]), a stream whose guest
//! maps the same region gets its pictures there instead of in the messages: each
//! [`VideoFrame`] then names a slot of the region, and the guest gives the slot back once it
//! has copied the picture. Before it decodes a packet, the host waits for the guest to give
//! back slots while the stream holds nearly all it may; a picture that finds no slot (the
//! region is full, or the guest is slow) goes in its message as before. A stream whose guest
//! maps no region, or another one, sends every picture in its message, and the reason is
//! logged once.
//!
//! A stream that gets no packet for [`IDLE_AFTER`] (a paused video, or a feed's preview that
//! decoded a picture and was never fed again) lets its whole decoder go
//! ([`VideoDecoder::release`]), and the platform hears it ([`VideoDecoders::decoder_closed`]).
//! The connection stays open. The next packet opens a decoder again, and
//! [`crate::video_restore`] makes it stand where the old one stood, or else start at the next
//! key frame, so the guest never sees a picture decoded without its references.
//!
//! Nothing here names a host operating system API. The platform supplies the decoder through
//! [`VideoDecoders`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    Envelope, Role, VideoCapabilities, VideoCodec, VideoCodecSupport, VideoDecoderOpened,
    VideoError, VideoFlushed, VideoFrame,
};
use dsa_protocol::handshake::{host_accept_open, local_hello};
use dsa_protocol::{decode, encode};
use dsa_transport::{Connection, FrameSender, Listener, Stop, TransportError};

use crate::accept_wait;
use crate::video_keyframe::{inline_parameter_sets, Admit, KeyframeGate, MAX_SKIPPED};
use crate::video_layout::nv12_holds_no_picture;
use crate::video_restore::Restore;
use crate::video_slots::{PictureSlots, Slot, StreamSlots, SLOTS_PER_STREAM};

/// The vsock port the guest's codec HAL connects to.
pub const VIDEO_PORT: u32 = 5569;

/// How long the host waits for the guest's Hello and its VideoDecoderOpen.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest packet the host takes: 8 MiB, more than any access unit of a 4K stream.
pub const MAX_PACKET_BYTES: usize = 8 * 1024 * 1024;

/// The most decoders that run at once for one guest. A hardware decoder has a few sessions;
/// a guest that asks for more gets an answer saying so, and its app falls back to another
/// decoder.
pub const MAX_DECODERS: usize = 8;

/// The most packets the host keeps the guest's frame index for, waiting for their pictures.
/// A decoder holds at most a few dozen; a stream whose pictures never come cannot make the
/// host keep more.
pub const MAX_PENDING: usize = 256;

/// A coding format the host decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Vp9,
    Av1,
}

impl Codec {
    /// The format a control message names, if it is one.
    pub fn from_control(codec: i32) -> Option<Codec> {
        match VideoCodec::try_from(codec) {
            Ok(VideoCodec::H264) => Some(Codec::H264),
            Ok(VideoCodec::Hevc) => Some(Codec::Hevc),
            Ok(VideoCodec::Vp9) => Some(Codec::Vp9),
            Ok(VideoCodec::Av1) => Some(Codec::Av1),
            _ => None,
        }
    }

    pub fn to_control(self) -> VideoCodec {
        match self {
            Codec::H264 => VideoCodec::H264,
            Codec::Hevc => VideoCodec::Hevc,
            Codec::Vp9 => VideoCodec::Vp9,
            Codec::Av1 => VideoCodec::Av1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Vp9 => "VP9",
            Codec::Av1 => "AV1",
        }
    }
}

/// One format the host's hardware decodes, up to a picture size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecSupport {
    pub codec: Codec,
    pub max_width: u32,
    pub max_height: u32,
}

/// One packet for the platform's decoder. `id` is the host's own, in the order the packets
/// arrived, and comes back on the picture the packet becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub id: u64,
    pub data: Vec<u8>,
    /// Codec configuration (parameter sets) rather than a picture.
    pub codec_config: bool,
    /// When the guest presents the picture, in microseconds, as it gave it. A decoder that
    /// puts its pictures in presentation order by time (VideoToolbox) is given it.
    pub timestamp_us: i64,
}

/// One decoded picture, NV12: `stride * height` bytes of luma, then `stride * ceil(height/2)`
/// of interleaved chroma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// The id of the packet it came from.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// The picture's bytes, unless it is in `slot`.
    pub nv12: Vec<u8>,
    /// The slot of the shared picture region the decoder wrote the picture into, when the
    /// stream has one ([`VideoDecoder::use_slots`]); `nv12` is empty then.
    pub slot: Option<Slot>,
}

impl Picture {
    /// The bytes an NV12 picture of this size and stride takes.
    pub fn nv12_len(width: u32, height: u32, stride: u32) -> Option<usize> {
        if stride < width || width == 0 || height == 0 {
            return None;
        }
        let rows = height as usize + (height as usize).div_ceil(2);
        (stride as usize).checked_mul(rows)
    }
}

/// What a decoder did on its own since it was last asked, for the stream's log line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecoderReport {
    /// Time spent copying pictures out of the decoder's surfaces into memory.
    pub readback: Duration,
    /// How many pictures that was.
    pub readbacks: u32,
    /// How the last picture's surface was laid out (its size, row pitch and where its chroma
    /// was read from), when the decoder can say.
    pub surface: Option<String>,
}

/// One decoder session on the host's hardware.
pub trait VideoDecoder: Send {
    /// Takes one packet and returns the pictures that are ready now, in presentation order.
    fn decode(&mut self, packet: Packet) -> Result<Vec<Picture>, String>;
    /// The stream has ended: returns every picture still held.
    fn drain(&mut self) -> Result<Vec<Picture>, String>;
    /// Drops every packet and picture held, as for a seek.
    fn flush(&mut self);
    /// What the decoder did since the last call, and resets it. A decoder with nothing of its
    /// own to say reports nothing.
    fn take_report(&mut self) -> DecoderReport {
        DecoderReport::default()
    }
    /// The stream's pictures may go into slots of the shared picture region: a decoder that
    /// can write a picture straight into a slot ([`StreamSlots::take`], [`StreamSlots::write`])
    /// returns it with [`Picture::slot`] set and no bytes, which saves a copy. A decoder that
    /// cannot ignores this, and its pictures are copied into slots for it.
    fn use_slots(&mut self, slots: Arc<StreamSlots>) {
        let _ = slots;
    }
    /// The decoder is about to be dropped: the stream has ended, or it has had no packet for
    /// [`IDLE_AFTER`] and a new decoder is opened when the next one comes. It lets go of
    /// everything it holds now, in the order its platform needs, and says what that was, for
    /// the log.
    fn release(&mut self) -> Option<String> {
        None
    }
}

/// The host's video decoders.
pub trait VideoDecoders: Send + Sync {
    /// The formats the host's hardware decodes. Asked once for each connection.
    fn capabilities(&self) -> Vec<CodecSupport>;
    /// Opens a decoder for `codec`, for a stream of about `width` by `height` (0 when not
    /// known).
    fn open(&self, codec: Codec, width: u32, height: u32) -> Result<Box<dyn VideoDecoder>, String>;
    /// Every connection has ended and every decoder is closed. A platform whose decoders
    /// share a device or a media library lets it go here, since nothing uses it until the
    /// guest opens a decoder again: a host that kept them would hold the memory a video
    /// played with for as long as it runs. Called by [`serve`] each time the last running
    /// connection ends; a decoder may open again at any moment after.
    fn all_closed(&self) {}
    /// The slots of the memory this host shares with the guest for decoded pictures, mapped
    /// now; asked when a guest that maps such a region opens a decoder. An error says why
    /// there are none (the host shares no memory with this guest, or cannot map it), and the
    /// stream's pictures then go in their messages.
    fn picture_slots(&self) -> Result<Arc<PictureSlots>, String> {
        Err("this host shares no memory with the guest".into())
    }
    /// One stream's decoder has been released and dropped, whether or not others still run.
    /// A platform whose decoders share a device gives back what that one decoder left there
    /// (the driver's spare memory, the heap's free blocks): waiting for the last decoder kept a
    /// 4K stream's memory for as long as any other video, however small, was open.
    fn decoder_closed(&self) {}
}

/// How long a stream goes without a packet before its decoder is released and dropped, to be
/// opened again with the next packet ([`crate::video_restore`]). Long enough that a stream
/// that is only slow (a live stream buffering) keeps its decoder, short enough that a paused
/// video, or an app that stopped feeding its codec without releasing it, gives its memory back
/// before anyone looks.
pub const IDLE_AFTER: Duration = Duration::from_secs(10);

/// The log line for a stream that ended: its format and largest picture, how many pictures it
/// gave, why it ended, and what was let go with its decoder (`freed`, as the decoder said).
pub fn stream_end_line(
    codec: Codec,
    largest: Option<(u32, u32)>,
    pictures: u64,
    end: &VideoEnd,
    freed: Option<&str>,
) -> String {
    let size = largest
        .map(|(w, h)| format!(" {w}x{h}"))
        .unwrap_or_default();
    let why = match end {
        VideoEnd::Closed => "the guest closed it".to_string(),
        VideoEnd::Failed(why) => why.clone(),
    };
    // What waited to go to the guest is freed with the connection.
    let in_flight = largest
        .and_then(|(w, h)| Picture::nv12_len(w, h, w))
        .map(|bytes| {
            format!(
                ", up to {PICTURES_IN_FLIGHT} pictures in flight ({:.1} MiB)",
                (bytes * PICTURES_IN_FLIGHT) as f64 / (1024.0 * 1024.0)
            )
        })
        .unwrap_or_default();
    let freed = freed.map(|f| format!(", {f}")).unwrap_or_default();
    format!(
        "video: the {}{size} stream ended after {pictures} pictures ({why}); let go of its \
         decoder{in_flight}{freed}",
        codec.name()
    )
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoEnd {
    /// The guest closed it.
    Closed,
    /// It ended on an error; the detail says what.
    Failed(String),
}

fn send(connection: &mut dyn Connection, body: Body) -> Result<(), TransportError> {
    connection.send(&encode(&Envelope { body: Some(body) }))
}

fn frame_of(picture: Picture, frame_index: u64, timestamp_us: i64) -> VideoFrame {
    let (slot, slot_offset) = picture.slot.map_or((0, 0), |s| (s.number, s.offset));
    VideoFrame {
        frame_index,
        timestamp_us,
        width: picture.width,
        height: picture.height,
        stride: picture.stride,
        nv12: picture.nv12,
        end_of_stream: false,
        slot,
        slot_offset,
    }
}

/// Why the last stream sent its pictures in its messages, as last logged: the reason is
/// logged when it changes, not for every stream.
static COPY_REASON: Mutex<Option<String>> = Mutex::new(None);

fn log_copy_reason(log: &dyn Fn(&str), why: Option<&str>) {
    let mut last = COPY_REASON.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() == why {
        return;
    }
    *last = why.map(str::to_string);
    match why {
        Some(why) => log(&format!(
            "video: pictures go to the guest in their messages, a copy each: {why}"
        )),
        None => log("video: pictures go to the guest through shared memory"),
    }
}

/// The guest's frame index and timestamp of each packet whose picture has not come yet.
#[derive(Default)]
struct Pending {
    next_id: u64,
    packets: HashMap<u64, (u64, i64)>,
}

impl Pending {
    fn add(&mut self, frame_index: u64, timestamp_us: i64) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        if self.packets.len() >= MAX_PENDING {
            // The oldest has had its chance; a decoder never holds this many.
            if let Some(oldest) = self.packets.keys().min().copied() {
                self.packets.remove(&oldest);
            }
        }
        self.packets.insert(id, (frame_index, timestamp_us));
        id
    }

    fn take(&mut self, id: u64) -> Option<(u64, i64)> {
        self.packets.remove(&id)
    }

    /// Whether the picture of packet `id` has yet to go to the guest.
    fn waits_for(&self, id: u64) -> bool {
        self.packets.contains_key(&id)
    }

    /// Forgets every packet; ids go on from where they were, so a late picture of an old
    /// packet is never taken for a new one.
    fn clear(&mut self) {
        self.packets.clear();
    }
}

/// Sends `pictures` to the guest, each with its packet's frame index and timestamp. A
/// picture whose packet is unknown (it was flushed) is dropped. A picture the decoder never
/// wrote ([`nv12_holds_no_picture`]) is dropped too, and its packet gets a frame with no
/// picture, so its work in the guest ends at once.
fn send_pictures(
    connection: &mut dyn Connection,
    outgoing: &mut Outgoing,
    pending: &mut Pending,
    slots: Option<&StreamSlots>,
    pictures: Vec<Picture>,
) -> Result<(), TransportError> {
    for mut picture in pictures {
        // A picture that is not sent gives its slot back at once.
        let drop_slot = |picture: &Picture| {
            if let (Some(slot), Some(slots)) = (picture.slot, slots) {
                slots.give_back(slot.number);
            }
        };
        let Some((frame_index, timestamp_us)) = pending.take(picture.id) else {
            drop_slot(&picture);
            outgoing.stats().dropped(Instant::now(), true);
            continue;
        };
        let expected = Picture::nv12_len(picture.width, picture.height, picture.stride);
        let has = match picture.slot {
            Some(slot) => slots.is_some().then_some(slot.len),
            None => Some(picture.nv12.len()),
        };
        if expected.is_none() || expected != has {
            drop_slot(&picture);
            outgoing.stats().dropped(Instant::now(), false);
            continue;
        }
        // A surface the decoder handed back without writing it (zeros: solid green) never
        // reaches the guest. Its packet's work ends at once with no picture, so the app's
        // surface keeps showing the last good one, rather than waiting for one that never
        // comes.
        let (width, height, stride) = (picture.width, picture.height, picture.stride);
        let blank = |bytes: &[u8]| nv12_holds_no_picture(bytes, width, height, stride);
        let unwritten = match (picture.slot, slots) {
            (Some(slot), Some(slots)) => slots.read(&slot, blank).unwrap_or(false),
            _ => blank(&picture.nv12),
        };
        if unwritten {
            drop_slot(&picture);
            outgoing.stats().not_written(Instant::now());
            let none = VideoFrame {
                frame_index,
                timestamp_us,
                ..VideoFrame::default()
            };
            outgoing.send_small(connection, Body::VideoFrame(none))?;
            continue;
        }
        outgoing.stats().presented(timestamp_us);
        // A picture the decoder left in memory goes into a slot here, when one is free.
        if let (None, Some(slots)) = (picture.slot, slots) {
            if let Some(slot) = slots.take(picture.nv12.len()) {
                let nv12 = std::mem::take(&mut picture.nv12);
                if slots.write(&slot, |bytes| {
                    bytes.copy_from_slice(&nv12);
                    true
                }) {
                    picture.slot = Some(slot);
                } else {
                    slots.give_back(slot.number);
                    picture.nv12 = nv12;
                }
            }
        }
        let size = (picture.width, picture.height);
        match (picture.slot, slots) {
            (Some(slot), Some(slots)) => {
                slots.lend(&slot);
                outgoing.send_small(
                    connection,
                    Body::VideoFrame(frame_of(picture, frame_index, timestamp_us)),
                )?;
                outgoing.stats().in_slot(Instant::now(), size);
            }
            _ => {
                let waited = outgoing.send(
                    connection,
                    Body::VideoFrame(frame_of(picture, frame_index, timestamp_us)),
                )?;
                outgoing.stats().handed_on(Instant::now(), size, waited);
            }
        }
    }
    Ok(())
}

/// How often a stream's numbers go to the log while it plays.
pub const STATS_INTERVAL: Duration = Duration::from_secs(5);

/// The pictures that may wait, encoded, for the guest to take them while the decoder goes on
/// with the next packets. The guest takes a picture only once its app's surface has a buffer
/// for it; with nothing waiting here, the decoder stood still for as long, and a stream whose
/// buffers came back unevenly played at the pace of its slowest picture. Each waiting picture
/// is one decoded frame in memory (345 KiB at 640x360, 13.5 MiB at 4096x2304), so they are few.
pub const PICTURES_IN_FLIGHT: usize = 3;

/// One stream's numbers over a few seconds: how many packets came in and pictures went out,
/// and where the time went. Written to the log every [`STATS_INTERVAL`], so a stream that
/// plays slowly says which stage holds it up.
#[derive(Debug, Default, Clone)]
pub struct StreamStats {
    started: Option<Instant>,
    packets: u32,
    decoded: u32,
    handed_on: u32,
    sent: u32,
    flushed: u32,
    malformed: u32,
    /// Pictures the decoder handed back without writing them ([`nv12_holds_no_picture`]).
    not_written: u32,
    before_keyframe: u32,
    decode: Duration,
    readback: Duration,
    readbacks: u32,
    waited: Duration,
    send: Duration,
    /// Pictures that went in slots of the shared region, not in their messages.
    in_slots: u32,
    /// Time spent before a packet waiting for the guest to give slots back.
    slot_wait: Duration,
    size: Option<(u32, u32)>,
    surface: Option<String>,
    /// Pictures that went to the guest after one with a later timestamp. A player that keeps
    /// only pictures later than the last it showed (Firefox) drops each of them, so a decoder
    /// that gives pictures in decode order rather than presentation order shows few pictures.
    out_of_order: u32,
    /// The timestamp of the last picture that went to the guest since the stream began or was
    /// last flushed or drained; kept across reports.
    last_presented: Option<i64>,
    /// Over the whole stream, kept across reports: the pictures handed on, and the largest.
    total_handed_on: u64,
    largest: Option<(u32, u32)>,
}

impl StreamStats {
    /// The pictures handed on to the guest since the stream began.
    pub fn total_handed_on(&self) -> u64 {
        self.total_handed_on
    }

    /// The largest picture the stream gave, by area.
    pub fn largest(&self) -> Option<(u32, u32)> {
        self.largest
    }

    fn begin(&mut self, now: Instant) {
        if self.started.is_none() {
            self.started = Some(now);
        }
    }

    /// A packet was decoded in `took` (the decoder's copies out of its surfaces included),
    /// giving `pictures` pictures.
    pub fn decoded(&mut self, now: Instant, took: Duration, pictures: u32) {
        self.begin(now);
        self.packets += 1;
        self.decoded += pictures;
        self.decode += took;
    }

    /// A drain gave `pictures` pictures the decoder held back: decoded, though no packet of
    /// their own came with them.
    pub fn drained(&mut self, now: Instant, pictures: u32) {
        self.begin(now);
        self.decoded += pictures;
    }

    /// What the decoder said of its own stages.
    pub fn decoder(&mut self, report: DecoderReport) {
        self.readback += report.readback;
        self.readbacks += report.readbacks;
        if report.surface.is_some() {
            self.surface = report.surface;
        }
    }

    /// A picture of `size` was handed on to go to the guest, after waiting `waited` for room
    /// among the pictures in flight (the guest not taking the ones before).
    pub fn handed_on(&mut self, now: Instant, size: (u32, u32), waited: Duration) {
        self.begin(now);
        self.handed_on += 1;
        self.waited += waited;
        self.went_out(size);
    }

    /// A picture of `size` went to the guest in a slot of the shared region: only its slot's
    /// number crossed the connection.
    pub fn in_slot(&mut self, now: Instant, size: (u32, u32)) {
        self.begin(now);
        self.in_slots += 1;
        self.went_out(size);
    }

    /// Over the whole stream: one more picture, of `size`.
    fn went_out(&mut self, size: (u32, u32)) {
        self.total_handed_on += 1;
        self.size = Some(size);
        let area = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
        if self
            .largest
            .is_none_or(|largest| area(size) > area(largest))
        {
            self.largest = Some(size);
        }
    }

    /// A picture with the guest's `timestamp_us` is going to the guest: counted as out of
    /// presentation order when it is earlier than the one before it.
    pub fn presented(&mut self, timestamp_us: i64) {
        if self.last_presented.is_some_and(|last| timestamp_us < last) {
            self.out_of_order += 1;
        }
        self.last_presented = Some(timestamp_us);
    }

    /// The stream starts over (a flush, the end of the stream): its next picture may be
    /// earlier than the last, as a seek back makes it.
    pub fn order_reset(&mut self) {
        self.last_presented = None;
    }

    /// Pictures that went out after one with a later timestamp, since the last report.
    pub fn out_of_order(&self) -> u32 {
        self.out_of_order
    }

    /// Before a packet, the host waited `took` for the guest to give slots back.
    pub fn waited_for_slots(&mut self, took: Duration) {
        self.slot_wait += took;
    }

    /// A picture's message reached the guest's socket in `took`.
    pub fn sent(&mut self, took: Duration) {
        self.sent += 1;
        self.send += took;
    }

    /// A picture was dropped: its packet was flushed, or it is not the size it says.
    pub fn dropped(&mut self, now: Instant, flushed: bool) {
        self.begin(now);
        if flushed {
            self.flushed += 1;
        } else {
            self.malformed += 1;
        }
    }

    /// A picture was dropped because the decoder never wrote it: its surface holds zeros, which
    /// show as solid green ([`nv12_holds_no_picture`]).
    pub fn not_written(&mut self, now: Instant) {
        self.begin(now);
        self.not_written += 1;
    }

    /// A packet was not decoded: it refers to pictures the decoder does not have, since it
    /// came after a flush, the stream's start or a failed packet and before a key frame (see
    /// [`crate::video_keyframe`]). Its picture would have been green.
    pub fn before_keyframe(&mut self, now: Instant) {
        self.begin(now);
        self.packets += 1;
        self.before_keyframe += 1;
    }

    /// The log line for the numbers so far, once [`STATS_INTERVAL`] has passed since they
    /// began, and a new count from then. `None` before then, and while nothing has happened.
    pub fn report(&mut self, now: Instant, codec: Codec) -> Option<String> {
        let started = self.started?;
        let span = now.checked_duration_since(started)?;
        if span < STATS_INTERVAL {
            return None;
        }
        let seconds = span.as_secs_f64();
        let average = |total: Duration, count: u32| {
            if count == 0 {
                0.0
            } else {
                total.as_secs_f64() * 1000.0 / f64::from(count)
            }
        };
        let size = self
            .size
            .map(|(w, h)| format!(" {w}x{h}"))
            .unwrap_or_default();
        let surface = self
            .surface
            .as_ref()
            .map(|s| format!("; surface {s}"))
            .unwrap_or_default();
        // The stages of a picture sent in its message, while any was: with every picture in
        // shared memory there is no per-picture send and no wait for room among those in flight.
        let copied = if self.handed_on > 0 || self.in_slots == 0 {
            format!(
                ", waiting for the guest to take a picture {:.2}, send {:.2}",
                average(self.waited, self.handed_on),
                average(self.send, self.sent),
            )
        } else {
            String::new()
        };
        let shared = if self.in_slots > 0 {
            format!(
                "; {} in shared memory ({:.1}/s), {} in messages, waiting for the guest to give \
                 slots back {:.2} ms a packet",
                self.in_slots,
                f64::from(self.in_slots) / seconds,
                self.handed_on,
                average(self.slot_wait, self.packets),
            )
        } else {
            String::new()
        };
        let order = if self.out_of_order > 0 {
            format!(
                "; {} went out after a later picture (out of presentation order)",
                self.out_of_order
            )
        } else {
            String::new()
        };
        let line = format!(
            "video: {}{size} over {seconds:.1} s: {} packets, {} pictures decoded ({:.1}/s), {} \
             handed on ({:.1}/s), {} dropped ({} flushed, {} malformed, {} before a key \
             frame, {} not written by the decoder){order}; average ms: decode {:.2} (copy out \
             of the GPU {:.2}){copied}{shared}{surface}",
            codec.name(),
            self.packets,
            self.decoded,
            f64::from(self.decoded) / seconds,
            self.handed_on + self.in_slots,
            f64::from(self.handed_on + self.in_slots) / seconds,
            self.flushed + self.malformed + self.before_keyframe + self.not_written,
            self.flushed,
            self.malformed,
            self.before_keyframe,
            self.not_written,
            average(self.decode, self.packets),
            average(self.readback, self.readbacks),
        );
        *self = StreamStats {
            started: Some(now),
            size: self.size,
            surface: self.surface.take(),
            total_handed_on: self.total_handed_on,
            largest: self.largest,
            last_presented: self.last_presented,
            ..StreamStats::default()
        };
        Some(line)
    }
}

/// Where the messages to the guest go: straight to the connection, or, when the connection
/// can send from a second handle, to a thread of their own through [`PICTURES_IN_FLIGHT`]
/// places, so the decoder goes on while the guest takes the pictures before. Every message
/// goes the same way, so they reach the guest in the order they were made.
struct Outgoing {
    /// Each message, and whether its send is counted among the pictures' (see
    /// [`StreamStats::sent`]).
    queue: Option<SyncSender<(Vec<u8>, bool)>>,
    thread: Option<thread::JoinHandle<()>>,
    failed: Arc<Mutex<Option<TransportError>>>,
    stats: Arc<Mutex<StreamStats>>,
}

impl Outgoing {
    fn start(connection: &dyn Connection, stats: Arc<Mutex<StreamStats>>) -> Outgoing {
        let failed = Arc::new(Mutex::new(None));
        let mut outgoing = Outgoing {
            queue: None,
            thread: None,
            failed: Arc::clone(&failed),
            stats: Arc::clone(&stats),
        };
        let Some(sender) = connection.try_clone_sender() else {
            return outgoing;
        };
        let (queue, waiting) = sync_channel::<(Vec<u8>, bool)>(PICTURES_IN_FLIGHT);
        let spawned = thread::Builder::new()
            .name("dsa-video-send".into())
            .spawn(move || Outgoing::run(sender, waiting, failed, stats));
        if let Ok(thread) = spawned {
            outgoing.queue = Some(queue);
            outgoing.thread = Some(thread);
        }
        outgoing
    }

    fn run(
        mut sender: Box<dyn FrameSender>,
        waiting: Receiver<(Vec<u8>, bool)>,
        failed: Arc<Mutex<Option<TransportError>>>,
        stats: Arc<Mutex<StreamStats>>,
    ) {
        for (frame, counted) in waiting {
            let started = Instant::now();
            if let Err(error) = sender.send(&frame) {
                *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
                return;
            }
            let took = started.elapsed();
            if counted {
                stats.lock().unwrap_or_else(|e| e.into_inner()).sent(took);
            }
        }
    }

    fn stats(&self) -> std::sync::MutexGuard<'_, StreamStats> {
        self.stats.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The error the sending thread stopped on, if it has.
    fn failure(&self) -> Option<TransportError> {
        self.failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sends `body`, after the messages before it; a message waits for room among those in
    /// flight. Returns how long it waited for that room.
    fn send(
        &mut self,
        connection: &mut dyn Connection,
        body: Body,
    ) -> Result<Duration, TransportError> {
        self.send_counted(connection, body, true)
    }

    /// As [`send`](Self::send), for a picture whose message carries only its slot: its send is
    /// not one of the pictures' sends the stream's numbers average.
    fn send_small(
        &mut self,
        connection: &mut dyn Connection,
        body: Body,
    ) -> Result<Duration, TransportError> {
        self.send_counted(connection, body, false)
    }

    fn send_counted(
        &mut self,
        connection: &mut dyn Connection,
        body: Body,
        counted: bool,
    ) -> Result<Duration, TransportError> {
        let frame = encode(&Envelope { body: Some(body) });
        let Some(queue) = &self.queue else {
            let started = Instant::now();
            connection.send(&frame)?;
            let took = started.elapsed();
            if counted {
                self.stats().sent(took);
            }
            return Ok(Duration::ZERO);
        };
        if let Some(error) = self.failure() {
            return Err(error);
        }
        let started = Instant::now();
        if queue.send((frame, counted)).is_err() {
            return Err(self.failure().unwrap_or(TransportError::Closed));
        }
        Ok(started.elapsed())
    }

    /// Ends the sending thread. The stream has ended (the guest closed it, or it failed), so
    /// what still waits has no one to go to: the connection is closed first, which also ends
    /// a send blocked on a guest that stopped reading.
    fn finish(&mut self, connection: &mut dyn Connection) {
        self.queue = None;
        if let Some(thread) = self.thread.take() {
            connection.close();
            let _ = thread.join();
        }
    }
}

/// Runs one connection on the video port to its end. `build` names this host in its Hello.
pub fn serve_connection(
    connection: Box<dyn Connection>,
    decoders: &dyn VideoDecoders,
    build: &str,
) -> VideoEnd {
    serve_connection_logged(connection, decoders, build, &|_: &str| {})
}

/// As [`serve_connection`], with `log` taking the stream's numbers every [`STATS_INTERVAL`]
/// while it plays (see [`StreamStats`]).
pub fn serve_connection_logged(
    connection: Box<dyn Connection>,
    decoders: &dyn VideoDecoders,
    build: &str,
    log: &dyn Fn(&str),
) -> VideoEnd {
    serve_connection_idle(connection, decoders, build, log, IDLE_AFTER)
}

/// As [`serve_connection_logged`], with the decoder released and dropped once no packet has
/// come for `idle_after` ([`IDLE_AFTER`] in the host), and opened again with the next packet
/// ([`crate::video_restore`]). When the stream ends its decoder is released
/// ([`VideoDecoder::release`]) and dropped, the platform hears it
/// ([`VideoDecoders::decoder_closed`]), and one line says what was let go.
pub fn serve_connection_idle(
    mut connection: Box<dyn Connection>,
    decoders: &dyn VideoDecoders,
    build: &str,
    log: &dyn Fn(&str),
    idle_after: Duration,
) -> VideoEnd {
    let local = local_hello(Role::Host, build);
    let accepted = host_accept_open(connection.as_mut(), &local, Role::GuestVideo, OPEN_TIMEOUT);
    if let Err(error) = accepted {
        return VideoEnd::Failed(format!("the handshake failed: {error}"));
    }
    let capabilities = decoders.capabilities();
    let offered = VideoCapabilities {
        codecs: capabilities
            .iter()
            .map(|support| VideoCodecSupport {
                codec: support.codec.to_control() as i32,
                max_width: support.max_width,
                max_height: support.max_height,
            })
            .collect(),
    };
    if let Err(error) = send(connection.as_mut(), Body::VideoCapabilities(offered)) {
        return VideoEnd::Failed(format!("the capabilities did not go out: {error}"));
    }

    let open = match connection.recv(Some(OPEN_TIMEOUT)) {
        Ok(frame) => match decode(&frame).ok().and_then(|e| e.body) {
            Some(Body::VideoDecoderOpen(open)) => open,
            // The HAL asks for the capabilities only, then closes.
            _ => return VideoEnd::Failed("the guest did not ask for a decoder".into()),
        },
        Err(TransportError::Closed) => return VideoEnd::Closed,
        Err(error) => return VideoEnd::Failed(format!("no decoder was asked for: {error}")),
    };
    let refuse = |connection: &mut dyn Connection, why: String| {
        let _ = send(
            connection,
            Body::VideoDecoderOpened(VideoDecoderOpened {
                ok: false,
                error: why.clone(),
                shared_pictures: false,
            }),
        );
        connection.close();
        VideoEnd::Failed(why)
    };
    let Some(codec) = Codec::from_control(open.codec) else {
        let why = format!("unknown video format {}", open.codec);
        return refuse(connection.as_mut(), why);
    };
    let Some(support) = capabilities.iter().find(|s| s.codec == codec) else {
        return refuse(
            connection.as_mut(),
            format!("this computer has no hardware decoder for {}", codec.name()),
        );
    };
    if open.width > support.max_width || open.height > support.max_height {
        return refuse(
            connection.as_mut(),
            format!(
                "{} video of {}x{} is larger than this computer's decoder takes ({}x{})",
                codec.name(),
                open.width,
                open.height,
                support.max_width,
                support.max_height
            ),
        );
    }
    let mut decoder = match decoders.open(codec, open.width, open.height) {
        Ok(decoder) => decoder,
        Err(why) => return refuse(connection.as_mut(), why),
    };
    let slots = match shared_slots(decoders, open.picture_region_id) {
        Ok(slots) => {
            log_copy_reason(log, None);
            let slots = Arc::new(slots.stream());
            decoder.use_slots(Arc::clone(&slots));
            Some(slots)
        }
        Err(why) => {
            log_copy_reason(log, Some(&why));
            None
        }
    };
    if let Err(error) = send(
        connection.as_mut(),
        Body::VideoDecoderOpened(VideoDecoderOpened {
            ok: true,
            error: String::new(),
            shared_pictures: slots.is_some(),
        }),
    ) {
        return VideoEnd::Failed(format!("the answer did not go out: {error}"));
    }

    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let mut outgoing = Outgoing::start(connection.as_ref(), Arc::clone(&stats));
    let reopen = Reopen {
        decoders,
        codec,
        width: open.width,
        height: open.height,
        slots: slots.as_ref(),
    };
    let mut decoder = Some(decoder);
    let end = run_stream(
        connection.as_mut(),
        &mut decoder,
        &reopen,
        &mut outgoing,
        log,
        idle_after,
    );
    outgoing.finish(connection.as_mut());
    // Everything the stream held goes now: the pictures that waited with the connection, then
    // the decoder's own buffers, then the stream's slots, which all come back (the decoder
    // holds them too), then what its platform kept for it. A decoder released while the
    // stream was idle went then, and its platform heard it then.
    drop(outgoing);
    let freed = match decoder.take() {
        Some(mut decoder) => {
            let freed = decoder.release();
            drop(decoder);
            drop(slots);
            decoders.decoder_closed();
            freed
        }
        None => {
            drop(slots);
            Some("its decoder had already gone while the stream was idle".to_string())
        }
    };
    let (largest, pictures) = {
        let stats = stats.lock().unwrap_or_else(|e| e.into_inner());
        (stats.largest(), stats.total_handed_on())
    };
    log(&stream_end_line(
        codec,
        largest,
        pictures,
        &end,
        freed.as_deref(),
    ));
    end
}

/// The region a guest that maps the one with id `guest_id` (0 for none) shares with this
/// host, or why it shares none.
fn shared_slots(decoders: &dyn VideoDecoders, guest_id: u64) -> Result<Arc<PictureSlots>, String> {
    if guest_id == 0 {
        return Err(
            "the guest maps no shared picture region (its kernel has none, or has not been \
             told where it is)"
                .into(),
        );
    }
    let slots = decoders.picture_slots()?;
    if slots.id() != guest_id {
        return Err(format!(
            "the guest maps another shared picture region (id {guest_id:x}, this host's is {:x})",
            slots.id()
        ));
    }
    Ok(slots)
}

/// Before a packet is decoded, waits up to [`SLOT_WAIT`] for the guest to give slots back
/// while the stream holds so many that its next pictures would find none. Every other message
/// that comes meanwhile waits in `backlog`, in order.
fn wait_for_slots(
    connection: &mut dyn Connection,
    slots: &StreamSlots,
    backlog: &mut VecDeque<Vec<u8>>,
) -> Result<Duration, TransportError> {
    let started = Instant::now();
    let deadline = started + SLOT_WAIT;
    while slots.held() + FREE_SLOTS_BEFORE_A_PACKET > SLOTS_PER_STREAM {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match connection.recv(Some(deadline - now)) {
            Ok(frame) => match decode(&frame).ok().and_then(|e| e.body) {
                Some(Body::VideoSlotReturned(returned)) => {
                    slots.give_back(returned.slot);
                }
                _ => backlog.push_back(frame),
            },
            Err(TransportError::Timeout) => break,
            Err(error) => return Err(error),
        }
    }
    Ok(started.elapsed())
}

/// How long a packet waits for the guest to give slots back before it is decoded anyway; its
/// pictures then go in their messages if no slot is free.
pub const SLOT_WAIT: Duration = Duration::from_millis(200);

/// The slots a stream keeps free before it decodes a packet: a packet gives one picture, and
/// sometimes two (a decoder that held one back).
const FREE_SLOTS_BEFORE_A_PACKET: usize = 2;

/// What a stream needs to open its decoder again after it was released while idle.
struct Reopen<'a> {
    decoders: &'a dyn VideoDecoders,
    codec: Codec,
    width: u32,
    height: u32,
    slots: Option<&'a Arc<StreamSlots>>,
}

/// What a stream keeps of its decoder's state, beside the decoder.
struct StreamState {
    pending: Pending,
    gate: KeyframeGate,
    restore: Restore,
}

/// Gives the stream's decoder up after no packet came for `idle_after`: when the packets kept
/// cannot make a new decoder stand where this one does, the pictures it still holds go to the
/// guest first (a drain), and the stream decodes again from its next key frame. Then the
/// decoder lets go of everything ([`VideoDecoder::release`]), is dropped, and the platform hears
/// it. One line says what went and how the stream goes on.
fn release_idle(
    connection: &mut dyn Connection,
    mut decoder: Box<dyn VideoDecoder>,
    reopen: &Reopen,
    state: &mut StreamState,
    outgoing: &mut Outgoing,
    log: &dyn Fn(&str),
    idle_after: Duration,
) -> Result<(), TransportError> {
    let slots = reopen.slots.map(Arc::as_ref);
    let restorable = state.restore.can_restore();
    let mut result = Ok(());
    if !restorable {
        // A new decoder could not make these pictures again: they go now.
        match decoder.drain() {
            Ok(pictures) => {
                outgoing
                    .stats()
                    .drained(Instant::now(), pictures.len() as u32);
                result = send_pictures(connection, outgoing, &mut state.pending, slots, pictures);
            }
            Err(why) => log(&format!(
                "video: the idle {} stream's decoder did not give up the pictures it held: {why}",
                reopen.codec.name()
            )),
        }
        state.pending.clear();
        state.gate.rearm();
        state.restore.lost();
    }
    let freed = decoder.release();
    drop(decoder);
    reopen.decoders.decoder_closed();
    let freed = freed.map(|f| format!(" ({f})")).unwrap_or_default();
    let next = if restorable {
        format!(
            "the next packet opens it again where it stood, from the {} packets ({:.1} KiB) kept \
             since the last key frame",
            state.restore.kept_packets(),
            state.restore.held_bytes() as f64 / 1024.0
        )
    } else {
        "the next packet opens it again, and it decodes from the next key frame".to_string()
    };
    log(&format!(
        "video: the {} stream has had no packet for {idle_after:?}; released its decoder{freed}; \
         {next}",
        reopen.codec.name(),
    ));
    result
}

/// Opens the stream's decoder again after it was released while idle, and gives it the packets
/// kept since the last key frame, so it stands where the old one stood. Their pictures went to
/// the guest before and are not sent again; one the old decoder still held back goes now. When
/// the packets cannot restore it (none were kept, or the new decoder failed on one), the stream
/// decodes from its next key frame. An error says why no decoder opened.
fn reopen_decoder(
    connection: &mut dyn Connection,
    reopen: &Reopen,
    state: &mut StreamState,
    outgoing: &mut Outgoing,
    log: &dyn Fn(&str),
) -> Result<Result<Box<dyn VideoDecoder>, String>, TransportError> {
    let started = Instant::now();
    let name = reopen.codec.name();
    let mut decoder = match reopen
        .decoders
        .open(reopen.codec, reopen.width, reopen.height)
    {
        Ok(decoder) => decoder,
        Err(why) => {
            // Nothing the stream kept is of use to a decoder opened later.
            state.gate.rearm();
            state.restore.lost();
            log(&format!(
                "video: the {name} stream's decoder did not open again: {why}"
            ));
            return Ok(Err(why));
        }
    };
    let slots = reopen.slots.map(Arc::as_ref);
    if let Some(slots) = reopen.slots {
        decoder.use_slots(Arc::clone(slots));
    }
    if !state.restore.can_restore() {
        // The gate has waited for a key frame since the decoder was released, or since what
        // was kept was lost. The new decoder is given the parameter sets that key frame needs,
        // which the guest sent only once.
        for packet in state.restore.config_packets() {
            if let Err(why) = decoder.decode(packet) {
                log(&format!(
                    "video: the {name} stream's decoder opened again did not take its codec \
                     configuration: {why}"
                ));
                break;
            }
        }
        let _ = decoder.take_report();
        log(&format!(
            "video: the {name} stream has a packet again; opened its decoder again in {:.1} ms, \
             decoding from the next key frame",
            started.elapsed().as_secs_f64() * 1000.0
        ));
        return Ok(Ok(decoder));
    }
    let packets = state.restore.packets();
    let count = packets.len();
    let mut failed = None;
    for packet in packets {
        match decoder.decode(packet) {
            Ok(pictures) => {
                let (waited, shown): (Vec<Picture>, Vec<Picture>) = pictures
                    .into_iter()
                    .partition(|picture| state.pending.waits_for(picture.id));
                // The guest has these already.
                for picture in shown {
                    if let (Some(slot), Some(slots)) = (picture.slot, slots) {
                        slots.give_back(slot.number);
                    }
                }
                send_pictures(connection, outgoing, &mut state.pending, slots, waited)?;
            }
            Err(why) => {
                failed = Some(why);
                break;
            }
        }
    }
    // What the decoder did to restore the stream is not the stream's own.
    let _ = decoder.take_report();
    let took = started.elapsed().as_secs_f64() * 1000.0;
    match failed {
        None => log(&format!(
            "video: the {name} stream has a packet again; opened its decoder again where it \
             stood, from {count} packets kept since the last key frame, in {took:.1} ms"
        )),
        Some(why) => {
            // The decoder holds nothing it can be trusted with: it starts again from a key
            // frame, and the pictures the old one held are not coming.
            decoder.flush();
            state.pending.clear();
            state.gate.rearm();
            state.restore.lost();
            log(&format!(
                "video: the {name} stream has a packet again; its decoder opened again in \
                 {took:.1} ms but failed on a packet kept to restore it ({why}), so it decodes \
                 from the next key frame"
            ));
        }
    }
    Ok(Ok(decoder))
}

/// Packets in and pictures out, until the guest closes the connection or it fails. `decoder`
/// is `None` while the stream is idle and its decoder released.
fn run_stream(
    connection: &mut dyn Connection,
    decoder: &mut Option<Box<dyn VideoDecoder>>,
    reopen: &Reopen,
    outgoing: &mut Outgoing,
    log: &dyn Fn(&str),
    idle_after: Duration,
) -> VideoEnd {
    let codec = reopen.codec;
    let slots = reopen.slots.map(Arc::as_ref);
    let mut state = StreamState {
        pending: Pending::default(),
        gate: KeyframeGate::new(codec),
        restore: Restore::new(),
    };
    // Messages that came while the stream waited for slots, to be taken in order.
    let mut backlog: VecDeque<Vec<u8>> = VecDeque::new();
    // The stream went idle, and nothing has come since.
    let mut idle = false;
    loop {
        let received = match backlog.pop_front() {
            Some(frame) => Ok(frame),
            None => connection.recv((!idle).then_some(idle_after)),
        };
        let frame = match received {
            Ok(frame) => {
                idle = false;
                frame
            }
            Err(TransportError::Timeout) if !idle => {
                idle = true;
                if let Some(held) = decoder.take() {
                    let released = release_idle(
                        connection, held, reopen, &mut state, outgoing, log, idle_after,
                    );
                    if let Err(error) = released {
                        return VideoEnd::Failed(format!(
                            "a message to the guest did not go out: {error}"
                        ));
                    }
                }
                continue;
            }
            Err(TransportError::Closed) => return VideoEnd::Closed,
            Err(error) => return VideoEnd::Failed(format!("the connection failed: {error}")),
        };
        if let Some(error) = outgoing.failure() {
            return VideoEnd::Failed(format!("a message to the guest did not go out: {error}"));
        }
        let sent = match decode(&frame).ok().and_then(|e| e.body) {
            Some(Body::VideoSlotReturned(returned)) => {
                if let Some(slots) = slots {
                    slots.give_back(returned.slot);
                }
                Ok(())
            }
            Some(Body::VideoPacket(packet)) => {
                if packet.data.len() > MAX_PACKET_BYTES {
                    return VideoEnd::Failed(format!(
                        "a packet of {} bytes is larger than {MAX_PACKET_BYTES}",
                        packet.data.len()
                    ));
                }
                if let Some(slots) = slots.filter(|_| !packet.data.is_empty()) {
                    match wait_for_slots(connection, slots, &mut backlog) {
                        Ok(waited) => outgoing.stats().waited_for_slots(waited),
                        Err(TransportError::Closed) => return VideoEnd::Closed,
                        Err(error) => {
                            return VideoEnd::Failed(format!("the connection failed: {error}"))
                        }
                    }
                }
                let mut result = Ok(());
                let gate = &mut state.gate;
                let mut admit = if packet.data.is_empty() {
                    Admit::Decode
                } else if packet.codec_config {
                    gate.configuration(&packet.data);
                    Admit::Decode
                } else {
                    gate.admit(&packet.data)
                };
                // A decoder released while the stream was idle opens again for a packet it is
                // to decode, or for the end of a stream whose held pictures it can make again.
                let wanted = if packet.data.is_empty() {
                    packet.end_of_stream && state.restore.can_restore()
                } else {
                    admit != Admit::Skip
                };
                if decoder.is_none() && wanted {
                    match reopen_decoder(connection, reopen, &mut state, outgoing, log) {
                        Ok(Ok(opened)) => *decoder = Some(opened),
                        Ok(Err(why)) => {
                            // This packet is not decoded; the next one tries again.
                            let error = VideoError {
                                error: format!(
                                    "the {} decoder did not open again: {why}",
                                    codec.name()
                                ),
                            };
                            let mut sent = outgoing.send(connection, Body::VideoError(error));
                            if sent.is_ok() && packet.end_of_stream {
                                // The end of the stream still reaches the guest.
                                state.pending.clear();
                                let end = VideoFrame {
                                    frame_index: packet.frame_index,
                                    timestamp_us: packet.timestamp_us,
                                    end_of_stream: true,
                                    ..VideoFrame::default()
                                };
                                sent = outgoing.send(connection, Body::VideoFrame(end));
                            }
                            if let Err(error) = sent {
                                return VideoEnd::Failed(format!(
                                    "a message to the guest did not go out: {error}"
                                ));
                            }
                            continue;
                        }
                        Err(error) => {
                            return VideoEnd::Failed(format!(
                                "a message to the guest did not go out: {error}"
                            ))
                        }
                    }
                    // A decoder that could not be restored waits for a key frame, this packet
                    // included.
                    if state.gate.waiting() && !packet.codec_config && !packet.data.is_empty() {
                        admit = state.gate.admit(&packet.data);
                    }
                }
                let access = state.gate.last_access();
                let StreamState {
                    pending,
                    gate,
                    restore,
                } = &mut state;
                if admit == Admit::GaveUp {
                    log(&format!(
                        "video: {} stream: no key frame came in {MAX_SKIPPED} packets; decoding \
                         on without one",
                        codec.name()
                    ));
                }
                if admit == Admit::Skip {
                    // The decoder waits for a key frame: nothing it holds can be restored.
                    restore.lost();
                    // The packet's work in the guest ends with no picture, rather than waiting
                    // for one that never comes.
                    outgoing.stats().before_keyframe(Instant::now());
                    let none = VideoFrame {
                        frame_index: packet.frame_index,
                        timestamp_us: packet.timestamp_us,
                        ..VideoFrame::default()
                    };
                    result = outgoing.send(connection, Body::VideoFrame(none)).map(drop);
                } else if let (false, Some(active)) = (packet.data.is_empty(), decoder.as_mut()) {
                    let id = pending.add(packet.frame_index, packet.timestamp_us);
                    let given = Packet {
                        id,
                        data: packet.data,
                        codec_config: packet.codec_config,
                        timestamp_us: packet.timestamp_us,
                    };
                    // Kept, so a decoder opened again after an idle spell stands where this one
                    // will.
                    if given.codec_config {
                        restore.configuration(&given);
                    } else {
                        // Parameter sets an app sends only inside its first key frame
                        // (Firefox) are kept as configuration too, or a decoder opened again
                        // after an idle spell could never decode the stream's next key frame.
                        if let Some(sets) = inline_parameter_sets(codec, &given.data) {
                            restore.inline_configuration(
                                Packet {
                                    id: given.id,
                                    data: sets.data,
                                    codec_config: true,
                                    timestamp_us: given.timestamp_us,
                                },
                                sets.complete,
                            );
                        }
                        restore.decoded(&given, access);
                    }
                    let started = Instant::now();
                    let decoded = active.decode(given);
                    let took = started.elapsed();
                    {
                        let mut stats = outgoing.stats();
                        let count = decoded.as_ref().map_or(0, |p| p.len() as u32);
                        stats.decoded(Instant::now(), took, count);
                        stats.decoder(active.take_report());
                    }
                    result = match decoded {
                        Ok(pictures) => {
                            send_pictures(connection, outgoing, pending, slots, pictures)
                        }
                        Err(why) => {
                            // What the decoder failed on may be a picture the next ones refer
                            // to: they would decode into garbage.
                            gate.rearm();
                            restore.lost();
                            outgoing
                                .send(connection, Body::VideoError(VideoError { error: why }))
                                .map(drop)
                        }
                    };
                }
                if result.is_ok() && packet.end_of_stream {
                    // A drained decoder starts again from a key frame.
                    gate.rearm();
                    restore.lost();
                    // A decoder released while idle held nothing it could not make again, or
                    // it was opened again above.
                    if let Some(active) = decoder.as_mut() {
                        result = match active.drain() {
                            Ok(pictures) => {
                                outgoing
                                    .stats()
                                    .drained(Instant::now(), pictures.len() as u32);
                                send_pictures(connection, outgoing, pending, slots, pictures)
                            }
                            Err(why) => outgoing
                                .send(connection, Body::VideoError(VideoError { error: why }))
                                .map(drop),
                        };
                        outgoing.stats().decoder(active.take_report());
                    }
                }
                if result.is_ok() && packet.end_of_stream {
                    pending.clear();
                    outgoing.stats().order_reset();
                    let end = VideoFrame {
                        frame_index: packet.frame_index,
                        timestamp_us: packet.timestamp_us,
                        end_of_stream: true,
                        ..VideoFrame::default()
                    };
                    result = outgoing.send(connection, Body::VideoFrame(end)).map(drop);
                }
                result
            }
            Some(Body::VideoFlush(_)) => {
                // A decoder released while idle holds nothing to flush; it opens again for the
                // next packet it decodes.
                if let Some(active) = decoder.as_mut() {
                    active.flush();
                }
                state.pending.clear();
                state.gate.rearm();
                state.restore.lost();
                outgoing.stats().order_reset();
                outgoing
                    .send(connection, Body::VideoFlushed(VideoFlushed {}))
                    .map(drop)
            }
            _ => {
                let why = "the guest sent a message the video port does not take";
                return VideoEnd::Failed(why.into());
            }
        };
        if let Err(error) = sent {
            return VideoEnd::Failed(format!("a message to the guest did not go out: {error}"));
        }
        if let Some(line) = outgoing.stats().report(Instant::now(), codec) {
            log(&line);
        }
    }
}

/// Accepts connections on `listener` until `stop` is set, and runs each on a thread of its
/// own, at most [`MAX_DECODERS`] at once. `log` takes a line for each connection that ends on
/// an error. A listener that fails sleeps until it can accept again
/// ([`accept_wait::accept_until_stopped`]): for the guest's VM, until the VM changes; otherwise
/// until one of its decoders ends. Each time the last running connection ends, its decoder
/// already closed, `decoders` hears it ([`VideoDecoders::all_closed`]).
pub fn serve(
    mut listener: Box<dyn Listener>,
    decoders: Arc<dyn VideoDecoders>,
    build: String,
    stop: Stop,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) {
    let running = Arc::new(AtomicUsize::new(0));
    let ended = accept_wait::accept_until_stopped(
        &mut *listener,
        &stop,
        |error| {
            log(&format!(
                "video: the video port took no connection: {error}"
            ))
        },
        |mut connection, hold| {
            if running.load(Ordering::SeqCst) >= MAX_DECODERS {
                log(&format!(
                    "video: refused a decoder; {MAX_DECODERS} are already running"
                ));
                connection.close();
                return;
            }
            running.fetch_add(1, Ordering::SeqCst);
            let (decoders, build, counter, log) = (
                Arc::clone(&decoders),
                build.clone(),
                Arc::clone(&running),
                Arc::clone(&log),
            );
            let spawned = thread::Builder::new()
                .name("dsa-video".into())
                .spawn(move || {
                    let _hold = hold;
                    let end = serve_connection_logged(
                        connection,
                        decoders.as_ref(),
                        &build,
                        &|line: &str| log(line),
                    );
                    if let VideoEnd::Failed(why) = end {
                        log(&format!("video: a decoder ended: {why}"));
                    }
                    // The connection's decoder was dropped when serve_connection returned.
                    if counter.fetch_sub(1, Ordering::SeqCst) == 1 {
                        decoders.all_closed();
                    }
                });
            if spawned.is_err() {
                running.fetch_sub(1, Ordering::SeqCst);
            }
        },
    );
    if let Err(error) = ended {
        log(&format!(
            "video: the video port takes no more connections: no decoder is open whose end \
             could give back what it lacks ({error})"
        ));
    }
}
