//! Playlist writes: save a zone's queue as a playlist, add the playing track
//! to a playlist, and remove items.
//!
//! Playlists are by-ref objects in the graph (`Sooloos.Broker.Api.Playlist`);
//! the `Playlists` service hangs off `Library.Playlists`.

use crate::favorites::{self, NowPlaying};
use crate::graph::{Graph, Value};
use crate::session::{Error, Session};
use crate::wire::Writer;
use std::time::Duration;

const API: &str = "Sooloos.Broker.Api";

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistInfo {
    pub oid: u64,
    /// Stable id (hex of `PlaylistId`), usable across sessions.
    pub id: String,
    pub name: String,
    pub item_count: Option<i64>,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistItem {
    pub oid: u64,
    pub item_id: Option<i64>,
    pub title: String,
}

fn service(g: &Graph) -> Option<u64> {
    g.objects_of("Library")
        .find_map(|l| l.fields.get("Playlists").and_then(Value::as_ref_id))
}

fn profile_oid(g: &Graph) -> Option<u64> {
    g.objects_of("Profile").map(|p| p.oid).min()
}

fn zone_oid(g: &Graph, zone_id: &str) -> Option<u64> {
    let want = zone_id.to_ascii_lowercase();
    g.objects_of("Zone")
        .find(|z| {
            z.fields.get("ZoneId").and_then(Value::as_bytes).is_some_and(|b| {
                b.iter().map(|x| format!("{x:02x}")).collect::<String>() == want
            })
        })
        .map(|z| z.oid)
}

fn info(g: &Graph, oid: u64) -> Option<PlaylistInfo> {
    let o = g.object(oid)?;
    let f = &o.fields;
    let read_only = f.get("IsReadOnly").and_then(Value::as_bool).unwrap_or(false);
    let id = f
        .get("PlaylistId")
        .and_then(Value::as_bytes)
        .map(|b| b.iter().map(|x| format!("{x:02x}")).collect())
        .unwrap_or_default();
    Some(PlaylistInfo {
        oid,
        id,
        name: f.get("Name").and_then(Value::as_str).unwrap_or("").to_owned(),
        item_count: f.get("ItemCount").and_then(Value::as_i64),
        writable: !read_only,
    })
}

/// Playlists the session knows about, by name. Loads `AllPlaylists` if the
/// graph only has a reference to it.
pub async fn list(session: &Session) -> Result<Vec<PlaylistInfo>, Error> {
    let svc = session
        .with_graph(service)
        .ok_or_else(|| Error::Unsupported("no Playlists service".into()))?;
    session
        .wait_for(Duration::from_secs(3), |g| {
            g.object(svc)
                .and_then(|s| s.fields.get("AllPlaylists"))
                .and_then(Value::as_ref_id)
                .and_then(|l| g.object(l))
                .is_some_and(|l| l.items.is_some())
        })
        .await;
    Ok(session.with_graph(|g| {
        let from_list: Vec<u64> = g
            .object(svc)
            .and_then(|s| s.fields.get("AllPlaylists"))
            .and_then(Value::as_ref_id)
            .and_then(|l| g.object(l))
            .and_then(|l| l.items.as_ref())
            .map(|(_, items)| items.iter().filter_map(Value::as_ref_id).collect())
            .unwrap_or_default();
        let oids: Vec<u64> = if from_list.is_empty() {
            g.objects_of("Playlist").map(|p| p.oid).collect()
        } else {
            from_list
        };
        let mut v: Vec<PlaylistInfo> = oids.into_iter().filter_map(|o| info(g, o)).collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        v
    }))
}

/// `Playlists::CreatePlaylistFromZone` — save the zone's queue under `name`.
/// Refuses to overwrite an existing playlist of the same name.
pub async fn save_queue(session: &Session, zone_id: &str, name: &str) -> Result<u64, Error> {
    let (svc, profile, zone) =
        session.with_graph(|g| (service(g), profile_oid(g), zone_oid(g, zone_id)));
    let svc = svc.ok_or_else(|| Error::Unsupported("no Playlists service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile".into()))?;
    let zone = zone.ok_or_else(|| Error::Unsupported(format!("zone {zone_id} not found")))?;
    let mut w = Writer::new();
    w.object_ref(profile).string(name).string("").raw(&[0]).object_ref(zone);
    let sig = format!(
        "{API}.Playlists::CreatePlaylistFromZone({API}.Profile, string, string, bool, \
         {API}.Zone, Base.ResultCallback<{API}.Playlist>)"
    );
    let res = session.call(svc, &sig, &w.into_bytes()).await?;
    match session.decode_return(&res.payload)? {
        Value::Ref(oid) => Ok(oid),
        other => Err(Error::Protocol(format!("CreatePlaylistFromZone returned {other:?}"))),
    }
}

/// `Playlists::InsertTracks` — append the playing track to `playlist`.
pub async fn add_track(session: &Session, playlist: u64, np: &NowPlaying) -> Result<(), Error> {
    let svc = session
        .with_graph(service)
        .ok_or_else(|| Error::Unsupported("no Playlists service".into()))?;
    let link = favorites::track_link(session, np)?;
    let mut w = Writer::new();
    // InsertionPoint.End (1), relative_to_item = null
    w.object_ref(playlist).collection(&[link]).enum_value(1).object_ref(0);
    let sig = format!(
        "{API}.Playlists::InsertTracks({API}.Playlist, \
         System.Collections.Generic.IEnumerable<{API}.TrackBase>, {API}.InsertionPoint, \
         {API}.PlaylistItem, Base.ResultCallback<{API}.PlaylistInsertionResult>)"
    );
    session.call(svc, &sig, &w.into_bytes()).await?;
    Ok(())
}

/// `Playlist::GetItems` — the items of a playlist, in order.
pub async fn items(session: &Session, playlist: u64) -> Result<Vec<PlaylistItem>, Error> {
    let sig = format!(
        "{API}.Playlist::GetItems(Base.ResultCallback<{API}.Query<{API}.PlaylistItem>>)"
    );
    let res = session.call(playlist, &sig, &[]).await?;
    let query = match session.decode_return(&res.payload)? {
        Value::Ref(oid) => oid,
        other => return Err(Error::Protocol(format!("GetItems returned {other:?}"))),
    };
    session
        .wait_for(Duration::from_secs(3), |g| {
            g.object(query).is_some_and(|q| q.items.is_some())
        })
        .await;
    Ok(session.with_graph(|g| {
        let refs: Vec<u64> = g
            .object(query)
            .and_then(|q| q.items.as_ref())
            .map(|(_, items)| items.iter().filter_map(Value::as_ref_id).collect())
            .unwrap_or_default();
        refs.into_iter()
            .map(|oid| {
                let f = g.object(oid).map(|o| &o.fields);
                let track = f
                    .and_then(|f| f.get("Track"))
                    .and_then(Value::as_ref_id)
                    .and_then(|t| g.object(t));
                PlaylistItem {
                    oid,
                    item_id: f.and_then(|f| f.get("PlaylistItemId")).and_then(Value::as_i64),
                    title: track
                        .and_then(|t| t.fields.get("Title"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                }
            })
            .collect()
    }))
}

/// `Playlists::RemoveItems` (fire-and-forget), by stable `PlaylistItemId`.
///
/// Item handles are only valid in the session whose `GetItems` query
/// produced them (a handle from another session is silently ignored by the
/// Core), so this lists the items first and removes the matching handles.
/// Returns how many items were matched.
pub async fn remove_items(session: &Session, playlist: u64, item_ids: &[i64]) -> Result<usize, Error> {
    let svc = session
        .with_graph(service)
        .ok_or_else(|| Error::Unsupported("no Playlists service".into()))?;
    let oids: Vec<u64> = items(session, playlist)
        .await?
        .into_iter()
        .filter(|i| i.item_id.is_some_and(|id| item_ids.contains(&id)))
        .map(|i| i.oid)
        .collect();
    if oids.is_empty() {
        return Err(Error::Unsupported("no such items in the playlist".into()));
    }
    let mut w = Writer::new();
    w.object_ref(playlist).ref_collection(&oids);
    let sig = format!(
        "{API}.Playlists::RemoveItems({API}.Playlist, \
         System.Collections.Generic.IEnumerable<{API}.PlaylistItem>)"
    );
    session.call_no_reply(svc, &sig, &w.into_bytes())?;
    Ok(oids.len())
}

/// `Playlists::Delete`. Only used to clean up after tests.
pub async fn delete(session: &Session, playlist: u64) -> Result<(), Error> {
    let svc = session
        .with_graph(service)
        .ok_or_else(|| Error::Unsupported("no Playlists service".into()))?;
    let mut w = Writer::new();
    w.object_ref(playlist);
    let sig = format!("{API}.Playlists::Delete({API}.Playlist, Base.ResultCallback)");
    session.call(svc, &sig, &w.into_bytes()).await?;
    Ok(())
}

/// Look up a playlist's current name (diagnostics/safety checks).
pub fn name_of(session: &Session, playlist: u64) -> Option<String> {
    session.with_graph(|g| info(g, playlist).map(|i| i.name))
}

/// Resolve a stable playlist id to this session's handle.
pub async fn find(session: &Session, id: &str) -> Result<u64, Error> {
    list(session)
        .await?
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.oid)
        .ok_or_else(|| Error::Unsupported("playlist not found".into()))
}
