// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use crate::caps;
use gst::glib;
use gst::prelude::*;
use gst::subclass::prelude::*;
use gst_base::BaseParseFrameFlags;
use gst_base::prelude::*;
use gst_base::subclass::prelude::*;
use splot_parser::splot_core::headers::sequence::{BitDepthIdc, ChromaFormatIdc};
use splot_parser::splot_core::span::ByteOffset;
use splot_parser::splot_core::types::{EmbeddedLayerId, ExtendedLayerId};
use splot_parser::{Framing, FramingError, Parser, StreamInfo, TuFramer};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
    gst::DebugCategory::new(
        "splotparse",
        gst::DebugColorFlags::empty(),
        Some("Splot AV2 parser"),
    )
});

#[derive(Default)]
struct State {
    framer: TuFramer,
    parser: Parser,
    /// Whether each input buffer holds complete units.
    aligned: bool,
    /// Whether upstream gives segments in time. Then it also handles the seeks.
    is_timed: bool,
    /// The fields of the caps from upstream, which describe the stream where its syntax does not.
    upstream: Option<gst::Structure>,
    /// The layers with a frame since the last random access point.
    layers: Vec<(ExtendedLayerId, EmbeddedLayerId)>,
    /// The configuration of the stream when all its layers have the same one.
    info: Option<StreamInfo>,
    /// Whether the input before the next frame was discarded.
    is_interrupted: bool,
}

#[derive(Default)]
pub struct SplotParse {
    state: Mutex<State>,
}

#[glib::object_subclass]
impl ObjectSubclass for SplotParse {
    const NAME: &'static str = "GstSplotParse";
    type Type = super::SplotParse;
    type ParentType = gst_base::BaseParse;
}

impl ObjectImpl for SplotParse {}

impl GstObjectImpl for SplotParse {}

