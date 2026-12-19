// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use crate::caps;
use gst::glib;
use gst::prelude::*;
use gst_video::prelude::*;
use gst_video::subclass::prelude::*;
use gst_video::video_codec_state::Readable;
use gst_video::{VideoCodecFrame, VideoCodecState, VideoFormat};
use splot_decode::{
    DataProps, DecodeError, Decoder, DecoderSettings, EmbeddedLayerId, EmbeddedLayerSelection,
    ExtendedLayerId, ExtendedLayerSelection, FrameDelay, Picture, PictureSamples, SendStatus,
    ThreadCount,
};
use splot_recon::{BitDepth, PixelFormat, PlaneId};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
    gst::DebugCategory::new(
        "splotdec",
        gst::DebugColorFlags::empty(),
        Some("Splot AV2 decoder"),
    )
});

/// A unit that is this much older than the units in work gets no picture anymore. If its picture
/// comes after all, the decoder shows it with the timestamp of the unit.
const MAX_HELD_UNITS: u32 = 64;

#[derive(Debug, Clone, Copy)]
struct Settings {
    threads: u32,
    frame_delay: u32,
    extended_layer: i32,
    embedded_layer: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            threads: 0,
            frame_delay: 0,
            extended_layer: -1,
            embedded_layer: -1,
        }
    }
}

struct Shown {
    layer: (ExtendedLayerId, EmbeddedLayerId),
    unit: u32,
    /// The latest segment of a picture of this layer.
    segment: u32,
    /// The time is a timestamp of the unit or the start of the segment. A later unit with the same
    /// timestamp then repeats it.
    has_pts: bool,
    /// The latest timestamp from upstream that a picture used.
    pts: gst::ClockTime,
    time: gst::ClockTime,
    duration: Option<gst::ClockTime>,
}

struct State {
    decoder: Decoder,
    /// Sets `record`.
    probe: Option<gst::PadProbeId>,
    /// The number of temporal units that the decoder works on at the same time.
    frame_delay: u32,
    /// The latest timestamp at the sink pad. Only the first unit of a container record has the
    /// timestamp of the record.
    record: Option<gst::ClockTime>,
    /// The latest unit.
    newest: Option<u32>,
    /// The latest picture of each layer.
    shown: Vec<Shown>,
    /// The number of segments after the first one.
    segment: u32,
    /// The output segment at the last GAP event.
    gap_segment: Option<u32>,
    input: VideoCodecState<'static, Readable>,
    /// The format of the previous picture.
    output: Option<Output>,
    latency: gst::ClockTime,
    /// The decoder had an error and showed no picture after it.
    has_failed: bool,
    /// The unit that failed had no frame, so the next unit asks for a keyframe.
    is_sync_due: bool,
    /// The unit and the time of the recently shown units, and whether their pictures have it.
    units: Vec<(u32, gst::ClockTime, bool)>,
    /// The segment and the time of the latest picture that went to `finish_frame`.
    finished: Option<(u32, gst::ClockTime)>,
    /// The latest segment that has a picture with a time, and the highest of its times.
    highest: Option<(u32, gst::ClockTime)>,
}

/// The properties of a picture that need a negotiation when they change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Output {
    format: VideoFormat,
    width: usize,
    height: usize,
    colorimetry: Option<gst_video::VideoColorimetry>,
    chroma_site: Option<gst_video::VideoChromaSite>,
    aspect_ratio: Option<gst::Fraction>,
    frame_rate: Option<gst::Fraction>,
}

#[derive(Default)]
pub struct SplotDec {
    settings: Mutex<Settings>,
    state: Mutex<Option<State>>,
    output: Mutex<OutputPool>,
}

/// The base class waits without an end while other elements hold all buffers of the pool.
#[derive(Default)]
struct OutputPool {
    pool: Option<gst::BufferPool>,
    /// A flush ends this wait.
    is_flushing: bool,
    /// A stop ends this wait, also when a flush ends during the stop.
    is_stopping: bool,
}

#[glib::object_subclass]
impl ObjectSubclass for SplotDec {
    const NAME: &'static str = "GstSplotDec";
    type Type = super::SplotDec;
    type ParentType = gst_video::VideoDecoder;
}

