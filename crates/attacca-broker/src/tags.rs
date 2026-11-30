//! Tags and play history.
//!
//! - `Library::GetAllTagLites(Profile, cb<DataList<TagLite>>)` lists tags.
//! - `Library::EditTag(TagBase, EditTagParameters, cb<EditTagResult>)` with a
//!   nested by-value `EditExplicitTagParameters` adds or removes the playing
//!   track (or its album). Its `IList` members are declared `LengthPrefixed`.
//! - `Library::HistoryQuery(Sooid profile, HistoryQueryCriteria, cb<Query<HistoryPlay>>)`
//!   with empty criteria reads the play history (read-only).

use crate::favorites::{self, NowPlaying};
use crate::graph::{Graph, Value};
use crate::session::{Error, Session};
use crate::wire::Writer;
use std::time::Duration;

const API: &str = "Sooloos.Broker.Api";
const LENGTH_PREFIXED: i32 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagInfo {
    pub oid: u64,
    /// Stable id (hex of `TagId`).
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub oid: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// When the play ended, as Unix milliseconds (UTC).
    pub played_at_ms: Option<i64>,
    pub seconds_played: Option<i64>,
    /// Played by Roon Radio.
    pub from_radio: bool,
    pub raw: String,
}

/// .NET `DateTime.ToBinary()`: the top two bits are the kind, the rest are
/// 100 ns ticks since 0001-01-01. Returns Unix milliseconds.
pub fn dotnet_binary_to_unix_ms(v: i64) -> i64 {
    const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
    let ticks = v & ((1i64 << 62) - 1);
    (ticks - UNIX_EPOCH_TICKS) / 10_000
}

