// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::RateControl;
use crate::caps;
use gst::glib;
use gst::prelude::*;
use gst_video::prelude::*;
use gst_video::subclass::prelude::*;
use gst_video::video_codec_state::Readable;
use gst_video::{VideoCodecFrame, VideoCodecFrameFlags, VideoCodecState, VideoFlags, VideoFormat};
use splot_encode::rate_control::{MAX_BITRATE_KBPS, MAX_BUFFER_MS};
use splot_encode::{
    BitDepth, CancelToken, ChromaSamplePosition, Config, ContentDescription, ContentLightLevel,
    Encoder, Error, MasteringDisplay, Packet, PixelFormat, Preset, RateControlMode, SourceFrame,
    ThreadCount,
};
use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
    gst::DebugCategory::new(
        "splotenc",
        gst::DebugColorFlags::empty(),
        Some("Splot AV2 encoder"),
    )
});

#[derive(Debug, Clone)]
struct Settings {
    preset: u32,
    rate_control: RateControl,
    qp: u32,
    crf: u32,
    bitrate: u32,
    buffer: u32,
    initial_buffer: i32,
    keyframe_interval: u32,
    lookahead: u32,
    low_delay: bool,
    threads: u32,
    preset_overrides: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preset: Preset::default().get().into(),
            rate_control: RateControl::default(),
            qp: Config::DEFAULT_QP.into(),
            crf: Config::DEFAULT_CRF.into(),
            bitrate: 0,
            buffer: 1000,
            initial_buffer: -1,
            keyframe_interval: Config::DEFAULT_KEYINT.get(),
            lookahead: 0,
            low_delay: false,
            threads: 0,
            preset_overrides: None,
        }
    }
}

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct State {
    /// The properties at the start of the stream. A change must not move the decoding timestamps.
    settings: Settings,
    config: Config,
    input: VideoCodecState<'static, Readable>,
    /// `None` after a flush or the end of the stream. The next picture opens a new one.
    encoder: Option<Encoder>,
    /// The packets that come before a packet with an earlier picture.
    reorder: usize,
    /// The timestamps of the pictures in input order, from the first one that no packet used for
    /// its decoding timestamp.
    input_times: VecDeque<Option<gst::ClockTime>>,
    /// The number of packets from this encoder, up to `reorder`.
    packets: usize,
}

#[derive(Default)]
pub struct SplotEnc {
    settings: Mutex<Settings>,
    state: Mutex<Option<State>>,
    /// Stops the encoder while the streaming thread holds `state`.
    cancel: Mutex<Option<CancelToken>>,
}

#[glib::object_subclass]
impl ObjectSubclass for SplotEnc {
    const NAME: &'static str = "GstSplotEnc";
    type Type = super::SplotEnc;
    type ParentType = gst_video::VideoEncoder;
    type Interfaces = (gst::Preset,);
}