impl ObjectImpl for SplotDec {
    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
            let defaults = Settings::default();
            vec![
                glib::ParamSpecUInt::builder("threads")
                    .nick("Threads")
                    .blurb("Number of decoder threads (0 = one for each logical CPU)")
                    .maximum(1024)
                    .default_value(defaults.threads)
                    .mutable_ready()
                    .build(),
                glib::ParamSpecUInt::builder("frame-delay")
                    .nick("Frame delay")
                    .blurb(
                        "Number of temporal units that the decoder works on at the same time. \
                         A larger value increases the throughput, and each unit adds the duration \
                         of one picture to the latency (0 = 1 for a live source, else the number \
                         of threads)",
                    )
                    .maximum(1024)
                    .default_value(defaults.frame_delay)
                    .mutable_ready()
                    .build(),
                glib::ParamSpecInt::builder("extended-layer")
                    .nick("Extended layer")
                    .blurb("Only decode this extended layer (-1 = all)")
                    .minimum(-1)
                    .maximum(30)
                    .default_value(defaults.extended_layer)
                    .mutable_ready()
                    .build(),
                glib::ParamSpecInt::builder("embedded-layer")
                    .nick("Embedded layer")
                    .blurb("Only show the pictures of this embedded layer (-1 = all)")
                    .minimum(-1)
                    .maximum(7)
                    .default_value(defaults.embedded_layer)
                    .mutable_ready()
                    .build(),
            ]
        });
        &PROPERTIES
    }

    fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
        let mut settings = self.settings();
        match pspec.name() {
            "threads" => assign(&mut settings.threads, value),
            "frame-delay" => assign(&mut settings.frame_delay, value),
            "extended-layer" => assign(&mut settings.extended_layer, value),
            "embedded-layer" => assign(&mut settings.embedded_layer, value),
            _ => {}
        }
    }

    fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        let settings = *self.settings();
        match pspec.name() {
            "threads" => settings.threads.to_value(),
            "frame-delay" => settings.frame_delay.to_value(),
            "extended-layer" => settings.extended_layer.to_value(),
            _ => settings.embedded_layer.to_value(),
        }
    }

    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        obj.set_packetized(true);
        obj.set_needs_format(true);
    }
}

fn assign<'v, T: glib::value::FromValue<'v>>(target: &mut T, value: &'v glib::Value) {
    if let Ok(value) = value.get() {
        *target = value;
    }
}

impl GstObjectImpl for SplotDec {}

impl ElementImpl for SplotDec {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Splot AV2 decoder",
                "Codec/Decoder/Video",
                "Decodes AV2 video",
                "Bartosz Tomczyk <bartekplus@gmail.com>",
            )
        });
        Some(&METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            let src = gst_video::VideoCapsBuilder::new()
                .format_list(caps::RAW_FORMATS)
                .build();
            [
                ("sink", gst::PadDirection::Sink, caps::units().build()),
                ("src", gst::PadDirection::Src, src),
            ]
            .into_iter()
            .filter_map(|(name, direction, caps)| {
                gst::PadTemplate::new(name, direction, gst::PadPresence::Always, &caps).ok()
            })
            .collect()
        });
        &TEMPLATES
    }

    fn change_state(
        &self,
        transition: gst::StateChange,
    ) -> Result<gst::StateChangeSuccess, gst::StateChangeError> {
        if transition == gst::StateChange::PausedToReady {
            self.set_pool_flushing(|output| output.is_stopping = true);
        }
        self.parent_change_state(transition)
    }
}

