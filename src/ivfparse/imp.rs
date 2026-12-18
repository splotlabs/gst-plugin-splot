// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use crate::{caps, parse};
use gst::glib;
use gst::prelude::*;
use gst::subclass::prelude::*;
use gst_base::prelude::*;
use gst_base::subclass::prelude::*;
use splot_parser::splot_core::ivf::{
    IVF_FRAME_HEADER_SIZE, IVF_HEADER_SIZE, IvfError, IvfHeader, is_ivf, parse_ivf_header,
};
use splot_parser::splot_core::span::ByteOffset;
use splot_parser::splot_core::stream_reader::DEFAULT_MAX_UNIT_BYTES;
use splot_parser::{Framing, Parser, TuFramer};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
    gst::DebugCategory::new(
        "splotivfparse",
        gst::DebugColorFlags::empty(),
        Some("Splot IVF parser"),
    )
});

/// A time base of this rate or a faster one is the unit of a clock and not the duration of a
/// picture.
const CLOCK_RATE: u64 = 1000;

#[derive(Default)]
struct State {
    header: Option<IvfHeader>,
    parser: Parser,
}

#[derive(Default)]
pub struct SplotIvfParse {
    state: Mutex<State>,
}

#[glib::object_subclass]
impl ObjectSubclass for SplotIvfParse {
    const NAME: &'static str = "GstSplotIvfParse";
    type Type = super::SplotIvfParse;
    type ParentType = gst_base::BaseParse;
}

impl ObjectImpl for SplotIvfParse {}

impl GstObjectImpl for SplotIvfParse {}

