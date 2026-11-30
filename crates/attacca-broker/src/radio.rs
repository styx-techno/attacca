//! Roon Radio ("Swim"): start radio seeded by the playing track, start it
//! now from the queue, and list the tracks radio has lined up.
//!
//! The official API only has the zone's auto-radio switch. Here:
//! - `Transport::PlaySwim(Zone, Sooid profile, SwimParameters, cb)` with a
//!   by-value `SwimParameters` whose `Tracks` is an `IList<TrackBase>` of
//!   inline `TrackLink`s. IList members of by-value structs are declared as
//!   `LengthPrefixed` (24) in the client's DEFTYPE, as the reverse-engineering
//!   project found for `Library::Edit`. This **replaces** the zone's queue,
//!   like "Start Radio" in Roon.
//! - `Zone::AutoSwimNow()` (no reply).
//! - `Swim::UpcomingItemsQuery(cb<Query<TransportItem>>)` on `Zone.Swim`.

use crate::favorites::{self, NowPlaying};
use crate::graph::{Graph, Value};
use crate::queue::find_zone;
use crate::session::{Error, Session};
use crate::wire::Writer;
use std::time::Duration;

const API: &str = "Sooloos.Broker.Api";
/// `PropertyType.LengthPrefixed`.
const LENGTH_PREFIXED: i32 = 24;

fn play_swim_sig() -> String {
    format!(
        "{API}.Transport::PlaySwim({API}.Zone, System.Sooid, {API}.SwimParameters, \
         Base.ResultCallback<{API}.PlayFeedback>)"
    )
}

fn swim_params_schema() -> (String, Vec<(String, i32)>) {
    let name = format!("{API}.SwimParameters");
    let members = vec![
        (
            format!("System.Collections.Generic.IList<{API}.TrackBase> {name}::Tracks"),
            LENGTH_PREFIXED,
        ),
        (format!("bool {name}::LimitToLibrary"), 2),
    ];
    (name, members)
}

fn zone(session: &Session, zone_id: &str) -> Result<u64, Error> {
    session
        .with_graph(|g| find_zone(g, zone_id))
        .ok_or_else(|| Error::Unsupported(format!("zone {zone_id} not found")))
}

/// Start Roon Radio on `zone_id` seeded by the playing track. Replaces the
/// zone's queue.
pub async fn start_from_track(session: &Session, zone_id: &str, np: &NowPlaying) -> Result<(), Error> {
    let zone = zone(session, zone_id)?;
    let (transport, profile) = session.with_graph(|g| {
        (g.objects_of("Transport").map(|t| t.oid).min(), favorites::profile_id(g))
    });
    let transport = transport.ok_or_else(|| Error::Unsupported("no Transport service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile in the graph".into()))?;
    let link = favorites::track_link(session, np)?;

    let (name, members) = swim_params_schema();
    let members: Vec<(&str, i32)> = members.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let mut tracks = Writer::new();
    tracks.collection(&[link]);
    let params = session.inline_struct(
        &name,
        &members,
        &[(1, tracks.into_bytes()), (2, vec![0])],
    )?;

    let mut w = Writer::new();
    w.object_ref(zone).sooid(&profile).raw(&params);
    session.call(transport, &play_swim_sig(), &w.into_bytes()).await?;
    Ok(())
}

/// `Zone::AutoSwimNow()`: let radio take over now.
pub fn auto_swim_now(session: &Session, zone_id: &str) -> Result<(), Error> {
    let zone = zone(session, zone_id)?;
    session.call_no_reply(zone, &format!("{API}.Zone::AutoSwimNow()"), &[])
}

fn swim_oid(g: &Graph, zone: u64) -> Option<u64> {
    g.object(zone)?.fields.get("Swim").and_then(Value::as_ref_id)
}

/// Title of a `TransportItem` (its first track).
fn item_title(g: &Graph, item: u64) -> Option<String> {
    let tracks = g.object(item)?.fields.get("Tracks").and_then(Value::as_ref_id)?;
    let tt = g.object(tracks)?.items.as_ref()?.1.first()?.as_ref_id()?;
    let track = g.object(tt)?.fields.get("Track").and_then(Value::as_ref_id)?;
    g.object(track)?.fields.get("Title").and_then(Value::as_str).map(str::to_owned)
}

/// The tracks Roon Radio has lined up for the zone (titles, in order).
pub async fn upcoming(session: &Session, zone_id: &str) -> Result<Vec<String>, Error> {
    let zone = zone(session, zone_id)?;
    let swim = session
        .with_graph(|g| swim_oid(g, zone))
        .ok_or_else(|| Error::Unsupported("zone has no Swim".into()))?;
    let sig = format!(
        "{API}.Swim::UpcomingItemsQuery(Base.ResultCallback<{API}.Query<{API}.TransportItem>>)"
    );
    let res = session.call(swim, &sig, &[]).await?;
    let query = match session.decode_return(&res.payload)? {
        Value::Ref(oid) => oid,
        Value::Null => return Ok(Vec::new()),
        other => return Err(Error::Protocol(format!("UpcomingItemsQuery returned {other:?}"))),
    };
    let refs = |g: &Graph| -> Option<Vec<u64>> {
        Some(g.object(query)?.items.as_ref()?.1.iter().filter_map(Value::as_ref_id).collect())
    };
    session
        .wait_for(Duration::from_secs(3), |g| {
            refs(g).is_some_and(|r| r.iter().all(|i| item_title(g, *i).is_some()))
        })
        .await;
    Ok(session.with_graph(|g| {
        refs(g)
            .unwrap_or_default()
            .into_iter()
            .map(|i| item_title(g, i).unwrap_or_else(|| format!("#{i}")))
            .collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        assert_eq!(
            play_swim_sig(),
            "Sooloos.Broker.Api.Transport::PlaySwim(Sooloos.Broker.Api.Zone, System.Sooid, Sooloos.Broker.Api.SwimParameters, Base.ResultCallback<Sooloos.Broker.Api.PlayFeedback>)"
        );
        let (_, m) = swim_params_schema();
        assert_eq!(
            m[0].0,
            "System.Collections.Generic.IList<Sooloos.Broker.Api.TrackBase> Sooloos.Broker.Api.SwimParameters::Tracks"
        );
        assert_eq!(m[0].1, 24);
    }
}