impl VideoDecoderImpl for SplotDec {
    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        let state = self.state().take();
        if let Some(probe) = state.and_then(|state| state.probe) {
            self.obj().sink_pad().remove_probe(probe);
        }
        *self.output() = OutputPool::default();
        Ok(())
    }

    fn decide_allocation(
        &self,
        query: &mut gst::query::Allocation,
    ) -> Result<(), gst::LoggableError> {
        self.parent_decide_allocation(query)?;
        let pool = query.allocation_pools().next().and_then(|pool| pool.0);
        // The base class does this later, but only an active pool accepts the state of a flush.
        if let Some(pool) = &pool {
            pool.set_active(true)?;
        }
        let mut output = self.output();
        if let Some(previous) = std::mem::replace(&mut output.pool, pool) {
            previous.set_flushing(false);
        }
        if let Some(pool) = &output.pool {
            pool.set_flushing(output.is_flushing || output.is_stopping);
        }
        Ok(())
    }

    /// The stream describes itself, so new caps do not interrupt a running decoder.
    fn set_format(
        &self,
        input: &VideoCodecState<'static, Readable>,
    ) -> Result<(), gst::LoggableError> {
        if self.state().is_some() {
            // The pictures in work have the properties of the previous caps.
            if let Err(error) = self.drain() {
                gst::debug!(CAT, imp = self, "Cannot show all pictures in work: {error}");
            }
            if let Some(state) = self.state().as_mut() {
                state.input = input.clone();
                state.output = None;
            }
            return Ok(());
        }
        let settings = *self.settings();
        let threads = ThreadCount::from_count_or_auto(settings.threads as usize);
        let frame_delay = match settings.frame_delay {
            0 if self.is_live() => 1,
            frame_delay => frame_delay,
        };
        let frame_delay = FrameDelay::from_count_or_auto(frame_delay as usize);
        let mut decoder_settings = DecoderSettings::default()
            .with_threads(threads)
            .with_frame_delay(frame_delay);
        if let Ok(layer) = u8::try_from(settings.extended_layer) {
            decoder_settings = decoder_settings.with_extended_layer_selection(
                ExtendedLayerSelection::Target(ExtendedLayerId::from_bits(layer)),
            );
        }
        if let Ok(layer) = u8::try_from(settings.embedded_layer) {
            decoder_settings = decoder_settings.with_embedded_layer_selection(
                EmbeddedLayerSelection::Target(EmbeddedLayerId::from_bits(layer)),
            );
        }
        let decoder = Decoder::new(decoder_settings)
            .map_err(|error| gst::loggable_error!(CAT, "Cannot open the decoder: {error}"))?;
        let frame_delay = frame_delay.resolve(threads.resolve()).get();
        gst::info!(CAT, imp = self, "{settings:?}, frame delay {frame_delay}");
        // The base class keeps the latency of the previous start.
        self.obj()
            .set_latency(gst::ClockTime::ZERO, gst::ClockTime::ZERO);
        let probe = self.read_timestamps();
        *self.state() = Some(State {
            decoder,
            probe,
            frame_delay: u32::try_from(frame_delay).unwrap_or(u32::MAX),
            record: None,
            newest: None,
            shown: Vec::new(),
            segment: 0,
            gap_segment: None,
            input: input.clone(),
            output: None,
            latency: gst::ClockTime::ZERO,
            has_failed: false,
            is_sync_due: false,
            units: Vec::new(),
            finished: None,
            highest: None,
        });
        Ok(())
    }

    fn handle_frame(&self, frame: VideoCodecFrame) -> Result<gst::FlowSuccess, gst::FlowError> {
        let obj = self.obj();
        let is_sync_due =
            (self.state().as_mut()).is_some_and(|state| std::mem::take(&mut state.is_sync_due));
        if is_sync_due {
            use gst_video::VideoDecoderRequestSyncPointFlags as Request;
            // The base class discards the next units up to a random access point, as it does
            // after a request with the frame of the failed unit.
            if frame
                .flags()
                .contains(gst_video::VideoCodecFrameFlags::SYNC_POINT)
            {
                obj.request_sync_point(&frame, Request::empty());
            } else {
                obj.request_sync_point(&frame, Request::DISCARD_INPUT);
                obj.release_frame(frame);
                return Ok(gst::FlowSuccess::Ok);
            }
        }
        let number = frame.system_frame_number();
        let pts = frame.pts().or(frame.dts());
        let has_pts = pts.is_some();
        let pts = pts.or_else(|| self.state().as_ref()?.record);
        let input = obj.input_segment();
        let start = || input.downcast_ref::<gst::ClockTime>()?.start();
        let segment = self.state().as_ref().map_or(0, |state| state.segment);
        let flags = u64::from(has_pts) | u64::from(pts.is_none()) << 1;
        let props = DataProps::default()
            .with_user_data(u64::from(segment) << 34 | u64::from(number) << 2 | flags)
            .with_pts(to_props(pts.or_else(start)))
            .with_duration(to_props(frame.duration()));
        let input = frame.input_buffer_owned().ok_or(gst::FlowError::Error)?;
        drop(frame);
        let data = input.map_readable().map_err(|_| gst::FlowError::Error)?;

        // After a failed push the decoder still needs the unit as a reference.
        let mut flow = Ok(gst::FlowSuccess::Ok);
        let mut is_sent = false;
        loop {
            let result = {
                let mut state = self.state();
                let state = state.as_mut().ok_or(gst::FlowError::NotNegotiated)?;
                state.newest = Some(number);
                // A later probe can change the timestamp.
                state.record = pts;
                state.advance(&data, props, &mut is_sent)
            };
            match result {
                Ok(Some(picture)) => flow = flow.and(self.show(&picture)),
                Ok(None) if is_sent => break,
                // The decoder has room for the unit now.
                Ok(None) => {}
                Err(error) => return flow.and(self.recover(&error)),
            }
        }
        let in_work = self.state().as_ref().map_or(0, |state| state.frame_delay);
        self.release_frames(|held| number.wrapping_sub(held) > in_work + MAX_HELD_UNITS);
        flow
    }

    /// Shows the pictures that need no more input. The references stay, because the next unit
    /// can use them. A refused picture is lost, but no picture stays for the next caps.
    fn drain(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        self.show_all(Decoder::wait_picture, true)
    }

    fn finish(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        let flow = self.end_stream();
        if let Err(error) = flow
            && !matches!(error, gst::FlowError::Flushing | gst::FlowError::Eos)
        {
            // No element upstream gets the result of the last pictures.
            gst::element_imp_error!(
                self,
                gst::StreamError::Failed,
                ("The next element does not accept the decoded video."),
                ["{error}"]
            );
        }
        flow
    }

    fn flush(&self) -> bool {
        self.reset_decoder();
        true
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        match event.type_() {
            gst::EventType::Gap => {
                // Older base classes forward the pending events immediately. First show all
                // complete pictures, including the one that starts the previous segment.
                if let Err(error) = self.drain() {
                    gst::debug!(
                        CAT,
                        imp = self,
                        "Cannot show the pictures before the gap: {error}"
                    );
                    return false;
                }
                let obj = self.obj();
                // A GAP can also stay in the queue. Only a new sticky event means that
                // the segment changed. Two segments can have the same start and sequence number.
                let segment = || obj.src_pad().sticky_event::<gst::event::Segment>(0);
                let before = segment();
                let accepted = self.parent_sink_event(event);
                let after = segment();
                if let Some(after) = after
                    && let Some(state) = self.state().as_mut()
                {
                    state.gap_segment = if before.is_none_or(|old| old.as_ptr() != after.as_ptr()) {
                        Some(state.segment)
                    } else {
                        state.latest_segment()
                    };
                }
                return accepted;
            }
            gst::EventType::FlushStart => {
                self.set_pool_flushing(|output| output.is_flushing = true);
            }
            gst::EventType::FlushStop => {
                self.set_pool_flushing(|output| output.is_flushing = false);
                // The base class also forgets its errors and its keyframe request.
                if let Some(state) = self.state().as_mut() {
                    state.has_failed = false;
                    state.is_sync_due = false;
                }
            }
            _ => {}
        }
        if event.type_() == gst::EventType::Segment
            && let Some(state) = self.state().as_mut()
        {
            state.segment = state.segment.wrapping_add(1);
            state.record = None;
        }
        // No unit after these events refers to a unit before them.
        if matches!(
            event.type_(),
            gst::EventType::StreamStart | gst::EventType::SegmentDone
        ) {
            if let Err(error) = self.end_stream() {
                gst::debug!(CAT, imp = self, "Cannot show the last pictures: {error}");
            }
            if let Some(state) = self.state().as_mut() {
                state.is_sync_due = false;
            }
        }
        self.parent_sink_event(event)
    }
}

