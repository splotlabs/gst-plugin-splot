// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotivfparse`: reads the records of an IVF file with an AV2 stream.
//!
//! The `ivfparse` element of `GStreamer` reads the IVF files of other codecs, and refuses the
//! FourCC `AV02`. Remove this element and its typefinder when the oldest supported `GStreamer`
//! release reads that FourCC.

use gst::glib;
use gst::prelude::*;

mod imp;

glib::wrapper! {
    pub struct SplotIvfParse(ObjectSubclass<imp::SplotIvfParse>)
        @extends gst_base::BaseParse, gst::Element, gst::Object;
}

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    gst::Element::register(
        Some(plugin),
        "splotivfparse",
        gst::Rank::PRIMARY,
        SplotIvfParse::static_type(),
    )
}
