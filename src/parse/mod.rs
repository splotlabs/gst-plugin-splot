// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotparse`: finds the temporal units of an AV2 stream and describes them in the caps.

use gst::glib;
use gst::prelude::*;

mod imp;

glib::wrapper! {
    pub struct SplotParse(ObjectSubclass<imp::SplotParse>)
        @extends gst_base::BaseParse, gst::Element, gst::Object;
}

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    gst::Element::register(
        Some(plugin),
        "splotparse",
        gst::Rank::PRIMARY,
        SplotParse::static_type(),
    )
}

/// Whether a decoder can start at the unit of `facts`. A start at an access point with a missing
/// or unknown object can fail.
pub(crate) fn is_sync_point(facts: &splot_parser::UnitFacts) -> bool {
    let access = &facts.random_access;
    !access.is_empty() && access.iter().all(|a| a.is_sufficient() == Some(true))
}
