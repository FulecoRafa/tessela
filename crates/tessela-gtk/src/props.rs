//! Reading a node's props.

use serde_json::Value;
use tessela_view::Tone;
use tessela_view::patch::Retained;
use tessela_view::styled::{self, Length};

pub(crate) fn str_of<'a>(r: &'a Retained, k: &str) -> Option<&'a str> {
    r.props.get(k).and_then(Value::as_str)
}

pub(crate) fn f32_of(r: &Retained, k: &str) -> Option<f32> {
    r.props.get(k).and_then(Value::as_f64).map(|v| v as f32)
}

pub(crate) fn bool_of(r: &Retained, k: &str) -> bool {
    r.props.get(k).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn length_of(r: &Retained, k: &str) -> Option<Length> {
    r.props.get(k).and_then(Length::parse)
}

/// `[top, right, bottom, left]` of a sides prop (`padding`, `margin`).
pub(crate) fn sides_of(r: &Retained, k: &str) -> Option<[f32; 4]> {
    r.props.get(k).and_then(styled::sides)
}

/// `tone`, `Normal` when absent or unknown.
pub(crate) fn tone_of(r: &Retained) -> Tone {
    str_of(r, "tone").and_then(Tone::parse).unwrap_or_default()
}

/// The anchor edges of a `Surface`.
pub(crate) fn anchored(r: &Retained, edge: &str) -> bool {
    str_of(r, "anchor")
        .unwrap_or_default()
        .split_whitespace()
        .any(|a| a == edge)
}