impl ObjectImpl for SplotEnc {
    #[expect(clippy::too_many_lines, reason = "one entry for each property")]
    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
            let defaults = Settings::default();
            let uint = |name, nick, blurb, range: std::ops::RangeInclusive<u32>, default| {
                glib::ParamSpecUInt::builder(name)
                    .nick(nick)
                    .blurb(blurb)
                    .minimum(*range.start())
                    .maximum(*range.end())
                    .default_value(default)
                    .mutable_ready()
                    .build()
            };
            vec![
                uint(
                    "preset",
                    "Preset",
                    "Speed preset (0 = slowest and best, 10 = fastest)",
                    0..=Preset::MAX.into(),
                    defaults.preset,
                ),
                glib::ParamSpecEnum::builder_with_default("rate-control", defaults.rate_control)
                    .nick("Rate control")
                    .blurb("How the encoder selects the quantizer of each picture")
                    .mutable_ready()
                    .build(),
                uint(
                    "qp",
                    "Quantizer",
                    "Quantizer index for rate-control=constant-qp \
                     (0 = lossless, maximum 255 at 8 bits and 303 at 10 bits)",
                    0..=303,
                    defaults.qp,
                ),
                uint(
                    "crf",
                    "Constant rate factor",
                    "Quality for rate-control=crf and capped-crf (a higher value gives fewer bits)",
                    1..=63,
                    defaults.crf,
                ),
                uint(
                    "bitrate",
                    "Bitrate",
                    "Bitrate in kbit/s for rate-control=vbr and cbr, \
                     and the maximum bitrate for capped-crf. These modes need a value above 0",
                    0..=MAX_BITRATE_KBPS,
                    defaults.bitrate,
                ),
                uint(
                    "buffer",
                    "Decoder buffer",
                    "Size of the decoder buffer in ms at the bitrate, \
                     for rate-control=cbr and capped-crf",
                    1..=MAX_BUFFER_MS,
                    defaults.buffer,
                ),
                glib::ParamSpecInt::builder("initial-buffer")
                    .nick("Initial decoder buffer")
                    .blurb(
                        "Level of the decoder buffer before the first picture in ms \
                         (-1 = half, maximum: the value of buffer)",
                    )
                    .minimum(-1)
                    .default_value(defaults.initial_buffer)
                    .mutable_ready()
                    .build(),
                uint(
                    "keyframe-interval",
                    "Keyframe interval",
                    "Number of pictures from one periodic keyframe to the next",
                    1..=u32::MAX,
                    defaults.keyframe_interval,
                ),
                uint(
                    "lookahead",
                    "Lookahead",
                    "Minimum number of pictures that the encoder reads before it codes the first \
                     of them (0 = the value of the preset). It raises the latency only when above \
                     what the encoder already buffers, and must not be less than the mini-GOP \
                     size (8 by default, 1 with low-delay)",
                    0..=u8::MAX.into(),
                    defaults.lookahead,
                ),
                glib::ParamSpecBoolean::builder("low-delay")
                    .nick("Low delay")
                    .blurb("Give the packet of each picture before the next picture arrives")
                    .default_value(defaults.low_delay)
                    .mutable_ready()
                    .build(),
                uint(
                    "threads",
                    "Threads",
                    "Number of encoder threads (0 = one for each logical CPU). \
                     It does not change the output",
                    0..=1024,
                    defaults.threads,
                ),
                glib::ParamSpecString::builder("preset-overrides")
                    .nick("Preset overrides")
                    .blurb(
                        "Changes to the fields of the preset as field=value;field=value. \
                         The fields are the ones of splot encode --preset-set",
                    )
                    .mutable_ready()
                    .build(),
            ]
        });
        &PROPERTIES
    }

    fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
        let mut settings = self.settings();
        match pspec.name() {
            "preset" => assign(&mut settings.preset, value),
            "rate-control" => assign(&mut settings.rate_control, value),
            "qp" => assign(&mut settings.qp, value),
            "crf" => assign(&mut settings.crf, value),
            "bitrate" => assign(&mut settings.bitrate, value),
            "buffer" => assign(&mut settings.buffer, value),
            "initial-buffer" => assign(&mut settings.initial_buffer, value),
            "keyframe-interval" => assign(&mut settings.keyframe_interval, value),
            "lookahead" => assign(&mut settings.lookahead, value),
            "low-delay" => assign(&mut settings.low_delay, value),
            "threads" => assign(&mut settings.threads, value),
            "preset-overrides" => assign(&mut settings.preset_overrides, value),
            _ => {}
        }
    }

    fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        let settings = self.settings();
        match pspec.name() {
            "preset" => settings.preset.to_value(),
            "rate-control" => settings.rate_control.to_value(),
            "qp" => settings.qp.to_value(),
            "crf" => settings.crf.to_value(),
            "bitrate" => settings.bitrate.to_value(),
            "buffer" => settings.buffer.to_value(),
            "initial-buffer" => settings.initial_buffer.to_value(),
            "keyframe-interval" => settings.keyframe_interval.to_value(),
            "lookahead" => settings.lookahead.to_value(),
            "low-delay" => settings.low_delay.to_value(),
            "threads" => settings.threads.to_value(),
            _ => settings.preset_overrides.to_value(),
        }
    }
}

fn assign<'v, T: glib::value::FromValue<'v>>(target: &mut T, value: &'v glib::Value) {
    if let Ok(value) = value.get() {
        *target = value;
    }
}

impl GstObjectImpl for SplotEnc {}

impl PresetImpl for SplotEnc {}