impl State {
    /// Sends `data` when the decoder has room for it, and takes a picture.
    fn advance(
        &mut self,
        data: &[u8],
        props: DataProps,
        is_sent: &mut bool,
    ) -> Result<Option<Picture>, DecodeError> {
        if !*is_sent {
            *is_sent = self.decoder.send_data(data, props)? == SendStatus::Accepted;
        }
        if *is_sent && self.frame_delay == 1 {
            // The decoder works on no other unit, so a wait costs no throughput. Without it, the
            // picture stays in the decoder until the next unit arrives.
            self.decoder.wait_picture()
        } else {
            self.decoder.get_picture()
        }
    }

    fn latest_segment(&self) -> Option<u32> {
        self.shown
            .iter()
            .map(|shown| shown.segment)
            .max()
            .max(self.gap_segment)
    }

    /// The presentation time of `picture`, which is the next one of its layer in display order.
    /// All layers of a unit have the same time.
    ///
    /// A container can store several units in one record with one timestamp. The first picture
    /// that the decoder shows from the record has this time, and the others follow later pictures.
    fn time(
        &mut self,
        picture: &Picture,
        duration: Option<gst::ClockTime>,
    ) -> Option<gst::ClockTime> {
        let pts = from_props(picture.props().pts)?;
        let layer = (picture.extended_layer_id(), picture.embedded_layer_id());
        let unit = unit_number(picture);
        let identity = picture.provenance().display.user_data;
        let (has_pts, is_start) = (identity & 1 == 1, identity & 2 == 2);
        let segment = u32::try_from(identity >> 34).unwrap_or(u32::MAX);
        // The timestamp of an older segment is not valid in the new one.
        let latest = self.latest_segment();
        if let Some(latest) = latest.filter(|latest| *latest > segment) {
            return self
                .highest
                .filter(|highest| highest.0 == latest)
                .map(|(_, time)| time);
        }
        // The other layers can still have pictures from before the segment.
        self.shown
            .retain(|shown| shown.layer != layer || shown.segment >= segment);
        let index = self.shown.iter().position(|shown| shown.layer == layer);
        let index = index.unwrap_or_else(|| {
            self.shown.push(Shown {
                layer,
                unit,
                segment,
                has_pts: has_pts || is_start,
                pts,
                time: pts,
                duration,
            });
            self.shown.len() - 1
        });
        let last = &mut self.shown[index];
        let previous_time = last.time;
        if last.unit != unit {
            last.unit = unit;
            let is_repeated = has_pts && last.has_pts && pts == last.pts;
            // After a lost unit, the timestamp of the record can be the time of the last picture.
            let is_given = pts > last.pts && (has_pts || pts > last.time) || is_repeated;
            // Only a timestamp that gave the time can repeat.
            last.has_pts = has_pts && is_given || is_start && last.has_pts;
            last.time = if is_given {
                last.pts = pts;
                pts.max(last.time)
            } else {
                let previous = last.duration.or(duration);
                last.time.saturating_add(previous.unwrap_or_default())
            };
            last.duration = duration;
        }
        // A layer that was not in the units before this one has an earlier time. Another layer can
        // have shown later units since it showed this one.
        let layers = self.shown.iter().filter(|shown| shown.unit == unit);
        let known = self.units.iter().find(|known| known.0 == unit).copied();
        let time = layers
            .map(|shown| shown.time)
            .chain(known.map(|known| known.1))
            .max()?;
        for shown in self.shown.iter_mut().filter(|shown| shown.unit == unit) {
            shown.time = time;
        }
        let newest = self.newest.unwrap_or(unit);
        let held = self.frame_delay + MAX_HELD_UNITS;
        self.units
            .retain(|known| known.0 != unit && newest.wrapping_sub(known.0) <= held);
        // Without timestamps and durations, all pictures would have the same time.
        let is_later = time > previous_time && Some((segment, time)) > self.highest;
        let has_time = known.map_or(!is_start || duration.is_some() || is_later, |known| known.2);
        self.units.push((unit, time, has_time));
        if !has_time {
            return None;
        }
        self.highest = self.highest.max(Some((segment, time)));
        Some(time)
    }

