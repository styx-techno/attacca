//! Queue editing — the first feature on top of the internal protocol.
//!
//! Items are addressed by the official API's `queue_item_id`, which is the
//! Core's `TransportItemId`; zones by the official `zone_id`, which is the hex
//! form of the zone's `Sooid`. Both are mapped to this session's ephemeral
//! object handles right before each edit, so nothing stale is ever used.

use crate::graph::{Graph, Value};
use crate::session::{Error, Session};
use crate::wire::Writer;
use std::time::Duration;

const API: &str = "Sooloos.Broker.Api";

fn sig(method: &str) -> String {
    format!("{API}.Queue::{method}")
}

fn get_items_sig() -> String {
    sig(&format!(
        "GetItems(Base.ResultCallback<System.Collections.Generic.IList<{API}.TransportItem>>)"
    ))
}
fn remove_items_sig() -> String {
    sig(&format!(
        "RemoveItems(System.Collections.Generic.IEnumerable<{API}.TransportItem>)"
    ))
}
fn move_items_sig() -> String {
    sig(&format!(
        "MoveItems(System.Collections.Generic.IEnumerable<{API}.TransportItem>, \
         {API}.InsertionPoint, {API}.TransportItem, Base.ResultCallback)"
    ))
}

/// `Sooloos.Broker.Api.InsertionPoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    Before(u64),
    After(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    /// This session's object handle.
    pub oid: u64,
    /// `TransportItemId` (= official `queue_item_id`), when the Core sent it.
    pub id: Option<u64>,
    pub is_current: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The zone object's handle for an official `zone_id`.
pub(crate) fn find_zone(g: &Graph, zone_id: &str) -> Option<u64> {
    let want = zone_id.to_ascii_lowercase();
    g.objects_of("Zone")
        .find(|z| {
            z.fields
                .get("ZoneId")
                .and_then(Value::as_bytes)
                .is_some_and(|b| hex(b) == want)
        })
        .map(|z| z.oid)
}

fn zones_ready(g: &Graph) -> bool {
    g.objects_of("Zone")
        .any(|z| z.fields.get("ZoneId").is_some() && z.fields.get("Queue").is_some())
}

/// Wait for the initial graph, then check that it looks like what this code
/// was written against. Errors mean "turn the feature off", not "retry".
pub async fn probe(session: &Session) -> Result<usize, Error> {
    if !session.wait_for(Duration::from_secs(8), zones_ready).await {
        return Err(Error::Unsupported(
            "no zones with a ZoneId and Queue in the Core's object graph".into(),
        ));
    }
    session
        .settle(Duration::from_millis(300), Duration::from_secs(3))
        .await;
    Ok(session.with_graph(|g| g.objects_of("Zone").count()))
}

/// `Queue::ItemsQuery`, described — diagnostics only.
pub async fn items_query_diag(session: &Session, zone_id: &str) -> Result<String, Error> {
    let queue = queue_oid(session, zone_id)?;
    let res = session
        .call(
            queue,
            &sig(&format!(
                "ItemsQuery(Base.ResultCallback<{API}.Query<{API}.TransportItem>>)"
            )),
            &[],
        )
        .await?;
    let ret = session.decode_return(&res.payload)?;
    session
        .settle(Duration::from_millis(500), Duration::from_secs(3))
        .await;
    Ok(match ret {
        Value::Ref(oid) => session.with_graph(|g| {
            let mut out = g.describe(oid);
            if let Some((_, items)) = g.object(oid).and_then(|o| o.items.as_ref()) {
                for it in items.iter().take(5).filter_map(Value::as_ref_id) {
                    out.push_str(&format!("\n    {}", g.describe(it)));
                }
            }
            out
        }),
        other => format!("{other:?}"),
    })
}

/// Describe objects by id, for diagnostics.
pub fn describe(session: &Session, oids: &[u64]) -> Vec<String> {
    session.with_graph(|g| oids.iter().map(|o| g.describe(*o)).collect())
}

/// Full description of each zone object, for diagnostics.
pub fn describe_zones(session: &Session) -> Vec<String> {
    session.with_graph(|g| g.objects_of("Zone").map(|z| g.describe(z.oid)).collect())
}

/// Zone handles with their official ids and names, for diagnostics.
/// A zone's display name. Current Cores carry no name on the Zone itself;
/// it lives on the zone's endpoints (`Zone.Endpoints` → `Endpoint.Name`),
/// joined with " + " for grouped zones.
fn zone_name(g: &crate::graph::Graph, z: &crate::graph::Object) -> String {
    if let Some(n) = ["Name", "DisplayName"]
        .iter()
        .find_map(|k| z.fields.get(k).and_then(Value::as_str))
    {
        return n.to_owned();
    }
    z.fields
        .get("Endpoints")
        .and_then(Value::as_ref_id)
        .and_then(|l| g.object(l))
        .and_then(|l| l.items.as_ref())
        .map(|(_, items)| {
            items
                .iter()
                .filter_map(Value::as_ref_id)
                .filter_map(|e| g.object(e))
                .filter_map(|e| e.fields.get("Name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" + ")
        })
        .unwrap_or_default()
}

pub fn zones(session: &Session) -> Vec<(String, String)> {
    session.with_graph(|g| {
        g.objects_of("Zone")
            .filter_map(|z| {
                let id = hex(z.fields.get("ZoneId")?.as_bytes()?);
                Some((id, zone_name(g, z)))
            })
            .collect()
    })
}

fn queue_oid(session: &Session, zone_id: &str) -> Result<u64, Error> {
    session.with_graph(|g| {
        let zone = find_zone(g, zone_id)
            .ok_or_else(|| Error::Unsupported(format!("zone {zone_id} not in the object graph")))?;
        g.object(zone)
            .and_then(|z| z.fields.get("Queue"))
            .and_then(Value::as_ref_id)
            .ok_or_else(|| Error::Unsupported("zone has no Queue reference".into()))
    })
}

/// `Queue::GetItems` — the queue as this session sees it, in order.
pub async fn items(session: &Session, zone_id: &str) -> Result<Vec<QueueEntry>, Error> {
    let queue = queue_oid(session, zone_id)?;
    let res = session.call(queue, &get_items_sig(), &[]).await?;
    let refs = session
        .with_graph(|g| g.decode_list_return(&res.payload))
        .map_err(|e| Error::Protocol(format!("GetItems: {e}")))?;
    // Item objects the session has not seen yet may be pushed right after.
    if let Some(first) = refs.first().and_then(Value::as_ref_id) {
        session
            .wait_for(Duration::from_millis(1500), |g| g.object(first).is_some())
            .await;
    }
    session.with_graph(|g| {
        let entries: Vec<QueueEntry> = refs
            .iter()
            .filter_map(Value::as_ref_id)
            .map(|oid| {
                let f = g.object(oid).map(|o| &o.fields);
                QueueEntry {
                    oid,
                    id: f
                        .and_then(|f| f.get("TransportItemId"))
                        .and_then(Value::as_i64)
                        .map(|v| v as u64),
                    is_current: f
                        .and_then(|f| f.get("IsCurrent"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            })
            .collect();
        if let Some(first) = entries.first() {
            tracing::debug!("broker: first queue item {}", g.describe(first.oid));
        }
        Ok(entries)
    })
}

/// Map official ids to handles. Every id must resolve: editing the wrong
/// track is worse than refusing.
fn resolve(entries: &[QueueEntry], ids: &[u64]) -> Result<Vec<u64>, Error> {
    ids.iter()
        .map(|id| {
            entries
                .iter()
                .find(|e| e.id == Some(*id))
                .map(|e| e.oid)
                .ok_or_else(|| {
                    Error::Unsupported(format!(
                        "queue item {id} not found (the Core did not send TransportItemIds \
                         matching the official API)"
                    ))
                })
        })
        .collect()
}

/// `Queue::RemoveItems`. Fire-and-forget on the wire; the change shows up
/// in the official queue subscription.
pub async fn remove(session: &Session, zone_id: &str, ids: &[u64]) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    let queue = queue_oid(session, zone_id)?;
    let entries = items(session, zone_id).await?;
    let oids = resolve(&entries, ids)?;
    let mut w = Writer::new();
    w.ref_collection(&oids);
    session.call_no_reply(queue, &remove_items_sig(), &w.into_bytes())
}

/// `Queue::MoveItems` relative to another item. The Core answers, so a
/// rejected move surfaces as an error.
pub async fn move_items(
    session: &Session,
    zone_id: &str,
    ids: &[u64],
    to: Placement,
) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    let queue = queue_oid(session, zone_id)?;
    let entries = items(session, zone_id).await?;
    let oids = resolve(&entries, ids)?;
    let (point, anchor) = match to {
        Placement::After(id) => (2, id),
        Placement::Before(id) => (3, id),
    };
    if ids.contains(&anchor) {
        return Ok(()); // moving an item relative to itself
    }
    let anchor = resolve(&entries, &[anchor])?[0];
    let mut w = Writer::new();
    w.ref_collection(&oids).enum_value(point).object_ref(anchor);
    session.call(queue, &move_items_sig(), &w.into_bytes()).await?;
    Ok(())
}

/// Remove everything after the current track (the current one keeps
/// playing). Built on `RemoveItems` so its effect is exactly what it says;
/// `Queue::RemoveAll` has unverified semantics.
pub async fn clear_upcoming(session: &Session, zone_id: &str) -> Result<usize, Error> {
    let queue = queue_oid(session, zone_id)?;
    let entries = items(session, zone_id).await?;
    let cur = entries.iter().position(|e| e.is_current).unwrap_or(0);
    let oids: Vec<u64> = entries.iter().skip(cur + 1).map(|e| e.oid).collect();
    if oids.is_empty() {
        return Ok(0);
    }
    let mut w = Writer::new();
    w.ref_collection(&oids);
    session.call_no_reply(queue, &remove_items_sig(), &w.into_bytes())?;
    Ok(oids.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_match_the_catalog() {
        assert_eq!(
            remove_items_sig(),
            "Sooloos.Broker.Api.Queue::RemoveItems(System.Collections.Generic.IEnumerable<Sooloos.Broker.Api.TransportItem>)"
        );
        assert_eq!(
            move_items_sig(),
            "Sooloos.Broker.Api.Queue::MoveItems(System.Collections.Generic.IEnumerable<Sooloos.Broker.Api.TransportItem>, Sooloos.Broker.Api.InsertionPoint, Sooloos.Broker.Api.TransportItem, Base.ResultCallback)"
        );
        assert_eq!(
            get_items_sig(),
            "Sooloos.Broker.Api.Queue::GetItems(Base.ResultCallback<System.Collections.Generic.IList<Sooloos.Broker.Api.TransportItem>>)"
        );
    }

    #[test]
    fn resolve_refuses_unknown_ids() {
        let e = [
            QueueEntry { oid: 10, id: Some(1), is_current: true },
            QueueEntry { oid: 11, id: Some(2), is_current: false },
        ];
        assert_eq!(resolve(&e, &[2, 1]).unwrap(), vec![11, 10]);
        assert!(resolve(&e, &[3]).is_err());
    }
}
