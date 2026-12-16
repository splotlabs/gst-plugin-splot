// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Finds raw AV2 streams and IVF files with AV2 video by their content.

use crate::caps;
use gst::glib;
use splot_parser::Parser;
use splot_parser::splot_core::ivf::is_ivf;
use splot_parser::splot_core::obu::ObuPayload;
use splot_parser::splot_core::span::ByteOffset;
use splot_parser::splot_core::types::ObuType;

/// The sequence header of a stream is near its start. A larger prefix does not find more streams.
const MAX_PROBE_BYTES: u32 = 4096;

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    let file = caps::ivf();
    gst::TypeFind::register(
        Some(plugin),
        "splot_av2_ivf",
        gst::Rank::PRIMARY,
        Some("ivf"),
        Some(&file.clone()),
        move |typefind| {
            let is_av2 = typefind
                .peek(0, 12)
                .is_some_and(|start| is_ivf(start) && start.ends_with(caps::IVF_FOURCC));
            if is_av2 {
                // The typefinder of GStreamer finds an IVF file of any codec.
                typefind.suggest(gst::TypeFindProbability::Maximum, &file);
            }
        },
    )?;
    let stream = caps::byte_stream().build();
    gst::TypeFind::register(
        Some(plugin),
        "splot_av2",
        gst::Rank::PRIMARY,
        Some("av2,obu"),
        Some(&stream.clone()),
        move |typefind| {
            let mut size = typefind.length().map_or(MAX_PROBE_BYTES, |length| {
                u32::try_from(length).map_or(MAX_PROBE_BYTES, |length| length.min(MAX_PROBE_BYTES))
            });
            while size > 0 {
                if let Some(prefix) = typefind.peek(0, size) {
                    if starts_av2(prefix) {
                        typefind.suggest(gst::TypeFindProbability::Likely, &stream);
                    }
                    return;
                }
                size /= 2;
            }
        },
    )
}

/// Whether `prefix` starts with a temporal delimiter and then has a valid sequence header.
///
/// All OBUs up to the sequence header must also be valid. The two bytes of a delimiter alone
/// occur in other formats.
fn starts_av2(prefix: &[u8]) -> bool {
    let mut parser = Parser::new();
    let mut obus = parser
        .obus(prefix, ByteOffset::new(0))
        .map_while(Result::ok);
    let is_valid = |payload: &ObuPayload<'_>| matches!(payload.tail, None | Some(Ok(())));
    let Some((first, facts)) = obus.next() else {
        return false;
    };
    if first.header.obu_type != ObuType::TemporalDelimiter || facts.payload.is_err() {
        return false;
    }
    for (obu, facts) in obus {
        let Ok(payload) = &facts.payload else {
            return false;
        };
        if !is_valid(payload) || obu.header.obu_type.is_frame_bearing() {
            return false;
        }
        if obu.header.obu_type == ObuType::SequenceHeader {
            return facts.sequence.is_some();
        }
    }
    false
}