    /// Whether a picture of `segment` with `time` must not go to `finish_frame`. The base class
    /// takes a time below the one of the previous frame as a reordered output, and it can guess an
    /// unknown time. It then replaces the later times too.
    fn is_behind(&self, segment: u32, time: Option<gst::ClockTime>) -> bool {
        // After a gap the base class can discard the first unit of the new segment. Then
        // finish_frame would send its events before this picture of the previous segment.
        if self.gap_segment == Some(segment) && segment < self.segment {
            return true;
        }
        match time {
            // Another layer can show a later unit first.
            Some(time) => self
                .finished
                .is_some_and(|(last_segment, last)| segment <= last_segment && time < last),
            None => self.latest_segment().is_some_and(|latest| latest > segment),
        }
    }

    /// The format of `picture`. The stream has priority over the caps from upstream.
    fn describe(&self, picture: &Picture) -> Output {
        let content = picture.content_interpretation();
        let color = content.and_then(|content| content.color_description);
        let color = color.map(|color| color.derived());
        let is_rgb = color.is_some_and(|color| color.code_points.matrix_coefficients == 0);
        let layout = picture.pixel_format();
        let format = match (layout, picture.bit_depth()) {
            (PixelFormat::Monochrome, BitDepth::Eight) => VideoFormat::Gray8,
            (PixelFormat::Monochrome, BitDepth::Ten) => VideoFormat::Gray10Le32,
            (PixelFormat::Yuv420, BitDepth::Eight) => VideoFormat::I420,
            (PixelFormat::Yuv420, BitDepth::Ten) => VideoFormat::I42010le,
            (PixelFormat::Yuv422, BitDepth::Eight) => VideoFormat::Y42b,
            (PixelFormat::Yuv422, BitDepth::Ten) => VideoFormat::I42210le,
            (PixelFormat::Yuv444, BitDepth::Eight) if is_rgb => VideoFormat::Gbr,
            (PixelFormat::Yuv444, BitDepth::Ten) if is_rgb => VideoFormat::Gbr10le,
            (PixelFormat::Yuv444, BitDepth::Eight) => VideoFormat::Y444,
            (PixelFormat::Yuv444, BitDepth::Ten) => VideoFormat::Y44410le,
        };
        let is_subsampled = matches!(layout, PixelFormat::Yuv420 | PixelFormat::Yuv422);
        let timing = content.and_then(|content| content.timing_info);
        Output {
            format,
            width: picture.width(),
            height: picture.height(),
            colorimetry: color.and_then(|color| {
                let points = color.code_points;
                caps::colorimetry(
                    points.color_primaries,
                    points.transfer_characteristics,
                    points.matrix_coefficients,
                    color.full_range,
                )
            }),
            chroma_site: content
                .and_then(|content| content.chroma_sample_position)
                .filter(|_| is_subsampled)
                .and_then(|position| caps::chroma_site(position.top)),
            aspect_ratio: content
                .and_then(|content| content.aspect_ratio?.derived_sar())
                .and_then(|(width, height)| caps::fraction(width.into(), height.into())),
            frame_rate: timing
                .filter(|timing| timing.equal_picture_interval)
                .filter(|_| self.input.info().fps().numer() == 0)
                .and_then(|timing| {
                    caps::frame_rate(
                        timing.num_units_in_display_tick,
                        timing.time_scale,
                        timing.num_ticks_per_picture_minus_1,
                    )
                }),
        }
    }
}

