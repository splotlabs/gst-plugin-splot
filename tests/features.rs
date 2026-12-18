// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Each feature registers its elements and no others.

#![allow(clippy::unwrap_used)]

use gst::prelude::*;

/// A library of this plugin that is installed on the computer has a file name.
fn is_static(feature: &impl IsA<gst::PluginFeature>) -> bool {
    let plugin = feature.plugin();
    plugin.is_some_and(|plugin| plugin.filename().is_none())
}

#[test]
fn the_plugin_has_the_elements_of_its_features() {
    gst::init().unwrap();
    gstsplot::plugin_register_static().unwrap();
    for (element, is_expected) in [
        ("splotparse", cfg!(feature = "parser")),
        ("splotivfparse", cfg!(feature = "parser")),
        ("splotdec", cfg!(feature = "decoder")),
        ("splotenc", cfg!(feature = "encoder")),
        ("splotvalidate", cfg!(feature = "validator")),
    ] {
        let factory = gst::ElementFactory::find(element);
        let is_present = factory.as_ref().is_some_and(is_static);
        assert_eq!(is_present, is_expected, "{element}");
        assert!(!is_expected || gst::ElementFactory::make(element).build().is_ok());
    }
    let typefinders = gst::TypeFindFactory::factories();
    let count = typefinders
        .iter()
        .filter(|t| t.name().starts_with("splot_av2") && is_static(*t))
        .count();
    assert_eq!(count, if cfg!(feature = "parser") { 2 } else { 0 });
}
