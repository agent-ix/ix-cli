// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Unquoted YAML scalars as Helm and Kubernetes read them (FR-108).
//!
//! Both read YAML 1.1 forms and pass every number through JSON. The decoder of this
//! crate reads YAML 1.2 and does not report whether a scalar was quoted. The text is
//! therefore rewritten before it is decoded, and after it is encoded.

use ix_trace_rs::implements;
use saphyr_parser::{Event, Parser, ScalarStyle};
use yaml_serde::Value;

/// Largest whole number that is written as an integer. A larger one stays a float.
const MAX_WHOLE: f64 = 1e18;

/// Write each unquoted scalar in the form that YAML 1.2 reads as the value of Helm.
///
/// Returns nothing for a text that the parser refuses. The decoder accepts some of
/// these, and would then read every scalar with another meaning.
#[implements("FR-108-AC-4", "FR-160-AC-11")]
pub(crate) fn from_helm(text: &str) -> Option<String> {
    rewrite(text, |_, value| value)
}

/// Quote each unquoted string of an encoded document that Helm would convert.
///
/// Returns nothing for a text that the parser refuses.
#[implements("FR-108-AC-4")]
pub(crate) fn for_helm(text: &str) -> Option<String> {
    rewrite(text, |scalar, _| {
        // The encoder can write a number in a form that Helm reads and writes differently.
        if matches!(yaml_serde::from_str(scalar), Ok(Value::String(_))) {
            format!("'{scalar}'")
        } else {
            scalar.to_owned()
        }
    })
}

/// Copy `text` and replace each unquoted, untagged scalar that Helm converts.
fn rewrite(text: &str, form: impl Fn(&str, String) -> String) -> Option<String> {
    let mut output = String::new();
    let mut offsets = text
        .char_indices()
        .map(|(byte, _)| byte)
        .chain([text.len()])
        .enumerate();
    let mut offset = |character: usize| {
        offsets
            .find(|(index, _)| *index >= character)
            .map(|(_, byte)| byte)
    };
    let mut copied = 0;
    for event in Parser::new_from_str(text) {
        let (event, span) = event.ok()?;
        let Event::Scalar(scalar, ScalarStyle::Plain, _, None) = event else {
            continue;
        };
        let Some(value) = converted(&scalar) else {
            continue;
        };
        // The span also covers an anchor before the scalar.
        let from = offset(span.start.index())?;
        let to = offset(span.end.index())?;
        let start = from + text.get(from..to)?.rfind(&*scalar)?;
        let end = start + scalar.len();
        output.push_str(text.get(copied..start)?);
        output.push_str(&form(&scalar, value));
        copied = end;
    }
    output.push_str(text.get(copied..)?);
    Some(output)
}

/// The YAML 1.2 form of a scalar that Helm converts, or `None` when both read the same.
fn converted(scalar: &str) -> Option<String> {
    let value = match scalar {
        "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => "true".to_owned(),
        "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => "false".to_owned(),
        _ => number(scalar)?,
    };
    (value != scalar).then_some(value)
}

fn number(scalar: &str) -> Option<String> {
    if !scalar.starts_with(|first: char| first.is_ascii_digit() || "+-.".contains(first)) {
        return None;
    }
    let digits = scalar.replace('_', "");
    integer(&digits).or_else(|| float(&digits))
}

/// An integer whose prefix names its base. A leading zero means octal.
fn integer(scalar: &str) -> Option<String> {
    let (negative, digits) = match scalar.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, scalar.strip_prefix('+').unwrap_or(scalar)),
    };
    let (radix, digits) = match digits.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, digits.get(2..)?),
        [b'0', b'o' | b'O', ..] => (8, digits.get(2..)?),
        [b'0', b'b' | b'B', ..] => (2, digits.get(2..)?),
        [b'0', _, ..] => (8, digits.get(1..)?),
        _ => (10, digits),
    };
    // The conversion itself accepts a second sign.
    if !digits.chars().all(|digit| digit.is_digit(radix)) {
        return None;
    }
    let value = i128::from(u64::from_str_radix(digits, radix).ok()?);
    let value = if negative { -value } else { value };
    (value >= i128::from(i64::MIN)).then(|| value.to_string())
}