impl SplotDec {
    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> MutexGuard<'_, Option<State>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn output(&self) -> MutexGuard<'_, OutputPool> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_pool_flushing(&self, change: impl FnOnce(&mut OutputPool)) {
        let mut output = self.output();
        change(&mut output);
        if let Some(pool) = &output.pool {
            pool.set_flushing(output.is_flushing || output.is_stopping);
        }
    }

    /// Reads each timestamp before the base class, which can discard the first unit of a record, for
    /// example after an error. The later units of the record still need its timestamp.
    fn read_timestamps(&self) -> Option<gst::PadProbeId> {
        let this = self.downgrade();
        let probe = move |_: &gst::Pad, info: &mut gst::PadProbeInfo| {
            if let Some(this) = this.upgrade()
                && let Some(buffer) = info.buffer()
                && let Some(state) = this.state().as_mut()
            {
                state.record = buffer.pts().or(buffer.dts()).or(state.record);
            }
            gst::PadProbeReturn::Ok
        };
        // The probes run in the order of their installation. The application can change the
        // timestamps in the ones before the start.
        self.obj()
            .sink_pad()
            .add_probe(gst::PadProbeType::BUFFER, probe)
    }

    fn is_live(&self) -> bool {
        let mut query = gst::query::Latency::new();
        self.obj().sink_pad().peer_query(&mut query) && query.result().0
    }

    fn reset_decoder(&self) {
        if let Some(state) = self.state().as_mut() {
            state.decoder.flush();
            state.record = None;
            state.newest = None;
            state.shown.clear();
            state.gap_segment = None;
            state.units.clear();
        }
    }

    /// Releases the units without a picture whose number passes `is_done`.
    fn release_frames(&self, is_done: impl Fn(u32) -> bool) {
        let obj = self.obj();
        for frame in obj.frames() {
            if is_done(frame.system_frame_number()) {
                obj.release_frame(frame);
            }
        }
    }

    /// Shows the pictures that `next` takes from the decoder, also after a refused one when
    /// `skips_refused` is set.
    fn show_all(
        &self,
        next: impl Fn(&mut Decoder) -> Result<Option<Picture>, DecodeError>,
        skips_refused: bool,
    ) -> Result<gst::FlowSuccess, gst::FlowError> {
        let mut flow = Ok(gst::FlowSuccess::Ok);
        while flow.is_ok() || skips_refused {
            let result = match self.state().as_mut() {
                Some(state) => next(&mut state.decoder),
                None => Ok(None),
            };
            match result {
                Ok(Some(picture)) => flow = flow.and(self.show(&picture)),
                Ok(None) => break,
                Err(error) => return flow.and(self.recover(&error)),
            }
        }
        flow
    }

    /// Shows all pictures and prepares the decoder for a new stream.
    fn end_stream(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        if let Some(state) = self.state().as_mut() {
            state.decoder.drain();
        }
        let flow = self.show_all(Decoder::get_picture, false);
        self.reset_decoder();
        self.release_frames(|_| true);
        flow
    }

    /// Continues at the next random access point after `error`.
    ///
    /// shortcut: the units that wait in the decoder are lost, so a random access point among them
    /// is lost too. Send them again when a frame delay above 1 must keep it.
    fn recover(&self, error: &DecodeError) -> Result<gst::FlowSuccess, gst::FlowError> {
        // The pictures before the error are complete.
        let mut flow = Ok(gst::FlowSuccess::Ok);
        loop {
            let result = match self.state().as_mut() {
                Some(state) => state.decoder.get_picture(),
                None => break,
            };
            let Ok(Some(picture)) = result else { break };
            flow = flow.and(self.show(&picture));
        }
        let obj = self.obj();
        let (newest, is_first) = match self.state().as_mut() {
            Some(state) => (
                state.newest,
                !std::mem::replace(&mut state.has_failed, true),
            ),
            None => (None, true),
        };
        match newest.and_then(|number| obj.frame(number.cast_signed())) {
            Some(frame) => obj.request_sync_point(
                &frame,
                gst_video::VideoDecoderRequestSyncPointFlags::DISCARD_INPUT,
            ),
            // A unit that showed a picture before the error has no frame.
            None => {
                if let Some(state) = self.state().as_mut() {
                    state.is_sync_due = true;
                }
            }
        }
        // The units after the error keep the clock. A unit without a timestamp that comes after a
        // failed unit of its record still gets the timestamp of the record.
        if let Some(state) = self.state().as_mut() {
            state.decoder.flush();
        }
        self.release_frames(|_| true);
        // Each unit up to the next random access point can fail for the same reason, so only the
        // first error counts.
        if is_first {
            gst::element_imp_warning!(
                self,
                gst::StreamError::Decode,
                ("Cannot decode a part of the AV2 stream."),
                ["{error}"]
            );
        }
        flow.and(gst_video::video_decoder_error!(
            obj,
            i32::from(is_first),
            gst::StreamError::Decode,
            ("Cannot decode the AV2 stream."),
            ["{error}"]
        ))
    }

