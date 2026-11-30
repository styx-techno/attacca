//! Favorites ("hearts") for the playing track and its album.
//!
//! The playing track is reached from the zone: `Zone.NowPlaying`
//! (a `TransportItem`) → `Tracks` (`DataList<TransportTrack>`) → `Track`
//! (`TrackLite`) → `Album` (`AlbumLite`). Both carry their stable library
//! ids (`TrackId`, `AlbumId`), the owning `Broker` and the per-profile
//! favorite state.
//!
//! Writes use `Library::FavoriteOrBan` with the collection overload and
//! inline `TrackLink`/`AlbumLink` structs — the form the official client
//! sends for albums (captured byte-for-byte by roon-api-reverse-engineering;
//! the single-object overload with a bare handle is silently ignored).

use crate::graph::{Fields, Graph, Value};
use crate::session::{Error, Session};
use crate::wire::Writer;
use std::time::Duration;

const API: &str = "Sooloos.Broker.Api";

/// What we know about the playing track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlaying {
    pub title: String,
    pub album_title: String,
    pub track_id: Option<i64>,
    pub album_id: Option<i64>,
    pub track_favorite: bool,
    pub album_favorite: bool,
    track_oid: u64,
    album_oid: Option<u64>,
    broker_oid: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Track,
    Album,
}

fn link_schema(target: Target) -> (String, [(String, i32); 3]) {
    let (ty, id) = match target {
        Target::Track => ("TrackLink", "TrackId"),
        Target::Album => ("AlbumLink", "AlbumId"),
    };
    let name = format!("{API}.{ty}");
    (
        name.clone(),
        [
            (format!("long {name}::{id}"), 1),
            (format!("{API}.Broker {name}::Broker"), 23),
            (format!("{API}.MediaSource {name}::Source"), 9),
        ],
    )
}

fn favorite_sig(target: Target) -> String {
    let base = match target {
        Target::Track => "TrackBase",
        Target::Album => "AlbumBase",
    };
    format!(
        "{API}.Library::FavoriteOrBan(System.Sooid, \
         System.Collections.Generic.IEnumerable<{API}.{base}>, \
         {API}.FavoriteBanState, Base.ResultCallback)"
    )
}

/// The current profile's id (the graph carries the signed-in profile).
pub fn profile_id(g: &Graph) -> Option<Vec<u8>> {
    g.objects_of("Profile")
        .find_map(|p| p.fields.get("ProfileId")?.as_bytes().map(<[u8]>::to_vec))
}

/// Per-profile flags such as `IsFavorite` arrive as a small blob: a count
/// followed by entries that start with the profile's Sooid (`01 12 <id>…`);
/// `00` means "set for nobody". The flag is set for us when our profile id
/// appears in it. A plain bool (older Cores) is honoured too.
fn profile_flag(fields: &Fields, name: &str, profile: Option<&[u8]>) -> bool {
    match fields.get(name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Bytes(b)) => match profile {
            Some(p) if !p.is_empty() => b.windows(p.len()).any(|w| w == p),
            _ => b.first().is_some_and(|c| *c > 0),
        },
        _ => false,
    }
}

fn zone_now_playing(g: &Graph, zone_id: &str) -> Result<NowPlaying, Error> {
    let want = zone_id.to_ascii_lowercase();
    let zone = g
        .objects_of("Zone")
        .find(|z| {
            z.fields.get("ZoneId").and_then(Value::as_bytes).is_some_and(|b| {
                b.iter().map(|x| format!("{x:02x}")).collect::<String>() == want
            })
        })
        .ok_or_else(|| Error::Unsupported(format!("zone {zone_id} not in the object graph")))?;
    let item = zone
        .fields
        .get("NowPlaying")
        .and_then(Value::as_ref_id)
        .ok_or_else(|| Error::Unsupported("nothing playing".into()))?;
    let tracks = g
        .object(item)
        .and_then(|o| o.fields.get("Tracks"))
        .and_then(Value::as_ref_id)
        .ok_or_else(|| Error::Unsupported("now playing has no tracks".into()))?;
    let tt = g
        .object(tracks)
        .and_then(|o| o.items.as_ref())
        .and_then(|(_, items)| items.first())
        .and_then(Value::as_ref_id)
        .ok_or_else(|| Error::Unsupported("track list not loaded".into()))?;
    let track_oid = g
        .object(tt)
        .and_then(|o| o.fields.get("Track"))
        .and_then(Value::as_ref_id)
        .ok_or_else(|| Error::Unsupported("transport track has no track".into()))?;
    let track = g
        .object(track_oid)
        .ok_or_else(|| Error::Unsupported("track not loaded".into()))?;
    let profile = profile_id(g);
    let album_oid = track.fields.get("Album").and_then(Value::as_ref_id);
    let album = album_oid.and_then(|a| g.object(a));
    let s = |f: &Fields, k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    Ok(NowPlaying {
        title: s(&track.fields, "Title"),
        album_title: album.map(|a| s(&a.fields, "Title")).unwrap_or_default(),
        track_id: track.fields.get("TrackId").and_then(Value::as_i64),
        album_id: album.and_then(|a| a.fields.get("AlbumId")).and_then(Value::as_i64),
        track_favorite: profile_flag(&track.fields, "IsFavorite", profile.as_deref()),
        album_favorite: album
            .is_some_and(|a| profile_flag(&a.fields, "IsFavorite", profile.as_deref())),
        track_oid,
        album_oid,
        broker_oid: track.fields.get("Broker").and_then(Value::as_ref_id),
    })
}