impl ElementImpl for SplotIvfParse {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Splot IVF parser",
                "Codec/Demuxer",
                "Reads an AV2 stream from an IVF file",
                "Bartosz Tomczyk <bartekplus@gmail.com>",
            )
        });
        Some(&METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            [
                ("sink", gst::PadDirection::Sink, caps::ivf()),
                ("src", gst::PadDirection::Src, caps::byte_stream().build()),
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

impl BaseParseImpl for SplotIvfParse {
    fn start(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = State::default();
        let parse = self.obj();
        // Each record has its timestamp, and the records are in coding order.
        // Before GStreamer 1.28 the base class resets these values at each stop.
        parse.set_infer_ts(false);
        parse.set_pts_interpolation(false);
        parse.set_min_frame_size(IVF_HEADER_SIZE.into());
        Ok(())
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        // The base class keeps the size that a discarded record needed.
        if event.type_() == gst::EventType::FlushStop {
            self.obj().set_min_frame_size(1);
        }
        self.parent_sink_event(event)
    }

    /// Makes each seek start at a record that the base class knows.
    ///
    /// Without this flag the base class estimates a byte position, and nothing in an IVF file
    /// marks the start of a record.
    ///
    /// shortcut: a seek past the last known keyframe decodes from there. Scan the record headers
    /// if that becomes too slow for long files.
    fn src_event(&self, event: gst::Event) -> bool {
        let gst::EventView::Seek(seek) = event.view() else {
            return self.parent_src_event(event);
        };
        let (rate, flags, start_type, start, stop_type, stop) = seek.get();
        if rate < 0.0 {
            gst::debug!(CAT, imp = self, "The records are readable only forward");
            return false;
        }
        let seek = gst::event::Seek::builder(
            rate,
            flags | gst::SeekFlags::ACCURATE,
            start_type,
            start,
            stop_type,
            stop,
        );
        self.parent_src_event(seek.seqnum(event.seqnum()).build())
    }

    fn handle_frame(
        &self,
        frame: gst_base::BaseParseFrame,
    ) -> Result<(gst::FlowSuccess, u32), gst::FlowError> {
        let offset = frame.offset();
        let Some(buffer) = frame.buffer() else {
            return Ok((gst::FlowSuccess::Ok, 0));
        };
        let is_discont = buffer.flags().contains(gst::BufferFlags::DISCONT);
        let data = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
        // The signature is larger than the maximum size of a record.
        let header = self.state().header.filter(|_| !is_ivf(&data));
        let Some(header) = header else {
            return self.read_header(&data, offset);
        };

        let Some((prefix, payload)) = data.split_first_chunk::<IVF_FRAME_HEADER_SIZE>() else {
            return self.need(offset, data.len(), IVF_FRAME_HEADER_SIZE);
        };
        let [s0, s1, s2, s3, pts @ ..] = *prefix;
        let size = u32::from_le_bytes([s0, s1, s2, s3]) as usize;
        if size > DEFAULT_MAX_UNIT_BYTES {
            return self.fail(offset, &format!("a record has the size {size}"));
        }
        let len = IVF_FRAME_HEADER_SIZE + size;
        let Some(payload) = payload.get(..size) else {
            return self.need(offset, data.len(), len);
        };
        let consumed = u32::try_from(len).map_err(|_| gst::FlowError::Error)?;
        self.obj().set_min_frame_size(1);
        if payload.is_empty() {
            return Ok((gst::FlowSuccess::Ok, consumed));
        }

        let is_sync_point = {
            let mut state = self.state();
            if is_discont {
                state.parser.reset();
            }
            state.starts_at_sync_point(payload, offset + IVF_FRAME_HEADER_SIZE as u64)
        };
        let mut output = buffer
            .copy_region(gst::BufferCopyFlags::MEMORY, IVF_FRAME_HEADER_SIZE..len)
            .map_err(|_| gst::FlowError::Error)?;
        drop(data);
        if let Some(output) = output.get_mut() {
            output.set_offset(offset + IVF_FRAME_HEADER_SIZE as u64);
            output.set_pts(timestamp(&header, u64::from_le_bytes(pts)));
            if is_discont {
                output.set_flags(gst::BufferFlags::DISCONT);
            }
            if !is_sync_point {
                output.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
        }
        let mut frame = frame;
        frame.set_output_buffer(output);
        let flow = self.obj().finish_frame(frame, consumed)?;
        Ok((flow, 0))
    }
}

impl SplotIvfParse {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_header(
        &self,
        data: &[u8],
        offset: u64,
    ) -> Result<(gst::FlowSuccess, u32), gst::FlowError> {
        let parse = self.obj();
        let header = match parse_ivf_header(data) {
            Ok(header) => header,
            Err(IvfError::TruncatedHeader { needed, .. }) if !parse.is_draining() => {
                return self.need(offset, data.len(), data.len() + needed);
            }
            Err(error) => return self.fail(offset, &error.to_string()),
        };
        if header.fourcc != *caps::IVF_FOURCC {
            let fourcc = header.fourcc.escape_ascii();
            return self.fail(offset, &format!("the FourCC is `{fourcc}` and not `AV02`"));
        }
        gst::info!(CAT, imp = self, "{header:?}");

        let mut stream = caps::byte_stream();
        if header.width > 0 && header.height > 0 {
            stream = stream
                .field("width", i32::from(header.width))
                .field("height", i32::from(header.height));
        }
        let rate = frame_rate(&header);
        if let Some(rate) = rate {
            stream = stream.field("framerate", rate);
        }
        let duration = rate
            .filter(|_| header.frame_count > 0)
            .and_then(|_| timestamp(&header, header.frame_count.into()));
        // Without a duration, the base class estimates it again after 50 records, as it does by
        // default.
        parse.set_duration(duration, 50);
        let stream = stream.build();
        if parse.src_pad().current_caps().as_ref() != Some(&stream) {
            parse.src_pad().push_event(gst::event::Caps::new(&stream));
        }
        parse.set_min_frame_size(1);
        let len = header.header_len.into();
        self.state().header = Some(header);
        Ok((gst::FlowSuccess::Ok, len))
    }

    /// Asks for `needed` bytes from `offset`, or drops the last `available` bytes of the file.
    fn need(
        &self,
        offset: u64,
        available: usize,
        needed: usize,
    ) -> Result<(gst::FlowSuccess, u32), gst::FlowError> {
        let parse = self.obj();
        if parse.is_draining() {
            gst::element_imp_warning!(
                self,
                gst::StreamError::Demux,
                ("The IVF file ends inside a record."),
                ["{available} of {needed} bytes at byte {offset} are discarded"]
            );
            parse.set_min_frame_size(1);
            let available = u32::try_from(available).map_err(|_| gst::FlowError::Error)?;
            return Ok((gst::FlowSuccess::Ok, available));
        }
        parse.set_min_frame_size(u32::try_from(needed).map_err(|_| gst::FlowError::Error)?);
        Ok((gst::FlowSuccess::Ok, 0))
    }

    fn fail(&self, offset: u64, reason: &str) -> Result<(gst::FlowSuccess, u32), gst::FlowError> {
        gst::element_imp_error!(
            self,
            gst::StreamError::Demux,
            ("The stream is not a valid IVF file with AV2 video."),
            ["At byte {offset}: {reason}"]
        );
        Err(gst::FlowError::Error)
    }
}

impl State {
    /// Whether the decoder can start at the first unit of a record.
    fn starts_at_sync_point(&mut self, payload: &[u8], offset: u64) -> bool {
        let mut first = None;
        let mut start = 0;
        let mut framer = TuFramer::default();
        while let Ok(Framing::Unit { len }) = framer.frame(&payload[start..], true) {
            let position = ByteOffset::new(offset + start as u64);
            let unit = &payload[start..start + len];
            self.parser.obus(unit, position).for_each(drop);
            let facts = self.parser.end_temporal_unit();
            first.get_or_insert(parse::is_sync_point(&facts));
            start += len;
        }
        first.unwrap_or(false)
    }
}

/// `ticks` of the time base of the file. `None` when the time base is not valid.
fn timestamp(header: &IvfHeader, ticks: u64) -> Option<gst::ClockTime> {
    if header.timebase_numerator == 0 || header.timebase_denominator == 0 {
        return None;
    }
    let numerator = gst::ClockTime::from_seconds(header.timebase_numerator.into());
    numerator.mul_div_floor(ticks, header.timebase_denominator.into())
}

/// The frame rate when the time base is the duration of one picture.
fn frame_rate(header: &IvfHeader) -> Option<gst::Fraction> {
    let scale = u64::from(header.timebase_numerator);
    let rate = u64::from(header.timebase_denominator);
    (rate < scale * CLOCK_RATE)
        .then(|| caps::fraction(rate, scale))
        .flatten()
}