impl ElementImpl for SplotEnc {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Splot AV2 encoder",
                "Codec/Encoder/Video",
                "Encodes video into AV2",
                "Bartosz Tomczyk <bartekplus@gmail.com>",
            )
        });
        Some(&METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            let size = 1..=splot_encode::MAX_FRAME_DIMENSION.cast_signed();
            let sink = gst_video::VideoCapsBuilder::new()
                .format_list(caps::RAW_FORMATS)
                .width_range(size.clone())
                .height_range(size)
                .build();
            [
                ("sink", gst::PadDirection::Sink, sink),
                ("src", gst::PadDirection::Src, caps::units().build()),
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
            self.cancel();
        }
        self.parent_change_state(transition)
    }
}

impl VideoEncoderImpl for SplotEnc {
    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = None;
        Ok(())
    }

    fn set_format(
        &self,
        input: &VideoCodecState<'static, Readable>,
    ) -> Result<(), gst::LoggableError> {
        self.configure(input).map_err(|error| {
            let has_stopped = error.is::<gst::FlowError>()
                || matches!(error.downcast_ref(), Some(Error::Cancelled));
            if !has_stopped {
                gst::element_imp_error!(
                    self,
                    gst::LibraryError::Settings,
                    ("The encoder does not support this configuration: {error}")
                );
            }
            gst::loggable_error!(CAT, "{error}")
        })
    }

    fn handle_frame(&self, frame: VideoCodecFrame) -> Result<gst::FlowSuccess, gst::FlowError> {
        let input = frame.input_buffer_owned().ok_or(gst::FlowError::Error)?;
        let number = frame.system_frame_number();
        let pts = frame.pts();
        let is_key = frame.flags().contains(VideoCodecFrameFlags::FORCE_KEYFRAME);
        drop(frame);

        let mut state = self.state();
        let state_ref = state.as_mut().ok_or(gst::FlowError::NotNegotiated)?;
        let Ok(source) = state_ref.read(&input, number) else {
            drop(state);
            gst::element_imp_error!(
                self,
                gst::StreamError::Format,
                ("The buffer does not contain a picture of the input caps.")
            );
            return Err(gst::FlowError::Error);
        };
        let result = source.and_then(|source| {
            let source = if is_key {
                source.with_key_frame()
            } else {
                source
            };
            self.encoder(state_ref)?.send_frame(source)
        });
        state_ref.input_times.push_back(pts);
        drop(state);
        result.map_err(|error| self.post(&error))?;
        self.show_packets()
    }

    fn finish(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        let result = match self
            .state()
            .as_mut()
            .and_then(|state| state.encoder.as_mut())
        {
            Some(encoder) => encoder.flush(),
            None => return Ok(gst::FlowSuccess::Ok),
        };
        result.map_err(|error| self.post(&error))?;
        let flow = self.show_packets();
        self.close_encoder();
        self.drop_pictures();
        flow
    }

    fn flush(&self) -> bool {
        self.close_encoder();
        true
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        if event.type_() == gst::EventType::FlushStart {
            self.cancel();
        }
        self.parent_sink_event(event)
    }
}