/// Current favorite flag of the playing track (or its album) in the graph.
pub fn state(g: &Graph, zone_id: &str, album: bool) -> Option<bool> {
    let np = zone_now_playing(g, zone_id).ok()?;
    Some(if album { np.album_favorite } else { np.track_favorite })
}

/// The playing track of a zone with its favorite state. Waits briefly for
/// the chain to be loaded, since a fresh session receives it in pieces.
pub async fn now_playing(session: &Session, zone_id: &str) -> Result<NowPlaying, Error> {
    session
        .wait_for(Duration::from_secs(3), |g| zone_now_playing(g, zone_id).is_ok())
        .await;
    session.with_graph(|g| zone_now_playing(g, zone_id))
}

/// Raw favorite blobs of the playing track/album, for diagnostics.
pub fn describe_now_playing(session: &Session, np: &NowPlaying) -> Vec<String> {
    session.with_graph(|g| {
        let mut v = vec![g.describe(np.track_oid)];
        if let Some(a) = np.album_oid {
            v.push(g.describe(a));
        }
        v
    })
}

fn link(session: &Session, target: Target, id: i64, broker: u64) -> Result<Vec<u8>, Error> {
    let (name, members) = link_schema(target);
    let members: Vec<(&str, i32)> = members.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let mut id_bytes = Writer::new();
    id_bytes.flex_long(id as u64);
    let mut broker_bytes = Writer::new();
    broker_bytes.object_ref(broker);
    session.inline_struct(
        &name,
        &members,
        &[(1, id_bytes.into_bytes()), (2, broker_bytes.into_bytes())],
    )
}

/// An inline `TrackLink` for the playing track (a `TrackBase` argument).
pub fn track_link(session: &Session, np: &NowPlaying) -> Result<Vec<u8>, Error> {
    let broker = np
        .broker_oid
        .ok_or_else(|| Error::Unsupported("track has no Broker".into()))?;
    let id = np
        .track_id
        .ok_or_else(|| Error::Unsupported("no library id for this track".into()))?;
    link(session, Target::Track, id, broker)
}

/// An inline `AlbumLink` for the playing track's album (an `AlbumBase` argument).
pub fn album_link(session: &Session, np: &NowPlaying) -> Result<Vec<u8>, Error> {
    let broker = np
        .broker_oid
        .ok_or_else(|| Error::Unsupported("track has no Broker".into()))?;
    let id = np
        .album_id
        .ok_or_else(|| Error::Unsupported("no library id for this album".into()))?;
    link(session, Target::Album, id, broker)
}

/// Set (or clear) the favorite flag of the playing track or its album.
pub async fn set_favorite(
    session: &Session,
    np: &NowPlaying,
    target: Target,
    favorite: bool,
) -> Result<(), Error> {
    let (library, profile) = session.with_graph(|g| {
        (
            g.objects_of("Library").map(|l| l.oid).min(),
            profile_id(g),
        )
    });
    let library = library.ok_or_else(|| Error::Unsupported("no Library service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile in the graph".into()))?;
    let broker = np
        .broker_oid
        .ok_or_else(|| Error::Unsupported("track has no Broker".into()))?;
    let id = match target {
        Target::Track => np.track_id,
        Target::Album => np.album_id,
    }
    .ok_or_else(|| Error::Unsupported("no library id for this item".into()))?;

    let link = link(session, target, id, broker)?;

    let mut w = Writer::new();
    w.sooid(&profile)
        .collection(&[link])
        .enum_value(if favorite { 1 } else { 0 });
    session.call(library, &favorite_sig(target), &w.into_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        assert_eq!(
            favorite_sig(Target::Album),
            "Sooloos.Broker.Api.Library::FavoriteOrBan(System.Sooid, System.Collections.Generic.IEnumerable<Sooloos.Broker.Api.AlbumBase>, Sooloos.Broker.Api.FavoriteBanState, Base.ResultCallback)"
        );
        let (name, m) = link_schema(Target::Track);
        assert_eq!(name, "Sooloos.Broker.Api.TrackLink");
        assert_eq!(m[0].0, "long Sooloos.Broker.Api.TrackLink::TrackId");
        assert_eq!(m[1].0, "Sooloos.Broker.Api.Broker Sooloos.Broker.Api.TrackLink::Broker");
    }

    #[test]
    fn profile_flag_blob() {
        let me = vec![0x3f, 0x01, 0x15];
        let mut f = Fields::default();
        f.0.push(("x::IsFavorite".into(), Value::Bytes(vec![0])));
        assert!(!profile_flag(&f, "IsFavorite", Some(&me)));
        f.0[0].1 = Value::Bytes(vec![1, 0x03, 0x3f, 0x01, 0x15, 1]);
        assert!(profile_flag(&f, "IsFavorite", Some(&me)));
        f.0[0].1 = Value::Bool(true);
        assert!(profile_flag(&f, "IsFavorite", Some(&me)));
    }
}
