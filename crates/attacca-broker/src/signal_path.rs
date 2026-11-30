//! Signal path of a zone (read-only): what Roon does to the audio between
//! the source file and the output, as shown in Roon's "signal path" popup.
//!
//! `Zone.SignalPath` → `SignalPath { Quality, Elements: DataList<SignalPathElement> }`.
//! Each element has its own `Quality` and exactly one detail reference
//! (`Source`, `UpgradeBitDepth`, `SampleRateConversion`, …) to a
//! `…SignalPathElement` object. The Core fills it only while the zone plays.

use crate::graph::{Graph, Object, Value};
use crate::queue::find_zone;
use crate::session::{Error, Session};
use std::time::Duration;

/// Roon's quality levels as seen live: 3 for a lossless step, 2 for
/// high quality (e.g. resampling). Unknown values are reported as-is.
pub fn quality_name(q: i64) -> &'static str {
    match q {
        4 => "enhanced",
        3 => "lossless",
        2 => "high quality",
        1 => "low quality",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub quality: i64,
    /// Human-readable description, e.g. "Source: FLAC 96 kHz / 24 bit, 2 ch".
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignalPath {
    pub quality: i64,
    pub steps: Vec<Step>,
}

fn khz(hz: i64) -> String {
    if hz % 1000 == 0 {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", hz as f64 / 1000.0)
    }
}

fn int(o: &Object, k: &str) -> Option<i64> {
    o.fields.get(k).and_then(Value::as_i64)
}

fn describe_step(detail: &Object) -> String {
    let kind = detail
        .type_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .trim_end_matches("SignalPathElement");
    let s = |k: &str| detail.fields.get(k).and_then(Value::as_str);
    match kind {
        "Source" => {
            let mut t = format!("Source: {}", s("Format").unwrap_or("?").to_uppercase());
            if let Some(r) = int(detail, "SampleRate") {
                t.push_str(&format!(" {}", khz(r)));
            }
            if let Some(b) = int(detail, "BitsPerSample") {
                t.push_str(&format!(" / {b} bit"));
            }
            if let Some(c) = int(detail, "Channels") {
                t.push_str(&format!(", {c} ch"));
            }
            t
        }
        "UpgradeBitDepth" => format!(
            "Bit depth {} → {} bit",
            int(detail, "FromBitsPerSample").unwrap_or(0),
            int(detail, "ToBitsPerSample").unwrap_or(0)
        ),
        "Truncate" => format!(
            "Bit depth {} → {} bit (truncated)",
            int(detail, "FromBitsPerSample").unwrap_or(0),
            int(detail, "ToBitsPerSample").unwrap_or(0)
        ),
        // OutputType is a numeric enum we don't know the names of.
        "Output" => match s("Model") {
            Some(m) => format!("Output: {m}"),
            None => "Output".to_owned(),
        },
        "SampleRateConversion" => {
            let mut t = format!(
                "Sample rate conversion {} → {}",
                khz(int(detail, "FromSampleRate").unwrap_or(0)),
                khz(int(detail, "ToSampleRate").unwrap_or(0))
            );
            if let Some(f) = s("SRCFilterType") {
                t.push_str(&format!(" ({})", f.replace('_', " ")));
            }
            t
        }
        _ => {
            // Generic: the type name plus its scalar fields.
            let fields: Vec<String> = detail
                .fields
                .0
                .iter()
                .filter_map(|(k, v)| {
                    let name = k.rsplit("::").next().unwrap_or(k);
                    match v {
                        Value::Str(x) => Some(format!("{name} {x}")),
                        Value::Int(x) => Some(format!("{name} {x}")),
                        Value::Double(x) => Some(format!("{name} {x:.1}")),
                        Value::Bool(x) => Some(format!("{name} {x}")),
                        _ => None,
                    }
                })
                .collect();
            if fields.is_empty() {
                kind.to_owned()
            } else {
                format!("{kind}: {}", fields.join(", "))
            }
        }
    }
}

fn read(g: &Graph, zone_id: &str) -> Option<SignalPath> {
    let zone = find_zone(g, zone_id)?;
    let sp = g.object(zone)?.fields.get("SignalPath").and_then(Value::as_ref_id)?;
    let sp = g.object(sp)?;
    let list = sp.fields.get("Elements").and_then(Value::as_ref_id)?;
    let items = &g.object(list)?.items.as_ref()?.1;
    let mut steps = Vec::new();
    for e in items.iter().filter_map(Value::as_ref_id) {
        let e = g.object(e)?;
        let detail = e
            .fields
            .0
            .iter()
            .filter_map(|(_, v)| v.as_ref_id())
            .find_map(|r| g.object(r))?;
        steps.push(Step { quality: int(e, "Quality").unwrap_or(0), text: describe_step(detail) });
    }
    Some(SignalPath { quality: int(sp, "Quality").unwrap_or(0), steps })
}

/// The zone's current signal path; empty while nothing plays.
pub async fn get(session: &Session, zone_id: &str) -> Result<SignalPath, Error> {
    session
        .wait_for(Duration::from_secs(3), |g| read(g, zone_id).is_some())
        .await;
    session.with_graph(|g| {
        if find_zone(g, zone_id).is_none() {
            return Err(Error::Unsupported(format!("zone {zone_id} not found")));
        }
        Ok(read(g, zone_id).unwrap_or(SignalPath { quality: 0, steps: Vec::new() }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Fields;

    fn obj(ty: &str, fields: Vec<(&str, Value)>) -> Object {
        let mut f = Fields::default();
        for (k, v) in fields {
            f.0.push((format!("x::{k}"), v));
        }
        Object { oid: 1, type_name: format!("Sooloos.Broker.Api.{ty}"), fields: f, items: None }
    }

    #[test]
    fn steps() {
        let src = obj(
            "SourceSignalPathElement",
            vec![
                ("Format", Value::Str("Flac".into())),
                ("SampleRate", Value::Int(96000)),
                ("BitsPerSample", Value::Int(24)),
                ("Channels", Value::Int(2)),
            ],
        );
        assert_eq!(describe_step(&src), "Source: FLAC 96 kHz / 24 bit, 2 ch");
        let src = obj(
            "SampleRateConversionSignalPathElement",
            vec![
                ("FromSampleRate", Value::Int(96000)),
                ("ToSampleRate", Value::Int(44100)),
                ("SRCFilterType", Value::Str("minimum_phase".into())),
            ],
        );
        assert_eq!(
            describe_step(&src),
            "Sample rate conversion 96 kHz → 44.1 kHz (minimum phase)"
        );
    }
}