    /// Sends `picture` downstream with the timing of the unit that shows it.
    fn show(&self, picture: &Picture) -> Result<gst::FlowSuccess, gst::FlowError> {
        let obj = self.obj();
        let info = self.negotiate(picture)?;
        let (period, own) = (caps::period(&info), from_props(picture.props().duration));
        let duration = if info.flags().contains(gst_video::VideoFlags::VARIABLE_FPS) {
            // The caps have only the shortest duration.
            own.or(period)
        } else {
            period.or(own)
        };
        let segment =
            u32::try_from(picture.provenance().display.user_data >> 34).unwrap_or(u32::MAX);
        let (time, is_behind) = match self.state().as_mut() {
            Some(state) => {
                let time = state.time(picture, duration);
                (time, state.is_behind(segment, time))
            }
            None => return Err(gst::FlowError::Flushing),
        };
        self.update_latency(picture, time, duration.unwrap_or(caps::FALLBACK_PERIOD));
        let mut frame = obj.frame(unit_number(picture).cast_signed());
        if is_behind && let Some(frame) = frame.take() {
            obj.release_frame(frame);
        }
        if let Some(mut frame) = frame {
            frame.set_pts(time);
            obj.allocate_output_frame(&mut frame, None)?;
            let buffer = frame.output_buffer_mut().ok_or(gst::FlowError::Error)?;
            copy(picture, buffer, &info)?;
            if let (Some(state), Some(time)) = (self.state().as_mut(), time) {
                let segment = state
                    .finished
                    .map_or(segment, |(last, _)| last.max(segment));
                state.finished = Some((segment, time));
            }
            return obj.finish_frame(frame);
        }
        // A unit with several layers shows one picture for each layer. The base class takes only
        // one picture for each unit, so the other ones need the same clip to the segment here.
        let duration = from_props(picture.props().duration).or(duration);
        let (mut start, mut end) = (time, time.opt_saturating_add(duration));
        if let Some(segment) = obj.output_segment().downcast_ref::<gst::ClockTime>()
            && time.is_some()
        {
            match segment.clip(start, end) {
                Some(clipped) => (start, end) = clipped,
                None => return Ok(gst::FlowSuccess::Ok),
            }
        }
        let mut buffer = obj
            .allocate_output_buffer()
            .map_err(|_| self.flow_error(gst::FlowError::Error))?;
        let output = buffer.make_mut();
        copy(picture, output, &info)?;
        output.set_pts(start);
        output.set_duration(end.opt_saturating_sub(start).or(duration));
        obj.src_pad().push(buffer)
    }

    /// Sets the output caps for `picture`.
    fn negotiate(&self, picture: &Picture) -> Result<gst_video::VideoInfo, gst::FlowError> {
        let obj = self.obj();
        let (output, input) = {
            let mut state = self.state();
            let state = state.as_mut().ok_or(gst::FlowError::Flushing)?;
            state.has_failed = false;
            let output = state.describe(picture);
            if state.output.as_ref() == Some(&output)
                && let Some(current) = obj.output_state()
            {
                return Ok(current.info().clone());
            }
            (output, state.input.clone())
        };
        let size = |size: usize| u32::try_from(size).map_err(|_| gst::FlowError::NotNegotiated);
        let mut codec_state = obj.set_output_state(
            output.format,
            size(output.width)?,
            size(output.height)?,
            Some(&input),
        )?;
        let color = output
            .colorimetry
            .unwrap_or_else(|| codec_state.info().colorimetry());
        let color = complete_color(color, codec_state.info());
        let info = gst_video::VideoInfo::builder_from_info(codec_state.info())
            .colorimetry(&color)
            .chroma_site_if_some(output.chroma_site)
            .par_if_some(output.aspect_ratio)
            .fps_if_some(output.frame_rate)
            .build()
            .map_err(|_| gst::FlowError::NotNegotiated)?;
        gst::info!(CAT, imp = self, "The output is now {info:?}");
        codec_state.set_info(info.clone());
        obj.negotiate(codec_state)
            .map_err(|error| self.flow_error(error))?;
        if let Some(state) = self.state().as_mut() {
            state.output = Some(output);
        }
        Ok(info)
    }

    /// The result of a failed step that a flush can also interrupt.
    fn flow_error(&self, error: gst::FlowError) -> gst::FlowError {
        if self
            .obj()
            .src_pad()
            .pad_flags()
            .contains(gst::PadFlags::FLUSHING)
        {
            gst::FlowError::Flushing
        } else {
            error
        }
    }

