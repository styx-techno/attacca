//! Diagnostic CLI: SOOD discovery, MOO registration/pairing, zone
//! subscription, and transport control against a live Roon Core.
//!
//! This is the debugging counterpart to the `attacca` desktop app. It pairs
//! as its own extension so the two never fight over one Core connection.

use attacca_core::{ControlAction, RoonEvent, Zone, ZoneEvent};
use std::time::Duration;

const USAGE: &str = "\
attacca-cli — diagnostic CLI for Attacca, a native Roon client for Linux

USAGE:
    attacca-cli [OPTIONS] [COMMAND]

COMMANDS:
    watch              Pair, then stream zone / now-playing events (default)
    discover           Raw SOOD sweep: list Cores with host, port and version
    toggle [ZONE]      Play/pause a zone (matched by name substring), then exit
    queue [ZONE]       Print a zone's queue via the official API, then exit
    help               Show this message

EXPERIMENTAL (Roon's internal protocol on TCP 9332 — may break with any
Roon update; no pairing needed, the Core is found via SOOD):
    x-zones [-v]       List zones as the internal protocol sees them (-v: all fields)
    x-queue ZONE [-v]  Print a zone's queue with TransportItemIds (-v: diagnostics)
    x-obj OID…         Describe objects of the internal graph by handle
    x-tree OID [DEPTH] Describe an object and what it references
    x-find TYPE        Describe objects whose type name contains TYPE
    x-remove ZONE ID…  Remove queue items (ids as printed by `queue`)
    x-move ZONE ID before|after ID
                       Move a queue item relative to another
    x-clear ZONE       Remove everything after the current track
    x-playlists        List playlists
    x-pl-save ZONE NAME        Save the zone's queue as a new playlist
    x-pl-add ZONE PLAYLIST     Append the playing track to a playlist (by handle)
    x-pl-items PLAYLIST        List a playlist's items
    x-pl-remove PLAYLIST ID…   Remove items (by PlaylistItemId, the \"id\" column)
    x-pl-delete PLAYLIST       Delete a playlist named \"Attacca test...\" (test cleanup)
    x-radio ZONE       List the tracks Roon Radio has lined up
    x-radio-start ZONE [SEED_ZONE]
                       Start Roon Radio from the track playing in SEED_ZONE
                       (default ZONE). REPLACES the queue of ZONE
    x-radio-now ZONE   Let Roon Radio take over now (Zone::AutoSwimNow)
    x-album-title ZONE set TITLE|clear
                       Set a local title for the playing album, or drop that edit
    x-signal ZONE      Show the zone's signal path (while playing)
    x-tags             List tags
    x-tag ZONE TAG track|album add|remove
                       Add/remove the playing track or album to a tag (by handle)
    x-tag-items TAG    List what a tag holds
    x-history [N] [-v] Show the last N plays (default 10)
    x-fav ZONE [-v | track|album on|off]
                       Show or set the favorite state of the playing track/album

OPTIONS:
    --host <IP>        Skip discovery and connect directly to this host
    --port <N>         Port for --host (the Core's SOOD `http_port`, e.g. 9330)
    -h, --help         Show this message

NOTES:
    On first run, approve \"Attacca CLI\" in Roon's Settings -> Extensions.
    Pairing tokens are stored separately from the desktop app's.
    Set RUST_LOG=debug for protocol-level logging.

    The desktop app is a separate binary: `attacca`.";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut command: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--host" => host = it.next(),
            "--port" => port = it.next().and_then(|p| p.parse().ok()),
            _ => command.push(arg),
        }
    }

    match command.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("discover") => discover().await,
        Some("toggle") => {
            let filter = command.get(1).cloned();
            with_core(host, port, |core| async move {
                toggle(core, filter).await
            })
            .await
        }
        Some("queue") => {
            let filter = command.get(1).cloned();
            with_core(host, port, |core| async move { queue(core, filter).await }).await
        }
        Some(x) if x.starts_with("x-") => experimental(host, &command).await,
        None | Some("watch") => {
            with_core(host, port, |core| async move { watch(core).await }).await
        }
        Some(other) => {
            eprintln!("{USAGE}\n");
            anyhow::bail!("unknown command: {other}")
        }
    }
}

