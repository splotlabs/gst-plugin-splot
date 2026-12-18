// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotenc`: encodes raw video into AV2, one temporal unit for each picture.

use gst::glib;
use gst::prelude::*;

mod imp;

glib::wrapper! {
    pub struct SplotEnc(ObjectSubclass<imp::SplotEnc>)
        @extends gst_video::VideoEncoder, gst::Element, gst::Object,
        @implements gst::Preset;
}

/// How the encoder selects the quantizer of each picture.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, glib::Enum)]
#[repr(u32)]
#[enum_type(name = "GstSplotEncRateControl")]
pub enum RateControl {
    #[enum_value(name = "The quantizer of qp for each picture", nick = "constant-qp")]
    ConstantQp,
    #[default]
    #[enum_value(name = "The constant quality of crf", nick = "crf")]
    Crf,
    #[enum_value(
        name = "The constant quality of crf, below bitrate",
        nick = "capped-crf"
    )]
    CappedCrf,
    #[enum_value(name = "Variable bitrate with the average of bitrate", nick = "vbr")]
    Vbr,
    #[enum_value(name = "Constant bitrate of bitrate", nick = "cbr")]
    Cbr,
}

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    gst::Element::register(
        Some(plugin),
        "splotenc",
        gst::Rank::PRIMARY,
        SplotEnc::static_type(),
    )
}