impl SplotEnc {
    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> MutexGuard<'_, Option<State>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn token(&self) -> MutexGuard<'_, Option<CancelToken>> {
        self.cancel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancel(&self) {
        if let Some(token) = self.token().as_ref() {
            token.cancel();
        }
    }

    fn close_encoder(&self) {
        if let Some(state) = self.state().as_mut() {
            state.encoder = None;
            state.input_times.clear();
            state.packets = 0;
        }
    }

    /// The open encoder of `state`, or a new one.
    fn encoder<'a>(&self, state: &'a mut State) -> Result<&'a mut Encoder, Error> {
        let encoder = if let Some(encoder) = state.encoder.take() {
            encoder
        } else {
            let encoder = Encoder::new(state.config.clone())?;
            *self.token() = Some(encoder.cancel_token());
            encoder
        };
        Ok(state.encoder.insert(encoder))
    }

    /// Uses new input caps, or continues with the previous ones after an error.
    fn configure(&self, input: &VideoCodecState<'static, Readable>) -> Outcome {
        let (settings, previous) = match self.state().as_ref() {
            Some(state) => (
                state.settings.clone(),
                Some((state.config.clone(), state.input.clone())),
            ),
            None => (self.settings().clone(), None),
        };
        let config = settings.config(input)?;
        config.validate()?;
        self.apply(&settings, config, input).inspect_err(|_| {
            // The base class also keeps the previous caps.
            self.close_encoder();
            if let Some((config, input)) = previous {
                let result = self.apply(&settings, config, &input);
                gst::debug!(CAT, imp = self, "Back to the previous caps: {result:?}");
            } else {
                *self.state() = None;
            }
            self.drop_pictures();
        })
    }

    /// Releases the pictures whose packets did not go out before the encoder closed.
    fn drop_pictures(&self) {
        let obj = self.obj();
        for frame in obj.frames() {
            // A frame without an output buffer is a dropped one.
            if let Err(error) = obj.finish_frame(frame) {
                gst::debug!(CAT, imp = self, "Dropped a picture: {error}");
            }
        }
    }

    /// Starts a new sequence after the packets of the previous one.
    fn apply(
        &self,
        settings: &Settings,
        config: Config,
        input: &VideoCodecState<'static, Readable>,
    ) -> Outcome {
        let obj = self.obj();
        gst::info!(CAT, imp = self, "{config:?}");
        let packets = match self.state().as_mut() {
            Some(State {
                encoder: Some(encoder),
                ..
            }) => encoder.reconfigure(config.clone())?,
            _ => Vec::new(),
        };
        for packet in packets {
            self.show(packet)?;
        }
        let period = period(input);
        let (delay, is_first) = {
            let mut guard = self.state();
            let is_first = guard.is_none();
            let state = guard.get_or_insert_with(|| State {
                settings: settings.clone(),
                config: config.clone(),
                input: input.clone(),
                encoder: None,
                reorder: 0,
                input_times: VecDeque::new(),
                packets: 0,
            });
            state.config = config;
            state.input = input.clone();
            let delay = self.encoder(state)?.packet_delay();
            state.reorder = usize::try_from(delay.reorder)?;
            (delay, is_first)
        };
        if settings.low_delay && delay.frames > 0 {
            return Err("low-delay=true does not permit a lookahead above 1".into());
        }
        if is_first && delay.reorder > 0 {
            // The first packets have a decoding timestamp before the first picture.
            obj.set_min_pts(period.saturating_mul(delay.reorder.into()));
        }
        let latency = period.saturating_mul(delay.frames);
        gst::info!(CAT, imp = self, "The latency is {latency}");
        obj.set_latency(latency, latency);
        let output = obj.set_output_state(output_caps(input.info()), Some(input))?;
        obj.negotiate(output)?;
        Ok(())
    }

    /// Sends the packets that are ready downstream.
    fn show_packets(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        loop {
            let result = match self
                .state()
                .as_mut()
                .and_then(|state| state.encoder.as_mut())
            {
                Some(encoder) => encoder.receive_packet(),
                None => Ok(None),
            };
            match result.map_err(|error| self.post(&error))? {
                Some(packet) => self.show(packet)?,
                None => return Ok(gst::FlowSuccess::Ok),
            };
        }
    }

    fn show(&self, packet: Packet) -> Result<gst::FlowSuccess, gst::FlowError> {
        let obj = self.obj();
        let dts = match self.state().as_mut() {
            Some(state) => state.next_dts(),
            None => None,
        };
        let number = u32::try_from(packet.pts).map_err(|_| gst::FlowError::Error)?;
        let mut frame = obj
            .frame(number.cast_signed())
            .ok_or(gst::FlowError::Error)?;
        if packet.random_access {
            frame.set_flags(VideoCodecFrameFlags::SYNC_POINT);
        } else {
            frame.unset_flags(VideoCodecFrameFlags::SYNC_POINT);
        }
        frame.set_dts(dts);
        frame.set_output_buffer(gst::Buffer::from_mut_slice(packet.data));
        obj.finish_frame(frame)
    }

    fn post(&self, error: &Error) -> gst::FlowError {
        if matches!(error, Error::Cancelled) {
            return gst::FlowError::Flushing;
        }
        gst::element_imp_error!(
            self,
            gst::StreamError::Encode,
            ("Cannot encode the picture."),
            ["{error}"]
        );
        gst::FlowError::Error
    }
}

