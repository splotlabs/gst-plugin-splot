// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! GStreamer elements for AV2 video, built on Splot.
//!
//! The plugin has the name `splot`. A pipeline loads it from the shared library `gstsplot`. An
//! application that links this crate registers the same elements with
//! [`plugin_register_static`].

#[cfg(not(any(
    feature = "parser",
    feature = "decoder",
    feature = "encoder",
    feature = "validator"
)))]
compile_error!("Select at least one feature. A plugin without elements has no use.");

mod caps;
#[cfg(feature = "decoder")]
mod dec;
#[cfg(feature = "encoder")]
mod enc;
#[cfg(feature = "parser")]
mod ivfparse;
#[cfg(feature = "parser")]
mod parse;
#[cfg(feature = "parser")]
mod typefind;
#[cfg(feature = "validator")]
mod validate;

use gst::glib;

fn plugin_init(plugin: &gst::Plugin) -> Result<(), glib::BoolError> {
    #[cfg(feature = "parser")]
    {
        typefind::register(plugin)?;
        parse::register(plugin)?;
        ivfparse::register(plugin)?;
    }
    #[cfg(feature = "decoder")]
    dec::register(plugin)?;
    #[cfg(feature = "encoder")]
    enc::register(plugin)?;
    #[cfg(feature = "validator")]
    validate::register(plugin)?;
    Ok(())
}

gst::plugin_define!(
    splot,
    env!("CARGO_PKG_DESCRIPTION"),
    plugin_init,
    concat!(env!("CARGO_PKG_VERSION"), "-", env!("COMMIT_ID")),
    "Proprietary",
    env!("CARGO_PKG_NAME"),
    env!("CARGO_PKG_NAME"),
    env!("CARGO_PKG_REPOSITORY"),
    env!("BUILD_REL_DATE")
);
