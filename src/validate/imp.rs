// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use crate::caps;
use gst::glib;
use gst::prelude::*;
use gst::subclass::prelude::*;
use gst_base::subclass::BaseTransformMode;
use gst_base::subclass::prelude::*;
use splot_validate::splot_parser::splot_core::span::ByteOffset;
use splot_validate::{
    Diagnostic, DiagnosticCounts, Severity, ValidationCoverage, ValidationOptions,
    ValidationSession,
};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
    gst::DebugCategory::new(
        "splotvalidate",
        gst::DebugColorFlags::empty(),
        Some("Splot AV2 validator"),
    )
});

#[derive(Debug, Clone, Copy)]
struct Settings {
    strict: bool,
    fail_on_error: bool,
    max_diagnostics: u32,
    post_messages: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            strict: false,
            fail_on_error: false,
            max_diagnostics: 100,
            post_messages: true,
        }
    }
}

struct State {
    settings: Settings,
    session: ValidationSession,
    /// The totals before the last discontinuity.
    earlier: (DiagnosticCounts, ValidationCoverage),
    /// The number of bytes in the stream.
    offset: u64,
    /// The number of findings that are not omitted.
    reported: usize,
    has_failed: bool,
}

#[derive(Default)]
pub struct SplotValidate {
    settings: Mutex<Settings>,
    state: Mutex<Option<State>>,
}

#[glib::object_subclass]
impl ObjectSubclass for SplotValidate {
    const NAME: &'static str = "GstSplotValidate";
    type Type = super::SplotValidate;
    type ParentType = gst_base::BaseTransform;
}

impl ObjectImpl for SplotValidate {
    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
            let defaults = Settings::default();
            let flag = |name, nick, blurb, default| {
                glib::ParamSpecBoolean::builder(name)
                    .nick(nick)
                    .blurb(blurb)
                    .default_value(default)
                    .mutable_ready()
                    .build()
            };
            vec![
                flag(
                    "strict",
                    "Strict",
                    "A warning makes the stream not acceptable, as an error does",
                    defaults.strict,
                ),
                flag(
                    "fail-on-error",
                    "Fail on error",
                    "Stop with an error at the first finding that makes the stream not acceptable",
                    defaults.fail_on_error,
                ),
                glib::ParamSpecUInt::builder("max-diagnostics")
                    .nick("Maximum number of diagnostics")
                    .blurb(
                        "Maximum number of findings to report for one stream. \
                         The totals also include the omitted ones",
                    )
                    .default_value(defaults.max_diagnostics)
                    .mutable_ready()
                    .build(),
                flag(
                    "post-messages",
                    "Post messages",
                    "Post the findings and the totals on the bus. \
                     The debug log always has them",
                    defaults.post_messages,
                ),
            ]
        });
        &PROPERTIES
    }

    fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
        let mut settings = self.settings();
        if pspec.name() == "max-diagnostics" {
            if let Ok(value) = value.get() {
                settings.max_diagnostics = value;
            }
            return;
        }
        let Ok(value) = value.get() else { return };
        match pspec.name() {
            "strict" => settings.strict = value,
            "fail-on-error" => settings.fail_on_error = value,
            _ => settings.post_messages = value,
        }
    }

    fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        let settings = self.settings();
        match pspec.name() {
            "strict" => settings.strict.to_value(),
            "fail-on-error" => settings.fail_on_error.to_value(),
            "max-diagnostics" => settings.max_diagnostics.to_value(),
            _ => settings.post_messages.to_value(),
        }
    }
}

impl GstObjectImpl for SplotValidate {}

impl ElementImpl for SplotValidate {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Splot AV2 validator",
                "Filter/Analyzer/Video",
                "Checks an AV2 stream against the specification and passes it on unchanged",
                "Bartosz Tomczyk <bartekplus@gmail.com>",
            )
        });
        Some(&METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            [
                ("sink", gst::PadDirection::Sink),
                ("src", gst::PadDirection::Src),
            ]
            .into_iter()
            .filter_map(|(name, direction)| {
                let caps = caps::units().build();
                gst::PadTemplate::new(name, direction, gst::PadPresence::Always, &caps).ok()
            })
            .collect()
        });
        &TEMPLATES
    }
}

impl BaseTransformImpl for SplotValidate {
    const MODE: BaseTransformMode = BaseTransformMode::AlwaysInPlace;
    const PASSTHROUGH_ON_SAME_CAPS: bool = true;
    const TRANSFORM_IP_ON_PASSTHROUGH: bool = true;

    fn start(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = Some(State::new(*self.settings()));
        Ok(())
    }

    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = None;
        Ok(())
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        match event.type_() {
            // A stream that follows without an end of stream also ends the previous one.
            gst::EventType::Eos | gst::EventType::SegmentDone | gst::EventType::StreamStart => {
                self.finish();
            }
            gst::EventType::FlushStop => self.reset(),
            _ => {}
        }
        self.parent_sink_event(event)
    }

    fn transform_ip_passthrough(
        &self,
        buffer: &gst::Buffer,
    ) -> Result<gst::FlowSuccess, gst::FlowError> {
        let data = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
        let (findings, failure) = {
            let mut state = self.state();
            let state = state.as_mut().ok_or(gst::FlowError::Flushing)?;
            if state.has_failed {
                return Err(gst::FlowError::Error);
            }
            if buffer.flags().contains(gst::BufferFlags::DISCONT) {
                state.earlier = state.sums();
                state.session.reset();
            }
            let offset = ByteOffset::new(state.offset);
            if let Err(error) = state.session.check_unit(&data, offset) {
                gst::debug!(CAT, imp = self, "Buffer at byte {offset}: {error}");
            }
            state.offset += data.len() as u64;
            let result = (state.take_findings(), state.failure());
            state.has_failed = result.1.is_some();
            result
        };
        self.report(&findings);
        match failure {
            Some(totals) => {
                self.fail(totals);
                Err(gst::FlowError::Error)
            }
            None => Ok(gst::FlowSuccess::Ok),
        }
    }
}

