// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotdec`: decodes complete AV2 temporal units.

use gst::glib;
use gst::prelude::*;

mod imp;

glib::wrapper! {
    pub struct SplotDec(ObjectSubclass<imp::SplotDec>)
        @extends gst_video::VideoDecoder, gst::Element, gst::Object;
}

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    gst::Element::register(
        Some(plugin),
        "splotdec",
        gst::Rank::PRIMARY,
        SplotDec::static_type(),
    )
}