fn library(g: &Graph) -> Option<u64> {
    g.objects_of("Library").map(|l| l.oid).min()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn items_of(g: &Graph, list: u64) -> Option<Vec<u64>> {
    Some(g.object(list)?.items.as_ref()?.1.iter().filter_map(Value::as_ref_id).collect())
}

async fn list_return(session: &Session, res_payload: &[u8], what: &str) -> Result<Vec<u64>, Error> {
    let list = match session.decode_return(res_payload)? {
        Value::Ref(oid) => oid,
        Value::Null => return Ok(Vec::new()),
        other => return Err(Error::Protocol(format!("{what} returned {other:?}"))),
    };
    session
        .wait_for(Duration::from_secs(3), |g| items_of(g, list).is_some())
        .await;
    Ok(session.with_graph(|g| items_of(g, list).unwrap_or_default()))
}

/// All tags of the signed-in profile, by name.
pub async fn list(session: &Session) -> Result<Vec<TagInfo>, Error> {
    let (lib, profile) =
        session.with_graph(|g| (library(g), g.objects_of("Profile").map(|p| p.oid).min()));
    let lib = lib.ok_or_else(|| Error::Unsupported("no Library service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile".into()))?;
    let mut w = Writer::new();
    w.object_ref(profile);
    let sig = format!(
        "{API}.Library::GetAllTagLites({API}.Profile, \
         Base.ResultCallback<{API}.DataList<{API}.TagLite>>)"
    );
    let res = session.call(lib, &sig, &w.into_bytes()).await?;
    let oids = list_return(session, &res.payload, "GetAllTagLites").await?;
    let mut v: Vec<TagInfo> = session.with_graph(|g| {
        oids.into_iter()
            .filter_map(|oid| {
                let f = &g.object(oid)?.fields;
                Some(TagInfo {
                    oid,
                    id: f.get("TagId").and_then(Value::as_bytes).map(hex).unwrap_or_default(),
                    name: f.get("Name").and_then(Value::as_str).unwrap_or("").to_owned(),
                })
            })
            .collect()
    });
    v.sort_by_key(|t| t.name.to_lowercase());
    Ok(v)
}

fn explicit_schema() -> (String, Vec<(String, i32)>) {
    let name = format!("{API}.EditExplicitTagParameters");
    let list = |ty: &str, m: &str| {
        (format!("System.Collections.Generic.IList<{API}.{ty}> {name}::{m}"), LENGTH_PREFIXED)
    };
    let members = vec![
        list("AlbumBase", "AddAlbums"),
        list("AlbumBase", "RemoveAlbums"),
        list("TrackBase", "AddTracks"),
        list("TrackBase", "RemoveTracks"),
    ];
    (name, members)
}

fn edit_schema() -> (String, Vec<(String, i32)>) {
    let name = format!("{API}.EditTagParameters");
    // Name is sent unchanged; without it the Core answered UnexpectedError
    // (probably treated as a rename to nothing).
    let members = vec![
        (format!("string {name}::Name"), 20),
        (format!("bool {name}::AllowDuplicateName"), 2),
        (format!("{API}.EditExplicitTagParameters {name}::EditExplicitTag"), 23),
    ];
    (name, members)
}

/// Add (or remove) the playing track or its album to/from an explicit tag.
pub async fn tag_playing(
    session: &Session,
    tag: u64,
    np: &NowPlaying,
    album: bool,
    add: bool,
) -> Result<(), Error> {
    let lib = session
        .with_graph(library)
        .ok_or_else(|| Error::Unsupported("no Library service".into()))?;
    let link = if album {
        favorites::album_link(session, np)?
    } else {
        favorites::track_link(session, np)?
    };
    let mut items = Writer::new();
    items.collection(&[link]);
    // Member index: AddAlbums 1, RemoveAlbums 2, AddTracks 3, RemoveTracks 4.
    let index = match (album, add) {
        (true, true) => 1,
        (true, false) => 2,
        (false, true) => 3,
        (false, false) => 4,
    };
    let (ename, emembers) = explicit_schema();
    let emembers: Vec<(&str, i32)> = emembers.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let explicit = session.inline_struct(&ename, &emembers, &[(index, items.into_bytes())])?;
    let (pname, pmembers) = edit_schema();
    let pmembers: Vec<(&str, i32)> = pmembers.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    // The tag must be known to this session (an unloaded handle is rejected
    // with UnexpectedError), so list the tags first.
    let tag_name = list(session)
        .await?
        .into_iter()
        .find(|t| t.oid == tag)
        .map(|t| t.name)
        .ok_or_else(|| Error::Unsupported("tag not found".into()))?;
    let mut name_bytes = Writer::new();
    name_bytes.string(&tag_name);
    let params = session.inline_struct(
        &pname,
        &pmembers,
        &[(1, name_bytes.into_bytes()), (2, vec![1]), (3, explicit)],
    )?;

    let mut w = Writer::new();
    w.object_ref(tag).raw(&params);
    let sig = format!(
        "{API}.Library::EditTag({API}.TagBase, {API}.EditTagParameters, \
         Base.ResultCallback<{API}.EditTagResult>)"
    );
    let res = session.call(lib, &sig, &w.into_bytes()).await?;
    tracing::debug!(
        "broker: EditTag result {}",
        session.decode_return(&res.payload).map(|v| format!("{v:?}")).unwrap_or_default()
    );
    Ok(())
}

/// Resolve a stable tag id to this session's handle.
pub async fn find(session: &Session, id: &str) -> Result<u64, Error> {
    list(session)
        .await?
        .into_iter()
        .find(|t| t.id == id)
        .map(|t| t.oid)
        .ok_or_else(|| Error::Unsupported("tag not found".into()))
}

/// Items of an explicit tag (titles of what it holds), for verification.
/// `Library::GetTag(Profile, TagBase)` gives the full `Tag`, then
/// `ExplicitTag::GetItems(TagItemQueryCriteria, cb<Query<TagItem>>)`.
pub async fn items(session: &Session, tag: u64) -> Result<Vec<String>, Error> {
    let (lib, profile) =
        session.with_graph(|g| (library(g), g.objects_of("Profile").map(|p| p.oid).min()));
    let lib = lib.ok_or_else(|| Error::Unsupported("no Library service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile".into()))?;
    let mut w = Writer::new();
    w.object_ref(profile).object_ref(tag);
    let sig = format!(
        "{API}.Library::GetTag({API}.Profile, {API}.TagBase, Base.ResultCallback<{API}.Tag>)"
    );
    let res = session.call(lib, &sig, &w.into_bytes()).await?;
    let full = match session.decode_return(&res.payload)? {
        Value::Ref(oid) => oid,
        other => return Err(Error::Protocol(format!("GetTag returned {other:?}"))),
    };
    let criteria = session.inline_struct(&format!("{API}.TagItemQueryCriteria"), &[], &[])?;
    let sig = format!(
        "{API}.ExplicitTag::GetItems({API}.TagItemQueryCriteria, \
         Base.ResultCallback<{API}.Query<{API}.TagItem>>)"
    );
    let res = session.call(full, &sig, &criteria).await?;
    let oids = list_return(session, &res.payload, "GetItems").await?;
    session.settle(Duration::from_millis(300), Duration::from_secs(2)).await;
    Ok(session.with_graph(|g| {
        oids.into_iter()
            .map(|oid| {
                let direct = title_of(g, oid);
                if !direct.is_empty() {
                    return direct;
                }
                // TagItem wraps the tagged object in one of its fields.
                g.object(oid)
                    .and_then(|o| o.fields.0.iter().find_map(|(_, v)| v.as_ref_id()))
                    .map(|r| title_of(g, r))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| g.describe(oid))
            })
            .collect()
    }))
}