/// Raw SOOD sweep. Prints every Core response for ~5 seconds, then exits.
/// This is the ground truth for the "which port does the Core listen on" question:
/// the SOOD response advertises the MOO/WebSocket port as `http_port`.
async fn discover() -> anyhow::Result<()> {
    let (discovery, mut cores) = roon_sood::SoodDiscovery::start().await?;
    println!("SOOD query sent (UDP {} / multicast — waiting 5s for responses)…", 9003);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut seen = std::collections::HashSet::new();
    loop {
        match tokio::time::timeout_at(deadline, cores.recv()).await {
            Ok(Ok(core)) => {
                if seen.insert(core.core_id.clone()) {
                    println!(
                        "  core \"{}\"  {}:{}  version: {}  id: {}",
                        core.name.as_deref().unwrap_or("?"),
                        core.host,
                        core.http_port,
                        core.display_version.as_deref().unwrap_or("?"),
                        core.core_id,
                    );
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    discovery.stop().await;
    if seen.is_empty() {
        println!("No Roon Core found. Is one running on this network?");
    }
    Ok(())
}

/// Build the client, obtain a paired Core (via discovery or --host/--port),
/// then run `f` with it.
async fn with_core<F, Fut>(host: Option<String>, port: Option<u16>, f: F) -> anyhow::Result<()>
where
    F: FnOnce(attacca_core::Core) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    println!("Token store: {}", attacca_core::cli_token_store_path().display());
    let client = attacca_core::build_cli_client()?;
    let mut events = client.events();

    if let (Some(host), Some(port)) = (host, port) {
        println!("Connecting to {host}:{port}…");
        let core = client.connect(&host, port).await?;
        return f(core).await;
    }

    println!("Discovering Roon Core… (first run: approve \"Attacca CLI\" in Roon Settings → Extensions)");
    client.start_discovery().await?;
    loop {
        match events.recv().await? {
            RoonEvent::CoreFound { core_id, display_name } => {
                println!("  found core \"{display_name}\" ({core_id}) — registering…");
            }
            RoonEvent::CorePaired(core) => {
                println!("  paired with \"{}\"", core.display_name());
                return f(core).await;
            }
            RoonEvent::CoreLost { core_id } => println!("  lost core {core_id}"),
            RoonEvent::CoreUnpaired { core_id } => println!("  unpaired from {core_id}"),
        }
    }
}

/// Subscribe to zones and stream events until Ctrl-C.
async fn watch(core: attacca_core::Core) -> anyhow::Result<()> {
    let transport = core.transport();
    let mut zones = transport.subscribe_zones().await?;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            event = zones.recv() => {
                let Some(event) = event else { break };
                match event {
                    ZoneEvent::Initial(zones) => {
                        println!("── {} zone(s) ──", zones.len());
                        zones.iter().for_each(print_zone);
                    }
                    ZoneEvent::Changed(zones) => {
                        for z in &zones {
                            let np = z
                                .now_playing
                                .as_ref()
                                .map(|np| np.one_line.line1.as_str())
                                .unwrap_or("–");
                            println!("[{}] {:?}  {}", z.display_name, z.state, np);
                        }
                    }
                    ZoneEvent::Added(zones) => zones.iter().for_each(print_zone),
                    ZoneEvent::Removed(ids) => {
                        ids.iter().for_each(|id| println!("[removed] {id}"))
                    }
                    ZoneEvent::Seeked(_) => {} // too chatty for the spike
                }
            }
        }
    }
    Ok(())
}

/// Play/pause the first zone whose name contains `filter` (or the first zone).
async fn toggle(core: attacca_core::Core, filter: Option<String>) -> anyhow::Result<()> {
    let transport = core.transport();
    let mut zones = transport.subscribe_zones().await?;

    while let Some(event) = zones.recv().await {
        if let ZoneEvent::Initial(zones) = event {
            let zone = zones
                .iter()
                .find(|z| match &filter {
                    Some(f) => z.display_name.to_lowercase().contains(&f.to_lowercase()),
                    None => true,
                })
                .ok_or_else(|| anyhow::anyhow!("no zone matching {filter:?}"))?;
            println!("PlayPause → \"{}\" (was {:?})", zone.display_name, zone.state);
            transport.control(&zone.zone_id, ControlAction::PlayPause).await?;
            tokio::time::sleep(Duration::from_millis(750)).await;
            return Ok(());
        }
    }
    Ok(())
}

fn print_zone(zone: &Zone) {
    println!("  {}  [{:?}]", zone.display_name, zone.state);
    for output in &zone.outputs {
        let vol = output
            .volume
            .as_ref()
            .map(|v| format!("  vol {}/{}", v.value, v.max))
            .unwrap_or_default();
        println!("    ↳ {} ({}){vol}", output.display_name, output.output_id);
        println!("      can group with: {:?}", output.can_group_with_output_ids);
    }
    if let Some(np) = &zone.now_playing {
        println!("    ♪ {}", np.one_line.line1);
    }
}

/// Print the selected zone's queue as the official API reports it.
async fn queue(core: attacca_core::Core, filter: Option<String>) -> anyhow::Result<()> {
    let transport = core.transport();
    let mut zones = transport.subscribe_zones().await?;
    let zone = loop {
        match zones.recv().await {
            Some(ZoneEvent::Initial(zs)) => break pick_zone(&zs, &filter)?,
            Some(_) => continue,
            None => anyhow::bail!("zone subscription ended"),
        }
    };
    println!("queue of \"{}\" (zone_id {})", zone.display_name, zone.zone_id);
    let (_key, mut rx) = transport.subscribe_queue(&zone.zone_id, 100).await?;
    if let Some(attacca_core::QueueEvent::Subscribed(items)) = rx.recv().await {
        for it in items {
            println!("  {:>8}  {}", it.queue_item_id, it.one_line.line1);
        }
    }
    Ok(())
}

fn pick_zone(zones: &[Zone], filter: &Option<String>) -> anyhow::Result<Zone> {
    zones
        .iter()
        .find(|z| match filter {
            Some(f) => z.display_name.to_lowercase().contains(&f.to_lowercase()),
            None => true,
        })
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no zone matching {filter:?}"))
}

/// The first Core SOOD finds (or the one at `host`), as a broker target.
async fn broker_target(host: Option<String>) -> anyhow::Result<attacca_broker::Target> {
    let (discovery, mut cores) = roon_sood::SoodDiscovery::start().await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut found = None;
    while let Ok(Ok(core)) = tokio::time::timeout_at(deadline, cores.recv()).await {
        if host.as_deref().is_none_or(|h| core.host.to_string() == h) {
            found = Some(core);
            break;
        }
    }
    discovery.stop().await;
    let core = found.ok_or_else(|| anyhow::anyhow!("no Roon Core found via SOOD"))?;
    let id = attacca_broker::server_broker_id(&core.core_id).ok_or_else(|| {
        anyhow::anyhow!("core id {:?} is not a UUID; set ATTACCA_BROKER_ID", core.core_id)
    })?;
    println!(
        "core \"{}\" at {} ({})",
        core.name.as_deref().unwrap_or("?"),
        core.host,
        core.display_version.as_deref().unwrap_or("?")
    );
    Ok(attacca_broker::Target {
        host: core.host.to_string(),
        server_broker_id: id,
        client_name: "Attacca CLI".into(),
    })
}

async fn experimental(host: Option<String>, command: &[String]) -> anyhow::Result<()> {
    use attacca_broker::{queue as q, Placement, Session};

    let target = broker_target(host).await?;
    let (target_host, broker_id) = (target.host.clone(), target.server_broker_id);
    let session =
        Session::connect(&target.host, target.server_broker_id, &target.client_name).await?;
    let n = q::probe(&session).await?;
    println!("internal protocol OK: {n} zone(s), {} object(s) in the graph", session.with_graph(|g| g.len()));
    let zones = q::zones(&session);

    let zone_arg = command.get(1);
    let zone_id = || -> anyhow::Result<String> {
        let f = zone_arg.ok_or_else(|| anyhow::anyhow!("missing ZONE"))?.to_lowercase();
        zones
            .iter()
            .find(|(id, name)| name.to_lowercase().contains(&f) || id.starts_with(&f))
            .map(|(id, _)| id.clone())
            .ok_or_else(|| anyhow::anyhow!("no zone matching {f:?}; try x-zones"))
    };
    let ids = |args: &[String]| -> anyhow::Result<Vec<u64>> {
        args.iter()
            .map(|a| a.parse().map_err(|_| anyhow::anyhow!("not a queue item id: {a}")))
            .collect()
    };
    let print_queue = |entries: &[q::QueueEntry]| {
        for e in entries {
            let id = e.id.map_or("?".into(), |v| v.to_string());
            println!("  {:>8}  oid {}{}", id, e.oid, if e.is_current { "  (current)" } else { "" });
        }
    };

    match command[0].as_str() {
        "x-zones" => {
            for (id, name) in &zones {
                println!("  {id}  {name}");
            }
            if command.get(1).map(String::as_str) == Some("-v") {
                for d in q::describe_zones(&session) {
                    println!("  {d}");
                }
            }
        }
        "x-fav" => {
            use attacca_broker::favorites as f;
            let z = zone_id()?;
            let np = f::now_playing(&session, &z).await?;
            println!(
                "now playing: {:?} (track id {:?}, favorite {}) on {:?} (album id {:?}, favorite {})",
                np.title, np.track_id, np.track_favorite, np.album_title, np.album_id, np.album_favorite
            );
            if let [what, state] = &command[2..] {
                let target = match what.as_str() {
                    "track" => f::Target::Track,
                    "album" => f::Target::Album,
                    _ => anyhow::bail!("usage: x-fav ZONE [track|album on|off]"),
                };
                let on = match state.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => anyhow::bail!("usage: x-fav ZONE [track|album on|off]"),
                };
                f::set_favorite(&session, &np, target, on).await?;
                println!("FavoriteOrBan sent; re-reading in a new session…");
                drop(session);
                tokio::time::sleep(Duration::from_millis(800)).await;
                let s2 = Session::connect(&target_host, broker_id, "Attacca CLI").await?;
                q::probe(&s2).await?;
                let np2 = f::now_playing(&s2, &z).await?;
                println!("track favorite {} / album favorite {}", np2.track_favorite, np2.album_favorite);
                for d in f::describe_now_playing(&s2, &np2) {
                    println!("  {d}");
                }
                return Ok(());
            }
            if command.get(2).map(String::as_str) == Some("-v") {
                for d in f::describe_now_playing(&session, &np) {
                    println!("  {d}");
                }
            }
        }
        "x-playlists" => {
            for p in attacca_broker::playlists::list(&session).await? {
                println!(
                    "  {:>8}  {}{}  ({} items)",
                    p.oid,
                    p.name,
                    if p.writable { "" } else { " [read-only]" },
                    p.item_count.map_or("?".into(), |c| c.to_string())
                );
            }
        }
        "x-album-title" => {
            use attacca_broker::metadata::{edit_album_title, TitleEdit};
            let z = zone_id()?;
            let edit = match (command.get(2).map(String::as_str), command.get(3)) {
                (Some("set"), Some(t)) => TitleEdit::Set(t.clone()),
                (Some("clear"), _) => TitleEdit::Clear,
                _ => anyhow::bail!("usage: x-album-title ZONE set TITLE|clear"),
            };
            let np = attacca_broker::favorites::now_playing(&session, &z).await?;
            let id = np.album_id.ok_or_else(|| anyhow::anyhow!("no album id"))?;
            println!("album {:?} (id {id}): {edit:?}", np.album_title);
            edit_album_title(&session, id, &edit).await?;
            println!("Library::Edit accepted; re-reading in a new session\u{2026}");
            drop(session);
            let s2 = Session::connect(&target_host, broker_id, "Attacca CLI").await?;
            q::probe(&s2).await?;
            let np2 = attacca_broker::favorites::now_playing(&s2, &z).await?;
            println!("album title now {:?}", np2.album_title);
        }
        "x-signal" => {
            use attacca_broker::signal_path;
            let z = zone_id()?;
            let sp = signal_path::get(&session, &z).await?;
            println!("quality: {} ({})", signal_path::quality_name(sp.quality), sp.quality);
            for st in sp.steps {
                println!("  [{}] {}", signal_path::quality_name(st.quality), st.text);
            }
        }
        "x-tags" => {
            for t in attacca_broker::tags::list(&session).await? {
                println!("  {:>8}  {}  {}", t.oid, t.id, t.name);
            }
        }
        "x-tag" => {
            let z = zone_id()?;
            let tag = ids(&command[2..3])?[0];
            let album = match command.get(3).map(String::as_str) {
                Some("track") => false,
                Some("album") => true,
                _ => anyhow::bail!("usage: x-tag ZONE TAG track|album add|remove"),
            };
            let add = match command.get(4).map(String::as_str) {
                Some("add") => true,
                Some("remove") => false,
                _ => anyhow::bail!("usage: x-tag ZONE TAG track|album add|remove"),
            };
            let np = attacca_broker::favorites::now_playing(&session, &z).await?;
            println!(
                "{} {:?} {} tag {tag}",
                if add { "adding" } else { "removing" },
                if album { &np.album_title } else { &np.title },
                if add { "to" } else { "from" }
            );
            attacca_broker::tags::tag_playing(&session, tag, &np, album, add).await?;
            println!("EditTag accepted");
        }
        "x-tag-items" => {
            let tag = ids(&command[1..2])?[0];
            attacca_broker::tags::list(&session).await?;
            let v = attacca_broker::tags::items(&session, tag).await?;
            println!("{} item(s)", v.len());
            for t in v {
                println!("  {t}");
            }
        }
        "x-history" => {
            let n = command.get(1).and_then(|n| n.parse().ok()).unwrap_or(10);
            let verbose = command.iter().any(|a| a == "-v");
            let v = attacca_broker::tags::history(&session, n).await?;
            for (i, h) in v.iter().enumerate() {
                println!("  {:>3}  {}", i + 1, h.title);
                if verbose {
                    println!("       {}", h.raw);
                }
            }
        }
        "x-radio" => {
            let z = zone_id()?;
            let v = attacca_broker::radio::upcoming(&session, &z).await?;
            println!("{} upcoming radio track(s)", v.len());
            for t in v {
                println!("  {t}");
            }
        }
        "x-radio-start" => {
            // x-radio-start ZONE [SEED_ZONE]: seed with the track playing in
            // SEED_ZONE (default: ZONE itself).
            let z = zone_id()?;
            let seed = match command.get(2) {
                Some(f) => {
                    let f = f.to_lowercase();
                    zones
                        .iter()
                        .find(|(id, name)| name.to_lowercase().contains(&f) || id.starts_with(&f))
                        .map(|(id, _)| id.clone())
                        .ok_or_else(|| anyhow::anyhow!("no zone matching {f:?}"))?
                }
                None => z.clone(),
            };
            let np = attacca_broker::favorites::now_playing(&session, &seed).await?;
            println!("starting radio in {z} from {:?}", np.title);
            attacca_broker::radio::start_from_track(&session, &z, &np).await?;
            println!("PlaySwim accepted");
        }
        "x-radio-now" => {
            let z = zone_id()?;
            attacca_broker::radio::auto_swim_now(&session, &z)?;
            tokio::time::sleep(Duration::from_millis(800)).await;
            println!("AutoSwimNow sent");
        }
        "x-pl-save" => {
            let z = zone_id()?;
            let name = command.get(2).ok_or_else(|| anyhow::anyhow!("usage: x-pl-save ZONE NAME"))?;
            let oid = attacca_broker::playlists::save_queue(&session, &z, name).await?;
            println!("created playlist {oid} {:?}", attacca_broker::playlists::name_of(&session, oid));
        }
        "x-pl-add" => {
            // x-pl-add ZONE PLAYLIST_OID: append the playing track
            let z = zone_id()?;
            let pl = ids(&command[2..3])?[0];
            let np = attacca_broker::favorites::now_playing(&session, &z).await?;
            println!("adding {:?} to {:?}", np.title, attacca_broker::playlists::name_of(&session, pl));
            attacca_broker::playlists::add_track(&session, pl, &np).await?;
            tokio::time::sleep(Duration::from_millis(800)).await;
            for it in attacca_broker::playlists::items(&session, pl).await? {
                println!("  item {:>8}  id {:?}  {}", it.oid, it.item_id, it.title);
            }
        }
        "x-pl-items" => {
            let pl = ids(&command[1..2])?[0];
            for it in attacca_broker::playlists::items(&session, pl).await? {
                println!("  item {:>8}  id {:?}  {}", it.oid, it.item_id, it.title);
            }
        }
        "x-pl-remove" => {
            let pl = ids(&command[1..2])?[0];
            let its: Vec<i64> = command[2..]
                .iter()
                .map(|a| a.parse().map_err(|_| anyhow::anyhow!("item id {a:?} is not a number")))
                .collect::<anyhow::Result<_>>()?;
            let n = attacca_broker::playlists::remove_items(&session, pl, &its).await?;
            println!("removing {n} item(s)");
            tokio::time::sleep(Duration::from_millis(800)).await;
            for it in attacca_broker::playlists::items(&session, pl).await? {
                println!("  item {:>8}  id {:?}  {}", it.oid, it.item_id, it.title);
            }
        }
        "x-pl-delete" => {
            // Safety: only playlists whose name starts with "Attacca test".
            let pl = ids(&command[1..2])?[0];
            let name = attacca_broker::playlists::name_of(&session, pl).unwrap_or_default();
            if !name.starts_with("Attacca test") {
                anyhow::bail!("refusing to delete {name:?}: only \"Attacca test…\" playlists");
            }
            attacca_broker::playlists::delete(&session, pl).await?;
            println!("deleted {name:?}");
        }
        "x-tree" => {
            let depth = command.get(2).and_then(|d| d.parse().ok()).unwrap_or(3);
            let oid = ids(&command[1..2])?[0];
            let mut out = Vec::new();
            session.with_graph(|g| g.tree(oid, depth, &mut out, 1));
            out.iter().for_each(|l| println!("{l}"));
        }
        "x-find" => {
            let needle = command.get(1).ok_or_else(|| anyhow::anyhow!("usage: x-find TYPE"))?;
            let found = session.with_graph(|g| g.find_types(needle));
            for d in q::describe(&session, &found[..found.len().min(40)]) {
                println!("  {d}");
            }
            println!("{} object(s)", found.len());
        }
        "x-obj" => {
            for d in q::describe(&session, &ids(&command[1..])?) {
                println!("  {d}");
            }
        }
        "x-queue" => {
            let z = zone_id()?;
            let entries = q::items(&session, &z).await?;
            println!("{} item(s)", entries.len());
            print_queue(&entries[..entries.len().min(30)]);
            if command.get(2).map(String::as_str) == Some("-v") {
                let first: Vec<u64> = entries.iter().take(5).map(|e| e.oid).collect();
                for d in q::describe(&session, &first) {
                    println!("  {d}");
                }
                match q::items_query_diag(&session, &z).await {
                    Ok(d) => println!("  ItemsQuery: {d}"),
                    Err(e) => println!("  ItemsQuery failed: {e}"),
                }
            }
        }
        "x-remove" => {
            let z = zone_id()?;
            q::remove(&session, &z, &ids(&command[2..])?).await?;
            settle_then_print(&session, &z, print_queue).await?;
        }
        "x-move" => {
            let z = zone_id()?;
            let (item, rel, anchor) = match &command[2..] {
                [a, r, b] => (ids(std::slice::from_ref(a))?[0], r.as_str(), ids(std::slice::from_ref(b))?[0]),
                _ => anyhow::bail!("usage: x-move ZONE ID before|after ID"),
            };
            let to = match rel {
                "before" => Placement::Before(anchor),
                "after" => Placement::After(anchor),
                _ => anyhow::bail!("expected before or after, got {rel}"),
            };
            q::move_items(&session, &z, &[item], to).await?;
            settle_then_print(&session, &z, print_queue).await?;
        }
        "x-clear" => {
            let z = zone_id()?;
            let n = q::clear_upcoming(&session, &z).await?;
            println!("removing {n} upcoming item(s)");
            settle_then_print(&session, &z, print_queue).await?;
        }
        other => anyhow::bail!("unknown command: {other}"),
    }
    Ok(())
}

async fn settle_then_print(
    session: &attacca_broker::Session,
    zone_id: &str,
    print: impl Fn(&[attacca_broker::queue::QueueEntry]),
) -> anyhow::Result<()> {
    tokio::time::sleep(Duration::from_millis(800)).await;
    println!("queue now:");
    print(&attacca_broker::queue::items(session, zone_id).await?);
    Ok(())
}