impl Settings {
    fn config(&self, input: &VideoCodecState<'static, Readable>) -> Outcome<Config> {
        let info = input.info();
        if info.is_interlaced() {
            return Err("the input is interlaced".into());
        }
        let mut config = Config::new(info.width(), info.height());
        config.bit_depth = match info.comp_depth(0) {
            8 => BitDepth::Eight,
            _ => BitDepth::Ten,
        };
        config.chroma = match info.format() {
            VideoFormat::Gray8 | VideoFormat::Gray10Le32 => PixelFormat::Monochrome,
            VideoFormat::I420 | VideoFormat::I42010le => PixelFormat::Yuv420,
            VideoFormat::Y42b | VideoFormat::I42210le => PixelFormat::Yuv422,
            _ => PixelFormat::Yuv444,
        };
        // A variable rate has its maximum in `fps`.
        let has_rate = info.fps().numer() > 0 && !info.flags().contains(VideoFlags::VARIABLE_FPS);
        if has_rate {
            config.frame_rate = (
                info.fps().numer().unsigned_abs(),
                info.fps().denom().unsigned_abs(),
            );
        }
        config.content = content(input, has_rate);
        let initial_ms = u32::try_from(self.initial_buffer).unwrap_or(self.buffer / 2);
        let crf = u8::try_from(self.crf)?;
        config.rate_control = match self.rate_control {
            RateControl::ConstantQp => RateControlMode::ConstantQp {
                qp: u16::try_from(self.qp)?,
            },
            RateControl::Crf => RateControlMode::Crf { crf },
            _ if !has_rate => {
                return Err("a bitrate needs input with a constant frame rate".into());
            }
            RateControl::CappedCrf => RateControlMode::CappedCrf {
                crf,
                max_bitrate_kbps: self.bitrate,
                buffer_ms: self.buffer,
                initial_ms,
            },
            RateControl::Vbr => RateControlMode::Vbr {
                bitrate_kbps: self.bitrate,
            },
            RateControl::Cbr => RateControlMode::Cbr {
                bitrate_kbps: self.bitrate,
                buffer_ms: self.buffer,
                initial_ms,
            },
        };
        config.preset = Preset::new(u8::try_from(self.preset)?)?;
        config.threads = ThreadCount::from_count_or_auto(usize::try_from(self.threads)?);
        config.keyint = NonZeroU32::new(self.keyframe_interval).unwrap_or(NonZeroU32::MIN);
        let mut set = |field: &str, value: &str| {
            let change = (field.trim().to_owned(), value.trim().to_owned());
            config.preset_overrides.push(change);
        };
        if self.low_delay {
            set("mini_gop_size", "1");
            set("bitrate_mini_gop_size", "1");
            set("lookahead_frames", "1");
        }
        if self.lookahead > 0 {
            set("lookahead_frames", &self.lookahead.to_string());
        }
        let overrides = self.preset_overrides.as_deref().unwrap_or_default();
        for change in overrides
            .split(';')
            .filter(|change| !change.trim().is_empty())
        {
            let (field, value) = change
                .split_once('=')
                .ok_or_else(|| format!("preset-overrides has no value for `{change}`"))?;
            set(field, value);
        }
        Ok(config)
    }
}

impl State {
    /// The decoding timestamp of the next packet.
    ///
    /// Packet `n` can use the timestamp of input picture `n - reorder`. Up to `reorder` packets
    /// come first, and their timestamps count back from the first picture.
    fn next_dts(&mut self) -> Option<gst::ClockTime> {
        if self.packets < self.reorder {
            let first = *self.input_times.front()?;
            let missing = u64::try_from(self.reorder - self.packets).ok()?;
            self.packets += 1;
            return Some(first?.saturating_sub(period(&self.input).saturating_mul(missing)));
        }
        self.input_times.pop_front()?
    }

    /// Copies the visible samples of `buffer`. `number` comes back as the timestamp of the packet.
    fn read(
        &self,
        buffer: &gst::BufferRef,
        number: u32,
    ) -> Result<Result<SourceFrame, Error>, gst::FlowError> {
        let info = self.input.info();
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, info)
            .map_err(|_| gst::FlowError::Error)?;
        let format = info.format();
        let mut planes: [Vec<u16>; 3] = Default::default();
        for (plane, samples) in (0..frame.n_planes()).zip(&mut planes) {
            let width = usize::try_from(frame.comp_width(plane)).unwrap_or_default();
            let height = usize::try_from(frame.comp_height(plane)).unwrap_or_default();
            let stride = usize::try_from(frame.plane_stride()[plane as usize]);
            let stride = stride.map_err(|_| gst::FlowError::Error)?.max(1);
            let data = frame.plane_data(plane).map_err(|_| gst::FlowError::Error)?;
            samples.reserve_exact(width * height);
            for row in data.chunks(stride).take(height) {
                match format {
                    VideoFormat::Gray10Le32 => {
                        let words = row.as_chunks().0.iter();
                        let row = words.flat_map(|word| {
                            let word = u32::from_le_bytes(*word);
                            [word, word >> 10, word >> 20].map(ten_bits)
                        });
                        samples.extend(row.take(width));
                    }
                    _ if self.config.bit_depth == BitDepth::Eight => {
                        samples.extend(row.iter().take(width).map(|&sample| u16::from(sample)));
                    }
                    _ => {
                        let row = row.as_chunks().0.iter().take(width);
                        samples.extend(row.map(|s| ten_bits(u16::from_le_bytes(*s).into())));
                    }
                }
            }
        }
        Ok(SourceFrame::new(&self.config, number.into(), planes))
    }
}