impl SplotValidate {
    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> MutexGuard<'_, Option<State>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops the incomplete stream without the checks for its end.
    fn reset(&self) {
        if let Some(state) = self.state().as_mut() {
            *state = State::new(state.settings);
        }
    }

    /// Runs the checks for the end of the stream and reports the totals.
    fn finish(&self) {
        let (findings, failure, totals) = {
            let mut guard = self.state();
            let is_open = |state: &&mut State| state.offset > 0 && !state.has_failed;
            let Some(state) = guard.as_mut().filter(is_open) else {
                return;
            };
            state.session.finish();
            let result = (
                state.take_findings(),
                state.failure(),
                state.totals("end-of-stream"),
            );
            *state = State::new(state.settings);
            state.has_failed = result.1.is_some();
            result
        };
        self.report(&findings);
        match failure {
            Some(totals) => self.fail(totals),
            None => self.post(totals),
        }
    }

    fn report(&self, findings: &[Diagnostic]) {
        for finding in findings {
            let offset = finding.byte_offset.map(ByteOffset::get);
            let bit = finding.bit_offset.map(|bit| u32::from(bit.get()));
            let structure = gst::Structure::builder("splot-diagnostic")
                .field("rule-id", &finding.rule_id)
                .field(
                    "severity",
                    match finding.severity {
                        Severity::Error => "error",
                        Severity::Warning => "warning",
                        Severity::Info => "info",
                    },
                )
                .field_if_some("spec-section", finding.spec_section.as_ref())
                .field_if_some("byte-offset", offset)
                .field_if_some("bit-offset", bit)
                .field("message", &finding.message)
                .build();
            self.post(structure);
        }
    }

    fn fail(&self, totals: gst::Structure) {
        self.post(totals);
        gst::element_imp_error!(
            self,
            gst::StreamError::Format,
            ("The AV2 stream does not conform to the specification.")
        );
    }

    fn post(&self, structure: gst::Structure) {
        gst::info!(CAT, imp = self, "{structure}");
        if self.settings().post_messages {
            let obj = self.obj();
            let message = gst::message::Element::builder(structure).src(&*obj).build();
            // A bus that is flushing takes no messages.
            let _ = obj.post_message(message);
        }
    }
}

impl State {
    fn new(settings: Settings) -> Self {
        let limit = usize::try_from(settings.max_diagnostics).unwrap_or(usize::MAX);
        Self {
            settings,
            session: ValidationSession::new(ValidationOptions::default(), limit),
            earlier: Default::default(),
            offset: 0,
            reported: 0,
            has_failed: false,
        }
    }

    fn sums(&self) -> (DiagnosticCounts, ValidationCoverage) {
        let (mut counts, mut coverage) = self.earlier;
        let (new_counts, new_coverage) = (self.session.counts(), self.session.coverage());
        counts.errors += new_counts.errors;
        counts.warnings += new_counts.warnings;
        counts.info += new_counts.info;
        coverage.checked_obus += new_coverage.checked_obus;
        coverage.malformed_units += new_coverage.malformed_units;
        let end = new_coverage.last_checked_obu_end;
        coverage.last_checked_obu_end = end.or(coverage.last_checked_obu_end);
        (counts, coverage)
    }

    /// The new findings, up to the limit for the stream.
    fn take_findings(&mut self) -> Vec<Diagnostic> {
        let mut findings = self.session.take_findings();
        let limit = usize::try_from(self.settings.max_diagnostics).unwrap_or(usize::MAX);
        findings.truncate(limit - self.reported);
        self.reported += findings.len();
        findings
    }

    /// The totals when the stream must fail.
    fn failure(&self) -> Option<gst::Structure> {
        let is_acceptable = self.sums().0.is_acceptable(self.settings.strict);
        (self.settings.fail_on_error && !is_acceptable).then(|| self.totals("failed"))
    }

    fn totals(&self, completion: &str) -> gst::Structure {
        let (counts, coverage) = self.sums();
        let all = counts.errors + counts.warnings + counts.info;
        let checked_bytes = coverage.last_checked_obu_end.map_or(0, ByteOffset::get);
        gst::Structure::builder("splot-validation")
            .field("completion", completion)
            .field("acceptable", counts.is_acceptable(self.settings.strict))
            .field("errors", counts.errors as u64)
            .field("warnings", counts.warnings as u64)
            .field("info", counts.info as u64)
            .field("omitted", (all - self.reported) as u64)
            .field("checked-obus", coverage.checked_obus)
            .field("checked-bytes", checked_bytes)
            .field("malformed-units", coverage.malformed_units)
            .build()
    }
}