    /// A unit arrives at its timestamp plus the latency from upstream. The decoder adds the time
    /// from `time`, at which `picture` is due, to the unit that completes it.
    fn update_latency(
        &self,
        picture: &Picture,
        time: Option<gst::ClockTime>,
        duration: gst::ClockTime,
    ) {
        let latency = {
            let mut state = self.state();
            let Some(state) = state.as_mut() else { return };
            let mut latency = duration.saturating_mul(u64::from(state.frame_delay - 1));
            if let (Some(newest), Some(record), Some(time)) = (state.newest, state.record, time) {
                let units = newest.wrapping_sub(unit_number(picture));
                let held = record.saturating_sub(time);
                latency = latency.max(held.min(duration.saturating_mul(units.into())));
            }
            if latency <= state.latency {
                return;
            }
            state.latency = latency;
            latency
        };
        gst::info!(CAT, imp = self, "The latency is now {latency}");
        self.obj().set_latency(latency, latency);
    }
}

/// The base class number of the unit that shows `picture`. The lowest bit of the user data tells
/// whether the unit has a timestamp of its own, and the next one whether it has the start of its
/// segment. The highest bits have the number of the segment.
fn unit_number(picture: &Picture) -> u32 {
    let number = picture.provenance().display.user_data >> 2 & u64::from(u32::MAX);
    u32::try_from(number).unwrap_or(u32::MAX)
}

/// The decoder has no value for an unknown time, so a negative one shows it.
fn to_props(time: Option<gst::ClockTime>) -> i64 {
    time.and_then(|time| i64::try_from(time.nseconds()).ok())
        .unwrap_or(-1)
}

fn from_props(time: i64) -> Option<gst::ClockTime> {
    u64::try_from(time).ok().map(gst::ClockTime::from_nseconds)
}

/// Copies the visible samples of `picture`.
fn copy(
    picture: &Picture,
    buffer: &mut gst::BufferRef,
    info: &gst_video::VideoInfo,
) -> Result<(), gst::FlowError> {
    let mut frame = gst_video::VideoFrameRef::from_buffer_ref_writable(buffer, info)
        .map_err(|_| gst::FlowError::Error)?;
    let is_packed = info.format() == VideoFormat::Gray10Le32;
    for (index, plane) in [PlaneId::Y, PlaneId::U, PlaneId::V].into_iter().enumerate() {
        let Some(samples) = picture.plane(plane) else {
            continue;
        };
        let stride = frame.plane_stride().get(index).copied().unwrap_or_default();
        let stride = usize::try_from(stride).map_err(|_| gst::FlowError::Error)?;
        let target = u32::try_from(index)
            .ok()
            .and_then(|index| frame.plane_data_mut(index).ok())
            .ok_or(gst::FlowError::Error)?;
        let rows = target.chunks_mut(stride.max(1));
        match samples {
            PictureSamples::Eight(samples) => {
                for (target, row) in rows.zip(samples.visible_rows()) {
                    target
                        .get_mut(..row.len())
                        .ok_or(gst::FlowError::Error)?
                        .copy_from_slice(row);
                }
            }
            PictureSamples::Ten(samples) if is_packed => {
                for (target, row) in rows.zip(samples.visible_rows()) {
                    for (word, samples) in target.as_chunks_mut().0.iter_mut().zip(row.chunks(3)) {
                        *word = samples
                            .iter()
                            .rev()
                            .fold(0, |word, &sample| word << 10 | u32::from(sample))
                            .to_le_bytes();
                    }
                }
            }
            PictureSamples::Ten(samples) => {
                for (target, row) in rows.zip(samples.visible_rows()) {
                    for (bytes, sample) in target.as_chunks_mut().0.iter_mut().zip(row) {
                        *bytes = sample.to_le_bytes();
                    }
                }
            }
        }
    }
    Ok(())
}

/// Adds the matrix that `GStreamer` assumes for the size of `info` when the stream gives only the
/// other colors. `GStreamer` ignores all colors of YUV video without a matrix.
fn complete_color(
    color: gst_video::VideoColorimetry,
    info: &gst_video::VideoInfo,
) -> gst_video::VideoColorimetry {
    use gst_video::{VideoColorMatrix, VideoColorRange, VideoInfo};
    if !info.is_yuv()
        || color.range() == VideoColorRange::Unknown
        || color.matrix() != VideoColorMatrix::Unknown
    {
        return color;
    }
    let default = VideoInfo::builder(info.format(), info.width(), info.height()).build();
    let matrix = default.map_or(VideoColorMatrix::Bt709, |info| info.colorimetry().matrix());
    gst_video::VideoColorimetry::new(color.range(), matrix, color.transfer(), color.primaries())
}