/// `GStreamer` ignores the bits above the sample.
fn ten_bits(word: u32) -> u16 {
    (word & 0x3ff) as u16
}

fn period(input: &VideoCodecState<'static, Readable>) -> gst::ClockTime {
    caps::period(input.info()).unwrap_or(caps::FALLBACK_PERIOD)
}

fn content(input: &VideoCodecState<'static, Readable>, timing_info: bool) -> ContentDescription {
    use gst_video::{VideoChromaSite as Site, VideoContentLightLevel, VideoMasteringDisplayInfo};
    let info = input.info();
    let color = info.colorimetry();
    let site = info.chroma_site();
    let chroma_sample_position = match info.format() {
        _ if site.is_empty() => None,
        VideoFormat::I420 | VideoFormat::I42010le if site == Site::COSITED => {
            Some(ChromaSamplePosition::TopLeft)
        }
        VideoFormat::I420 | VideoFormat::I42010le if site == Site::V_COSITED => {
            Some(ChromaSamplePosition::Top)
        }
        VideoFormat::I420 | VideoFormat::I42010le | VideoFormat::Y42b | VideoFormat::I42210le => {
            Some(if site.contains(Site::H_COSITED) {
                ChromaSamplePosition::Left
            } else {
                ChromaSamplePosition::Center
            })
        }
        _ => None,
    };
    let caps = input.caps();
    let display = caps.and_then(|caps| VideoMasteringDisplayInfo::from_caps(caps).ok());
    let light_level = caps.and_then(|caps| VideoContentLightLevel::from_caps(caps).ok());
    let mut content = ContentDescription::default();
    content.color_primaries = code_point(color.primaries().to_iso());
    content.transfer_characteristics = code_point(color.transfer().to_iso());
    content.matrix_coefficients = code_point(color.matrix().to_iso());
    content.full_range = color.range() == gst_video::VideoColorRange::Range0_255;
    content.chroma_sample_position = chroma_sample_position;
    content.sample_aspect_ratio = Some((
        info.par().numer().unsigned_abs(),
        info.par().denom().unsigned_abs(),
    ));
    content.timing_info = timing_info;
    content.mastering_display = display.map(|display| {
        let [red, green, blue] = display.display_primaries().map(|point| (point.x, point.y));
        let white = display.white_point();
        MasteringDisplay {
            primaries: [green, blue, red],
            white_point: (white.x, white.y),
            luminance_max: display.max_display_mastering_luminance(),
            luminance_min: display.min_display_mastering_luminance(),
        }
    });
    content.content_light_level = light_level.map(|level| ContentLightLevel {
        max_cll: level.max_content_light_level(),
        max_fall: level.max_frame_average_light_level(),
    });
    content
}

fn code_point(value: u32) -> u8 {
    u8::try_from(value).unwrap_or(ContentDescription::UNSPECIFIED)
}

/// The fields that the base class does not add.
fn output_caps(info: &gst_video::VideoInfo) -> gst::Caps {
    let bit_depth = info.comp_depth(0);
    let chroma_format = match info.format() {
        VideoFormat::Gray8 | VideoFormat::Gray10Le32 => "4:0:0",
        VideoFormat::I420 | VideoFormat::I42010le => "4:2:0",
        VideoFormat::Y42b | VideoFormat::I42210le => "4:2:2",
        _ => "4:4:4",
    };
    let mut caps = caps::units().build();
    for structure in caps.make_mut().iter_mut() {
        caps::set_samples(structure, bit_depth, chroma_format);
    }
    caps
}