fn title_of(g: &Graph, oid: u64) -> String {
    let Some(o) = g.object(oid) else { return String::new() };
    if let Some(t) = ["Title", "Name"].iter().find_map(|k| o.fields.get(k).and_then(Value::as_str)) {
        return t.to_owned();
    }
    o.fields
        .get("Track")
        .and_then(Value::as_ref_id)
        .and_then(|t| g.object(t))
        .and_then(|t| t.fields.get("Title").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned()
}

/// The most recent plays (read-only), newest first as the Core orders them.
pub async fn history(session: &Session, max: usize) -> Result<Vec<HistoryEntry>, Error> {
    let (lib, profile) = session.with_graph(|g| (library(g), favorites::profile_id(g)));
    let lib = lib.ok_or_else(|| Error::Unsupported("no Library service".into()))?;
    let profile = profile.ok_or_else(|| Error::Unsupported("no Profile".into()))?;
    let criteria = session.inline_struct(&format!("{API}.HistoryQueryCriteria"), &[], &[])?;
    let mut w = Writer::new();
    w.sooid(&profile).raw(&criteria);
    let sig = format!(
        "{API}.Library::HistoryQuery(System.Sooid, {API}.HistoryQueryCriteria, \
         Base.ResultCallback<{API}.Query<{API}.HistoryPlay>>)"
    );
    let res = session.call(lib, &sig, &w.into_bytes()).await?;
    let oids = list_return(session, &res.payload, "HistoryQuery").await?;
    session.settle(Duration::from_millis(300), Duration::from_secs(2)).await;
    Ok(session.with_graph(|g| {
        oids.into_iter()
            .take(max)
            .map(|oid| {
                let o = g.object(oid);
                let int = |k: &str| o.and_then(|o| o.fields.get(k)).and_then(Value::as_i64);
                let album = o
                    .and_then(|o| o.fields.get("Track"))
                    .and_then(Value::as_ref_id)
                    .and_then(|t| g.object(t))
                    .and_then(|t| t.fields.get("Album"))
                    .and_then(Value::as_ref_id)
                    .and_then(|a| g.object(a));
                let astr = |k: &str| {
                    album
                        .and_then(|a| a.fields.get(k))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                HistoryEntry {
                    oid,
                    title: title_of(g, oid),
                    artist: astr("PerformedBy"),
                    album: astr("Title"),
                    played_at_ms: int("Time").map(dotnet_binary_to_unix_ms),
                    seconds_played: int("SecondsPlayed"),
                    from_radio: o
                        .and_then(|o| o.fields.get("IsFromSwim"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    raw: g.describe(oid),
                }
            })
            .collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_time() {
        // Live value: 2026-11-30 17:37:26 UTC.
        assert_eq!(dotnet_binary_to_unix_ms(5251002588887440259) / 1000, 1796060246);
    }

    #[test]
    fn schemas() {
        let (n, m) = explicit_schema();
        assert_eq!(n, "Sooloos.Broker.Api.EditExplicitTagParameters");
        assert_eq!(
            m[2].0,
            "System.Collections.Generic.IList<Sooloos.Broker.Api.TrackBase> Sooloos.Broker.Api.EditExplicitTagParameters::AddTracks"
        );
        let (_, p) = edit_schema();
        assert_eq!(
            p[2].0,
            "Sooloos.Broker.Api.EditExplicitTagParameters Sooloos.Broker.Api.EditTagParameters::EditExplicitTag"
        );
    }
}