/// A decimal number. JSON writes a whole one without a fraction.
fn float(scalar: &str) -> Option<String> {
    if !scalar
        .chars()
        .all(|part| part.is_ascii_digit() || "+-.eE".contains(part))
    {
        return None;
    }
    let value: f64 = scalar
        .parse()
        .ok()
        .filter(|value: &f64| value.is_finite())?;
    if value == 0.0 {
        Some("0".to_owned())
    } else if value.fract() == 0.0 && value.abs() < MAX_WHOLE {
        Some(format!("{value:.0}"))
    } else {
        Some(format!("{value:?}"))
    }
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;

    use yaml_serde::Value;

    use super::{for_helm, from_helm};
    use crate::Values;

    /// Every pair was read back from `kubectl patch --local` and `helm template`.
    #[test]
    #[trace("FR-108-AC-4", "FR-160-AC-11")]
    fn unquoted_scalars_have_the_value_that_kubernetes_reads() {
        for (scalar, value) in [
            ("0755", "493"),
            ("0o755", "493"),
            ("+0755", "493"),
            ("-0755", "-493"),
            ("0b11", "3"),
            ("0x1f", "31"),
            ("1_000", "1000"),
            ("08", "8"),
            ("00", "0"),
            ("010.5", "10.5"),
            ("089.5", "89.5"),
            ("1.0", "1"),
            ("1e3", "1000"),
            ("yes", "true"),
            ("y", "true"),
            ("on", "true"),
            ("No", "false"),
            ("off", "false"),
        ] {
            for (before, after) in [
                ("# é\nx: ", " # note\nz: 1\n"),
                ("x: [", ", a]\n"),
                ("x: &a ", "\ny2: *a\n"),
                ("? ", "\n: a\n"),
            ] {
                assert_eq!(
                    from_helm(&format!("{before}{scalar}{after}")).as_deref(),
                    Some(&*format!("{before}{value}{after}"))
                );
            }
        }
    }

    #[test]
    #[trace("FR-108-AC-4")]
    fn quoted_scalars_and_other_text_stay_as_they_are() {
        for text in [
            "x: \"0755\"\ny2: 'off'\n",
            "x: |\n  off\n  0755\n",
            "x: 1.2.3\ny2: 10.0.0.1\nz: 2001-01-01\n",
            "x: 100m\ny2: 0755a\nz: 1e\nw: --5\nv: '.'\nu: ...a\n",
            "x: !!str 0755\n",
            "x: true\ny2: null\nz: 0.5\nw: -7\n",
            "",
        ] {
            assert_eq!(from_helm(text).as_deref(), Some(text));
            assert_eq!(for_helm(text).as_deref(), Some(text));
        }
        assert_eq!(
            for_helm("x: off\ny2: 1_000\nz: 1\n").as_deref(),
            Some("x: 'off'\ny2: '1_000'\nz: 1\n")
        );
    }

    #[test]
    #[trace("FR-108-AC-4")]
    fn a_number_of_a_site_file_stays_a_number() {
        for number in ["0.00005", "-0.00001", "0.000099", "1e-7", "1.5e30", "0.5"] {
            let values = Values::parse(format!("x: {number}\ny2: \"{number}\"\n").as_bytes());
            let encoded = values.and_then(|values| values.yaml()).unwrap_or_default();
            let read = from_helm(&String::from_utf8_lossy(&encoded)).unwrap_or_default();
            let read: Value = yaml_serde::from_str(&read).unwrap_or_default();
            assert_eq!(
                read.get("x").and_then(Value::as_f64),
                number.parse().ok(),
                "{number}"
            );
            assert_eq!(read.get("y2").and_then(Value::as_str), Some(number));
        }
    }

    #[test]
    #[trace("FR-108-AC-4")]
    fn a_text_whose_scalars_cannot_be_located_is_refused() {
        for text in [
            "replicas: [1,\n2]\nenabled: off\nmode: 0755\n",
            "note: \"a\nb\"\nenabled: off\n",
            "x: 'unterminated\n",
        ] {
            assert_eq!(from_helm(text), None, "{text}");
            assert!(Values::parse(text.as_bytes()).is_err(), "{text}");
        }
    }
}