impl ElementImpl for SplotParse {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Splot AV2 parser",
                "Codec/Parser/Converter/Video",
                "Finds the temporal units of an AV2 stream",
                "Bartosz Tomczyk <bartekplus@gmail.com>",
            )
        });
        Some(&METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            let sink = caps::annexb()
                .field("alignment", gst::List::new(["none", "tu"]))
                .build();
            let src = caps::units().field("parsed", true).build();
            [
                ("sink", gst::PadDirection::Sink, sink),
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
}

/// A temporal unit at the start of the input.
struct Unit {
    len: usize,
    is_sync_point: bool,
}

impl BaseParseImpl for SplotParse {
    fn start(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = State::default();
        let parse = self.obj();
        // The order of the units is the coding order, so the base class cannot derive a
        // timestamp from the previous unit.
        // Before GStreamer 1.28 the base class resets these values at each stop.
        parse.set_infer_ts(false);
        parse.set_pts_interpolation(false);
        // In pull mode no event gives the caps, and the ranges of the base class have no alignment.
        let sink = parse.sink_pad();
        if sink.mode() == gst::PadMode::Pull {
            let caps = sink.peer_query_caps(None);
            let structure = caps.structure(0).filter(|_| caps.is_fixed());
            self.state().upstream = structure.map(ToOwned::to_owned);
        }
        Ok(())
    }

    fn set_sink_caps(&self, caps: &gst::Caps) -> Result<(), gst::LoggableError> {
        let structure = caps
            .structure(0)
            .ok_or_else(|| gst::loggable_error!(CAT, "The sink caps are empty"))?;
        let mut state = self.state();
        state.aligned = structure.get::<&str>("alignment") == Ok("tu");
        state.upstream = Some(structure.to_owned());
        Ok(())
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        match event.view() {
            gst::EventView::Segment(segment) => {
                self.state().is_timed = segment.segment().format() == gst::Format::Time;
            }
            gst::EventView::StreamStart(_) => {
                // The base class sends this event before the last unit of the stream before it.
                self.obj().drain();
                self.state().info = None;
            }
            // The base class keeps the size that a discarded unit needed.
            gst::EventView::FlushStop(_) => self.obj().set_min_frame_size(1),
            _ => {}
        }
        self.parent_sink_event(event)
    }

    /// Refuses a seek into a raw stream.
    ///
    /// Such a stream has no timestamps and no code that marks the start of a unit. Only the
    /// start of the stream has a known position.
    fn src_event(&self, event: gst::Event) -> bool {
        if let gst::EventView::Seek(seek) = event.view()
            && !self.state().is_timed
        {
            let (rate, _, start_type, start, _, _) = seek.get();
            let is_restart = rate > 0.0
                && start_type == gst::SeekType::Set
                && start == gst::GenericFormattedValue::from(gst::ClockTime::ZERO);
            if !is_restart {
                gst::debug!(CAT, imp = self, "A raw stream has only a seek to its start");
                return false;
            }
        }
        self.parent_src_event(event)
    }

    fn src_query(&self, query: &mut gst::QueryRef) -> bool {
        let is_timed = self.state().is_timed;
        if let gst::QueryViewMut::Seeking(seeking) = query.view_mut()
            && !is_timed
            && seeking.format() == gst::Format::Time
        {
            seeking.set(false, gst::ClockTime::ZERO, gst::ClockTime::NONE);
            return true;
        }
        self.parent_src_query(query)
    }

    fn handle_frame(
        &self,
        mut frame: gst_base::BaseParseFrame,
    ) -> Result<(gst::FlowSuccess, u32), gst::FlowError> {
        let parse = self.obj();
        let offset = frame.offset();
        let Some(buffer) = frame.buffer() else {
            return Ok((gst::FlowSuccess::Ok, 0));
        };
        let is_discont = buffer.flags().contains(gst::BufferFlags::DISCONT);
        let data = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
        let size = u32::try_from(data.len()).map_err(|_| gst::FlowError::Error)?;

        let mut state = self.state();
        // The base class does not set the flag when a new segment starts at the same offset.
        if frame.flags().contains(BaseParseFrameFlags::NEW_FRAME) || state.is_interrupted {
            state.is_interrupted = false;
            state.framer.reset(ByteOffset::new(offset));
            if is_discont {
                state.parser.reset();
                state.layers.clear();
            }
        }
        let ended = state.aligned || parse.is_draining();
        let unit = match state.framer.frame(&data, ended) {
            Ok(Framing::Unit { len }) => state.parse_unit(&data[..len], offset),
            Ok(Framing::NeedMore { len }) => {
                let len = u32::try_from(len).map_err(|_| gst::FlowError::Error)?;
                drop(state);
                parse.set_min_frame_size(len);
                return Ok((gst::FlowSuccess::Ok, 0));
            }
            Ok(Framing::End) => return Ok((gst::FlowSuccess::Ok, size)),
            Err(error @ FramingError::Truncated { .. }) if !state.aligned => {
                state.is_interrupted = true;
                drop(state);
                parse.set_min_frame_size(1);
                gst::element_imp_warning!(
                    self,
                    gst::StreamError::Decode,
                    ("The stream ends inside a temporal unit."),
                    ["{size} bytes at byte {offset} are discarded: {error}"]
                );
                return Ok((gst::FlowSuccess::Ok, size));
            }
            Err(error) => {
                drop(state);
                gst::element_imp_error!(
                    self,
                    gst::StreamError::Decode,
                    ("The AV2 stream is malformed."),
                    ["Temporal unit at byte {offset}: {error}"]
                );
                return Err(gst::FlowError::Error);
            }
        };
        let caps = state.source_caps();
        drop(state);
        drop(data);

        gst::log!(
            CAT,
            imp = self,
            "Unit at byte {offset}: {} bytes, sync point: {}",
            unit.len,
            unit.is_sync_point
        );
        if parse.src_pad().current_caps().as_ref() != Some(&caps) {
            gst::info!(CAT, imp = self, "The caps are now {caps}");
            parse.src_pad().push_event(gst::event::Caps::new(&caps));
        }
        if let Some(buffer) = frame.buffer_mut() {
            if unit.is_sync_point {
                buffer.unset_flags(gst::BufferFlags::DELTA_UNIT);
            } else {
                buffer.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
            if unit.len < buffer.size() {
                // The base class derives the next decoding timestamp from the duration.
                buffer.set_duration(gst::ClockTime::NONE);
            }
        }
        parse.set_min_frame_size(1);
        let len = u32::try_from(unit.len).map_err(|_| gst::FlowError::Error)?;
        parse.finish_frame(frame, len).map(|flow| (flow, 0))
    }
}

impl SplotParse {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn parse_unit(&mut self, data: &[u8], offset: u64) -> Unit {
        let mut layers = Vec::new();
        for (obu, facts) in self
            .parser
            .obus(data, ByteOffset::new(offset))
            .map_while(Result::ok)
        {
            let header = &obu.header;
            if facts.frame.is_some() {
                layers.push((header.extended_layer_id, header.embedded_layer_id));
            }
        }
        let is_sync_point = super::is_sync_point(&self.parser.end_temporal_unit());
        if is_sync_point {
            self.layers.clear();
        }
        for layer in layers {
            if !self.layers.contains(&layer) {
                self.layers.push(layer);
            }
        }
        let mut infos = self
            .layers
            .iter()
            .map(|&(x, m)| self.parser.stream_info(x, m));
        // After a discontinuity the old description applies up to the next sequence header.
        if let Some(Some(first)) = infos.next() {
            let is_common = infos.all(|info| info == Some(first));
            self.info = is_common.then_some(*first);
        }
        Unit {
            len: data.len(),
            is_sync_point,
        }
    }

    fn source_caps(&self) -> gst::Caps {
        let mut structure = self
            .upstream
            .clone()
            .unwrap_or_else(|| gst::Structure::new_empty(caps::MEDIA_TYPE));
        structure.set("stream-format", "annexb");
        structure.set("alignment", "tu");
        structure.set("parsed", true);
        if let Some(info) = &self.info {
            describe(info, &mut structure);
        }
        gst::Caps::builder_full().structure(structure).build()
    }
}

/// Sets the fields that the stream specifies. The other fields keep the value from upstream.
fn describe(info: &StreamInfo, structure: &mut gst::StructureRef) {
    if let Some((width, height)) = info.visible_size()
        && let (Ok(width), Ok(height)) = (i32::try_from(width), i32::try_from(height))
    {
        structure.set("width", width);
        structure.set("height", height);
    }
    let bit_depth: u32 = match info.bit_depth {
        BitDepthIdc::Eight => 8,
        BitDepthIdc::Ten => 10,
    };
    let chroma_format = match info.chroma_format {
        ChromaFormatIdc::Monochrome => "4:0:0",
        ChromaFormatIdc::Yuv420 => "4:2:0",
        ChromaFormatIdc::Yuv422 => "4:2:2",
        ChromaFormatIdc::Yuv444 => "4:4:4",
    };
    caps::set_samples(structure, bit_depth, chroma_format);
    if let Some((width, height)) = info.aspect_ratio.and_then(|ratio| ratio.derived_sar())
        && let Some(ratio) = caps::fraction(width.into(), height.into())
    {
        structure.set("pixel-aspect-ratio", ratio);
    }
    if let Some(color) = info.color {
        let points = color.code_points;
        if let Some(colorimetry) = caps::colorimetry(
            points.color_primaries,
            points.transfer_characteristics,
            points.matrix_coefficients,
            color.full_range,
        ) {
            structure.set("colorimetry", colorimetry.to_string());
        }
    }
    if let Some(site) = info
        .chroma_sample_position
        .and_then(|position| caps::chroma_site(position.top))
    {
        structure.set("chroma-site", site.to_str());
    }
    // The container knows the rate of the pictures that it stores.
    if !structure.has_field("framerate")
        && let Some(timing) = info.timing.filter(|timing| timing.equal_picture_interval)
        && let Some(rate) = caps::frame_rate(
            timing.num_units_in_display_tick,
            timing.time_scale,
            timing.num_ticks_per_picture_minus_1,
        )
    {
        structure.set("framerate", rate);
    }
}
