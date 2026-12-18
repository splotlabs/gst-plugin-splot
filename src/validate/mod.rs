// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotvalidate`: checks an AV2 stream against the specification and passes it on unchanged.
//!
//! The element posts these element messages:
//!
//! `splot-diagnostic`, for each finding:
//! - `rule-id` (string): the stable name of the rule.
//! - `severity` (string): `error`, `warning` or `info`.
//! - `spec-section` (string, optional): the section of the AV2 specification.
//! - `byte-offset` (uint64, optional): the position in bytes from the first byte that the element
//!   got after the start or the last flush.
//! - `bit-offset` (uint, optional): the bit in that byte, from 0 for the most significant one.
//! - `message` (string): the description.
//!
//! `splot-validation`, at the end of the stream and before an error from `fail-on-error`:
//! - `completion` (string): `end-of-stream` or `failed`.
//! - `acceptable` (boolean): the verdict for the `strict` property.
//! - `errors`, `warnings`, `info` (uint64): the number of findings, with the omitted ones.
//! - `omitted` (uint64): the number of findings above `max-diagnostics`.
//! - `checked-obus`, `malformed-units` (uint64): the number of checked OBUs and of units with a
//!   damaged structure.
//! - `checked-bytes` (uint64): the end position of the last checked OBU.

use gst::glib;
use gst::prelude::*;

mod imp;

glib::wrapper! {
    pub struct SplotValidate(ObjectSubclass<imp::SplotValidate>)
        @extends gst_base::BaseTransform, gst::Element, gst::Object;
}

pub(crate) fn register(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    gst::Element::register(
        Some(plugin),
        "splotvalidate",
        gst::Rank::NONE,
        SplotValidate::static_type(),
    )
}
