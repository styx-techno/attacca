//! Background worker: owns the Roon client on a tokio runtime and mirrors
//! state into the QObject via `CxxQtThread::queue`.

use crate::bridge::qobject::App;
use attacca_core::{
    Browse, BrowseOptions, BrowseResult, ControlAction, Core, LoadOptions, QueueEvent, QueueItem,
    QueueOperation, RoonEvent, SeekMode, VolumeMode, Zone, ZoneEvent,
};
use core::pin::Pin;
use cxx_qt::CxxQtThread;
use cxx_qt_lib::{QList, QString, QStringList};
use crate::mpris::{self, MprisServer, NowPlaying as MprisNow};
use std::collections::HashMap;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Debug)]
pub enum Cmd {
    SelectZone(usize),
    PlayPause,
    Next,
    Previous,
    SetVolume(f64),
    Seek(f64),
    BrowseHome,
    BrowseInto(String),
    BrowseBack,
    Search(String),
    LoadMore,
    PlayFromHere(u64),
    GroupInfo,
    ApplyGrouping(Vec<String>),
    SetShuffle(bool),
    SetLoop(String),
    SetRadio(bool),
    RaiseWindow,
    /// Opt in/out of features using Roon's internal protocol.
    SetExperimental(bool),
    QueueRemove(u64),
    QueueMove { id: u64, anchor: u64, after: bool },
    QueueClearUpcoming,
    SetFavorite { album: bool, on: bool },
    ListPlaylists,
    SaveQueue(String),
    AddPlayingToPlaylist(String),
    StartRadio,
    SignalPath,
    History,
    ListTags,
    TagPlaying { id: String, album: bool },
    /// `Some(title)` renames the playing album, `None` restores its title.
    RenameAlbum(Option<String>),
    /// Navigate from the browse root through items with these titles, e.g.
    /// ["Library", "Albums"]; only the final list reaches the UI.
    BrowsePath(Vec<String>),
    /// Run an item of the open action popup (Play Now, Queue, …).
    RunAction(String),
    /// The action popup closed without a choice.
    DismissActions,
    /// Play an item now, through its action list, without showing it.
    PlayNow(String),
}

const PAGE_SIZE: u32 = 100;

pub fn run(qt: CxxQtThread<App>, cmd_tx: UnboundedSender<Cmd>, rx: UnboundedReceiver<Cmd>) {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            set_state(&qt, &format!("error: {e}"));
            return;
        }
    };
    if let Err(e) = rt.block_on(main_loop(&qt, cmd_tx, rx)) {
        tracing::error!("worker exited: {e}");
        set_state(&qt, &format!("error: {e}"));
    }
}

fn push<F>(qt: &CxxQtThread<App>, f: F)
where
    F: FnOnce(Pin<&mut App>) + Send + 'static,
{
    let _ = qt.queue(f);
}

fn set_state(qt: &CxxQtThread<App>, state: &str) {
    let state = state.to_owned();
    push(qt, move |mut app| {
        app.as_mut().set_connection_state(QString::from(&state));
    });
}

/// One-shot SOOD scan for core addresses, used for direct artwork URLs
/// (`http://<core>:<port>/api/image/<key>`), which the paired client API does
/// not expose. Must complete BEFORE the client's own discovery starts: two
/// concurrent sockets on UDP 9003 with SO_REUSEPORT split unicast replies
/// between them, silently starving the client of discovery responses.
async fn prescan_cores() -> HashMap<String, (String, u16)> {
    let mut map = HashMap::new();
    let Ok((discovery, mut rx)) = roon_sood::SoodDiscovery::start().await else {
        tracing::warn!("SOOD prescan failed; artwork thumbnails disabled");
        return map;
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(core)) => {
                map.insert(core.core_id, (core.host.to_string(), core.http_port));
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }
    discovery.stop().await;
    tracing::info!("SOOD prescan found {} core(s)", map.len());
    map
}

/// Discover via a short SOOD scan, then connect DIRECTLY to the core's
/// WebSocket. We never run the client's own discovery: Roon Bridge on the
/// same machine holds several UDP 9003 sockets, and with SO_REUSEPORT the
/// core's unicast replies land on only one 9003 socket — often not ours.
/// One short prescan is enough; the address is then used explicitly.
async fn main_loop(
    qt: &CxxQtThread<App>,
    cmd_tx: UnboundedSender<Cmd>,
    mut rx: UnboundedReceiver<Cmd>,
) -> anyhow::Result<()> {
    let client = attacca_core::build_client()?;
    let mut events = client.events();
    let mpris_server = mpris::serve(cmd_tx).await;
    if mpris_server.is_some() {
        tracing::info!("MPRIS registered as org.mpris.MediaPlayer2.attacca");
    }
    // The user's opt-in outlives reconnects (QML sends it once at start).
    let mut experimental = false;

    loop {
        set_state(qt, "discovering");
        let Some((core_id, (host, port))) = prescan_cores().await.into_iter().next() else {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            continue;
        };

        // connect() registers and, on first run, waits for the user to
        // enable the extension in Roon — hence the "pairing" state.
        set_state(qt, "pairing");
        let core = match client.connect(&host, port).await {
            Ok(core) => core,
            Err(e) => {
                tracing::warn!("connect to {host}:{port} failed: {e}");
                set_state(qt, "retrying");
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                continue;
            }
        };

        let name = core.display_name().to_owned();
        tracing::info!("paired with core \"{name}\" ({})", core.display_version());
        let base = format!("http://{host}:{port}/api/image/");
        push(qt, move |mut app| {
            app.as_mut().set_core_name(QString::from(&name));
            app.as_mut().set_image_base(QString::from(&base));
            app.as_mut().set_connection_state(QString::from("connected"));
        });

        // Runs until the core connection drops, then we rediscover.
        let broker = BrokerCtx::new(qt, &host, &core_id);
        if let Err(e) =
            session(core, &mut events, &mut rx, qt, &mpris_server, broker, &mut experimental).await
        {
            tracing::warn!("session ended: {e}");
        }
    }
}

/// Everything the UI shows about the selected zone.
fn push_view(qt: &CxxQtThread<App>, zone: Option<&Zone>, mpris_server: &Option<MprisServer>) {
    let (title, artist, album) = zone
        .and_then(|z| z.now_playing.as_ref())
        .map(|np| match &np.three_line {
            Some(t) => (
                t.line1.clone(),
                t.line2.clone().unwrap_or_default(),
                t.line3.clone().unwrap_or_default(),
            ),
            None => (np.one_line.line1.clone(), String::new(), String::new()),
        })
        .unwrap_or_default();

    let play_state = zone.map(|z| format!("{:?}", z.state)).unwrap_or_default();
    let settings = zone.and_then(|z| z.settings.as_ref());
    let shuffle = settings.is_some_and(|s| s.shuffle);
    let auto_radio = settings.is_some_and(|s| s.auto_radio);
    let loop_mode = settings
        .map(|s| match s.r#loop {
            attacca_core::LoopMode::Loop => "loop",
            attacca_core::LoopMode::LoopOne => "loop_one",
            attacca_core::LoopMode::Disabled => "disabled",
        })
        .unwrap_or("disabled")
        .to_owned();
    let can_next = zone.is_some_and(|z| z.is_next_allowed);
    let can_previous = zone.is_some_and(|z| z.is_previous_allowed);
    let seek = zone.and_then(|z| z.seek_position).unwrap_or(0.0);
    let len = zone
        .and_then(|z| z.now_playing.as_ref())
        .and_then(|np| np.length)
        .unwrap_or(0.0);
    let vol = zone.and_then(|z| z.outputs.first()).and_then(|o| o.volume.as_ref());
    let (has_volume, volume, volume_min, volume_max) = match vol {
        Some(v) => (true, v.value, v.min, v.max),
        None => (false, 0.0, 0.0, 100.0),
    };

    mpris::update(
        mpris_server,
        MprisNow {
            title: title.clone(),
            artist: artist.clone(),
            album: album.clone(),
            art_url: String::new(),
            play_state: play_state.clone(),
            length_us: (len * 1_000_000.0) as i64,
            position_us: (seek * 1_000_000.0) as i64,
            can_next,
            can_previous,
            has_volume,
            vol_min: volume_min,
            vol_max: volume_max,
            vol_value: volume,
        },
    );

    push(qt, move |mut app| {
        app.as_mut().set_title(QString::from(&title));
        app.as_mut().set_artist(QString::from(&artist));
        app.as_mut().set_album(QString::from(&album));
        app.as_mut().set_play_state(QString::from(&play_state));
        app.as_mut().set_can_next(can_next);
        app.as_mut().set_can_previous(can_previous);
        app.as_mut().set_seek_position(seek);
        app.as_mut().set_track_length(len);
        app.as_mut().set_has_volume(has_volume);
        app.as_mut().set_volume(volume);
        app.as_mut().set_volume_min(volume_min);
        app.as_mut().set_volume_max(volume_max);
        app.as_mut().set_shuffle(shuffle);
        app.as_mut().set_auto_radio(auto_radio);
        app.as_mut().set_loop_mode(QString::from(&loop_mode));
    });
}

fn push_queue(qt: &CxxQtThread<App>, items: &[QueueItem]) {
    let json = serde_json::Value::Array(
        items
            .iter()
            .map(|it| {
                let (title, subtitle) = match &it.three_line {
                    Some(t) => (t.line1.clone(), t.line2.clone().unwrap_or_default()),
                    None => (it.one_line.line1.clone(), String::new()),
                };
                serde_json::json!({
                    "queueItemId": it.queue_item_id,
                    "title": title,
                    "subtitle": subtitle,
                    "imageKey": it.image_key.clone().unwrap_or_default(),
                    "length": it.length.unwrap_or(0.0),
                })
            })
            .collect(),
    )
    .to_string();
    push(qt, move |mut app| {
        app.as_mut().queue_items(QString::from(&json));
    });
}

fn push_zone_list(qt: &CxxQtThread<App>, zones: &[Zone], sel: usize) {
    let names: Vec<String> = zones.iter().map(|z| z.display_name.clone()).collect();
    let index = sel as i32;
    let details = serde_json::Value::Array(
        zones
            .iter()
            .map(|z| {
                let volume = z.outputs.iter().find_map(|o| o.volume.as_ref()).map(|v| {
                    serde_json::json!({"value": v.value, "min": v.min, "max": v.max})
                });
                serde_json::json!({
                    "name": z.display_name,
                    "state": format!("{:?}", z.state),
                    "nowPlaying": z.now_playing.as_ref().map(|np| np.one_line.line1.clone()).unwrap_or_default(),
                    "volume": volume,
                    "outputs": z.outputs.len(),
                })
            })
            .collect(),
    )
    .to_string();
    push(qt, move |mut app| {
        app.as_mut().set_zone_details(QString::from(&details));
        let mut list = QList::<QString>::default();
        for n in &names {
            list.append(QString::from(n));
        }
        app.as_mut().set_zone_list(QStringList::from(&list));
        app.as_mut().set_zone_index(index);
    });
}

/// Fetch album art via the Core's HTTP image service into the XDG cache and
/// point the UI at the file. `None` clears the artwork.
fn update_art(
    qt: &CxxQtThread<App>,
    core: &Core,
    key: Option<&str>,
    last: &mut Option<String>,
    mpris_server: &Option<MprisServer>,
) {
    let key = key.map(str::to_owned);
    if *last == key {
        return;
    }
    *last = key.clone();

    let Some(key) = key else {
        push(qt, |mut app| app.as_mut().set_art_url(QString::default()));
        return;
    };

    let image = core.image();
    let qt = qt.clone();
    let mpris_server = mpris_server.clone();
    tokio::spawn(async move {
        let safe: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
        let dir = dirs_next::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("attacca")
            .join("art");
        let path = dir.join(format!("{safe}.jpg"));

        if !path.exists() {
            let opts = attacca_core::ImageOptions {
                scale: Some("fit".into()),
                width: Some(1024),
                height: Some(1024),
                format: Some("image/jpeg".into()),
            };
            let Ok(bytes) = image.get_image(&key, &opts).await else {
                return;
            };
            if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&path, bytes).is_err() {
                return;
            }
        }

        let url = format!("file://{}", path.display());
        mpris::update_art(&mpris_server, url.clone());
        push(&qt, move |mut app| {
            app.as_mut().set_art_url(QString::from(&url));
        });
    });
}

/// Server-side browse session state. One session, one hierarchy at a time:
/// "browse" for navigation, "search" for search results.
struct BrowseCtx {
    svc: Browse,
    hierarchy: String,
    count: u32,
    loaded: u32,
    /// Level of the list the UI is showing.
    level: u32,
    /// Set while an action list (Play Now, Queue, …) is open as a popup:
    /// the shown list's (count, loaded, level), restored when it closes.
    /// Roon puts action lists on the browse stack like any other list; the
    /// desktop app shows them as a menu over the list instead, so do we.
    saved: Option<(u32, u32, u32)>,
}

/// Separate browse session for the sidebar, so reading the library's
/// sections never disturbs what the main view shows.
const NAV_SESSION: &str = "attacca-nav";

impl BrowseCtx {
    /// Apply a browse() result: new list → reset UI model and load page one;
    /// message → toast. Other actions (none/replace/remove) are ignored for now.
    async fn apply(&mut self, qt: &CxxQtThread<App>, result: BrowseResult) -> anyhow::Result<()> {
        match result.action.as_str() {
            "list" => {
                let Some(list) = result.list else {
                    return Ok(());
                };
                if list.hint.as_deref() == Some("action_list") {
                    return self.open_actions(qt, &list.title, list.level).await;
                }
                self.saved = None;
                self.level = list.level;
                self.count = list.count;
                self.loaded = 0;
                tracing::info!(
                    "browse: list \"{}\" (level {}, {} items)",
                    list.title,
                    list.level,
                    list.count
                );
                let title = list.title.clone();
                let level = list.level as i32;
                let count = list.count as i32;
                let in_search = self.hierarchy == "search";
                let subtitle = list.subtitle.clone().unwrap_or_default();
                let image_key = list.image_key.clone().unwrap_or_default();
                push(qt, move |mut app| {
                    app.as_mut().browse_reset(
                        QString::from(&title),
                        level,
                        count,
                        in_search,
                        QString::from(&subtitle),
                        QString::from(&image_key),
                    );
                });
                self.load_page(qt).await?;
            }
            "message" => {
                let msg = result.item.map(|i| i.title).unwrap_or_else(|| "Done".into());
                push(qt, move |mut app| {
                    app.as_mut().toast(QString::from(&msg));
                });
            }
            _ => {}
        }
        Ok(())
    }

    async fn load_page(&mut self, qt: &CxxQtThread<App>) -> anyhow::Result<()> {
        if self.loaded >= self.count {
            return Ok(());
        }
        let result = self
            .svc
            .load(LoadOptions {
                hierarchy: Some(self.hierarchy.clone()),
                offset: Some(self.loaded),
                count: Some(PAGE_SIZE),
                ..Default::default()
            })
            .await?;
        self.loaded += result.items.len() as u32;
        tracing::info!("browse: loaded {} item(s) ({}/{})", result.items.len(), self.loaded, self.count);
        if result.items.is_empty() {
            // Defensive: never loop forever on a misbehaving list.
            self.loaded = self.count;
            return Ok(());
        }

        let json = serde_json::Value::Array(
            result
                .items
                .iter()
                .map(|it| {
                    serde_json::json!({
                        "title": it.title,
                        "subtitle": it.subtitle.clone().unwrap_or_default(),
                        "imageKey": it.image_key.clone().unwrap_or_default(),
                        "itemKey": it.item_key.clone().unwrap_or_default(),
                        "hint": it.hint.clone().unwrap_or_default(),
                    })
                })
                .collect(),
        )
        .to_string();
        push(qt, move |mut app| {
            app.as_mut().browse_items(QString::from(&json));
        });
        Ok(())
    }

    /// browse() with busy indication and error tolerance; applies the result.
    async fn go(&mut self, qt: &CxxQtThread<App>, opts: BrowseOptions) {
        push(qt, |mut app| app.as_mut().set_browse_busy(true));
        match self.svc.browse(opts).await {
            Ok(result) => {
                if let Err(e) = self.apply(qt, result).await {
                    tracing::warn!("browse apply failed: {e}");
                }
            }
            Err(e) => tracing::warn!("browse failed: {e}"),
        }
        push(qt, |mut app| app.as_mut().set_browse_busy(false));
    }

    /// Load an action list and hand it to the UI as a popup; the list the
    /// user was looking at stays on screen untouched.
    async fn open_actions(
        &mut self,
        qt: &CxxQtThread<App>,
        title: &str,
        level: u32,
    ) -> anyhow::Result<()> {
        if self.saved.is_none() {
            self.saved = Some((self.count, self.loaded, self.level));
        }
        tracing::info!("browse: action list \"{title}\" (level {level})");
        let result = self
            .svc
            .load(LoadOptions {
                hierarchy: Some(self.hierarchy.clone()),
                offset: Some(0),
                count: Some(50),
                ..Default::default()
            })
            .await?;
        let json = serde_json::Value::Array(
            result
                .items
                .iter()
                .filter(|it| it.item_key.is_some())
                .map(|it| {
                    serde_json::json!({
                        "title": it.title,
                        "itemKey": it.item_key.clone().unwrap_or_default(),
                    })
                })
                .collect(),
        )
        .to_string();
        let title = title.to_owned();
        push(qt, move |mut app| {
            app.as_mut().actions_loaded(QString::from(&title), QString::from(&json));
        });
        Ok(())
    }

    /// Close an open action popup: pop the browse stack back to the list
    /// the UI shows. Roon may or may not have popped by itself after an
    /// action ran, so measure the current level instead of assuming.
    async fn leave_actions(&mut self, zone_id: Option<String>) {
        let Some((count, loaded, level)) = self.saved.take() else {
            return;
        };
        let current = self
            .svc
            .load(LoadOptions {
                hierarchy: Some(self.hierarchy.clone()),
                offset: Some(0),
                count: Some(1),
                ..Default::default()
            })
            .await
            .ok()
            .and_then(|r| r.list)
            .map(|l| l.level);
        let pops = current.map_or(1, |c| c.saturating_sub(level));
        if pops > 0 {
            let opts = BrowseOptions {
                hierarchy: Some(self.hierarchy.clone()),
                pop_levels: Some(pops),
                zone_or_output_id: zone_id,
                ..Default::default()
            };
            if let Err(e) = self.svc.browse(opts).await {
                tracing::warn!("leaving action list failed: {e}");
            }
        }
        self.count = count;
        self.loaded = loaded;
        self.level = level;
    }

    /// Run one entry of the action popup, then return to the shown list.
    async fn run_action(&mut self, qt: &CxxQtThread<App>, key: String, zone_id: Option<String>) {
        if self.saved.is_none() {
            return;
        }
        push(qt, |mut app| app.as_mut().set_browse_busy(true));
        let opts = BrowseOptions {
            hierarchy: Some(self.hierarchy.clone()),
            item_key: Some(key),
            zone_or_output_id: zone_id.clone(),
            ..Default::default()
        };
        match self.svc.browse(opts).await {
            Ok(result) => {
                let list_hint = result.list.as_ref().and_then(|l| l.hint.clone());
                match result.action.as_str() {
                    // A nested action list (rare): show it as the next popup.
                    "list" if list_hint.as_deref() == Some("action_list") => {
                        if let Err(e) = self.apply(qt, result).await {
                            tracing::warn!("nested action list failed: {e}");
                        }
                        push(qt, |mut app| app.as_mut().set_browse_busy(false));
                        return;
                    }
                    // The action led somewhere new: show it like a navigation.
                    "list" => {
                        self.saved = None;
                        if let Err(e) = self.apply(qt, result).await {
                            tracing::warn!("action result failed: {e}");
                        }
                        push(qt, |mut app| app.as_mut().set_browse_busy(false));
                        return;
                    }
                    _ => {
                        if let Err(e) = self.apply(qt, result).await {
                            tracing::warn!("action result failed: {e}");
                        }
                    }
                }
            }
            Err(e) => tracing::warn!("action failed: {e}"),
        }
        self.leave_actions(zone_id).await;
        push(qt, |mut app| app.as_mut().set_browse_busy(false));
    }

    /// "Play Now" for an item without showing anything: open its action
    /// list (directly, or via the "Play …" entry at the top of an album or
    /// artist), run Play Now, and pop back to the list on screen.
    async fn play_now(&mut self, qt: &CxxQtThread<App>, key: String, zone_id: Option<String>) {
        self.leave_actions(zone_id.clone()).await;
        self.saved = Some((self.count, self.loaded, self.level));
        push(qt, |mut app| app.as_mut().set_browse_busy(true));
        let played: anyhow::Result<()> = async {
            let browse = |key: String| BrowseOptions {
                hierarchy: Some(self.hierarchy.clone()),
                item_key: Some(key),
                zone_or_output_id: zone_id.clone(),
                ..Default::default()
            };
            let first_page = || LoadOptions {
                hierarchy: Some(self.hierarchy.clone()),
                offset: Some(0),
                count: Some(50),
                ..Default::default()
            };
            let mut result = self.svc.browse(browse(key)).await?;
            let is_actions =
                |r: &BrowseResult| r.list.as_ref().and_then(|l| l.hint.as_deref()) == Some("action_list");
            if result.action == "list" && !is_actions(&result) {
                let items = self.svc.load(first_page()).await?.items;
                let play = items
                    .iter()
                    .find(|it| it.hint.as_deref() == Some("action_list"))
                    .and_then(|it| it.item_key.clone())
                    .ok_or_else(|| anyhow::anyhow!("nothing to play here"))?;
                result = self.svc.browse(browse(play)).await?;
            }
            if !is_actions(&result) {
                anyhow::bail!("no actions for this item");
            }
            let actions = self.svc.load(first_page()).await?.items;
            let action = actions
                .iter()
                .find(|it| it.title == "Play Now")
                .or_else(|| actions.first())
                .and_then(|it| it.item_key.clone())
                .ok_or_else(|| anyhow::anyhow!("no Play Now"))?;
            let done = self.svc.browse(browse(action)).await?;
            if done.action == "message" {
                self.apply(qt, done).await?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = played {
            tracing::warn!("play now failed: {e}");
        }
        self.leave_actions(zone_id).await;
        push(qt, |mut app| app.as_mut().set_browse_busy(false));
    }

    /// Walk from the root through items titled `path`; show only the end.
    async fn go_path(&mut self, qt: &CxxQtThread<App>, path: Vec<String>, zone_id: Option<String>) {
        push(qt, |mut app| app.as_mut().set_browse_busy(true));
        self.hierarchy = "browse".to_owned();
        self.saved = None;
        let walked: anyhow::Result<BrowseResult> = async {
            let mut result = self
                .svc
                .browse(BrowseOptions {
                    hierarchy: Some("browse".into()),
                    pop_all: Some(true),
                    zone_or_output_id: zone_id.clone(),
                    ..Default::default()
                })
                .await?;
            for title in &path {
                let page = self
                    .svc
                    .load(LoadOptions {
                        hierarchy: Some("browse".into()),
                        offset: Some(0),
                        count: Some(200),
                        ..Default::default()
                    })
                    .await?;
                let key = page
                    .items
                    .iter()
                    .find(|it| &it.title == title)
                    .and_then(|it| it.item_key.clone())
                    .ok_or_else(|| anyhow::anyhow!("no \"{title}\" in this list"))?;
                result = self
                    .svc
                    .browse(BrowseOptions {
                        hierarchy: Some("browse".into()),
                        item_key: Some(key),
                        zone_or_output_id: zone_id.clone(),
                        ..Default::default()
                    })
                    .await?;
            }
            Ok(result)
        }
        .await;
        push(qt, |mut app| app.as_mut().set_browse_busy(false));
        match walked {
            Ok(result) => {
                if let Err(e) = self.apply(qt, result).await {
                    tracing::warn!("browse path apply failed: {e}");
                }
            }
            Err(e) => {
                tracing::warn!("browse path {path:?} failed: {e}");
                self.home(qt, zone_id).await;
            }
        }
    }

    /// Read the root sections and the Library's sections for the sidebar,
    /// in a browse session of their own.
    async fn load_nav(&self, qt: &CxxQtThread<App>, zone_id: Option<String>) -> anyhow::Result<()> {
        let session = Some(NAV_SESSION.to_owned());
        let load = |session: Option<String>| LoadOptions {
            hierarchy: Some("browse".into()),
            multi_session_key: session,
            offset: Some(0),
            count: Some(100),
            ..Default::default()
        };
        self.svc
            .browse(BrowseOptions {
                hierarchy: Some("browse".into()),
                multi_session_key: session.clone(),
                pop_all: Some(true),
                zone_or_output_id: zone_id.clone(),
                ..Default::default()
            })
            .await?;
        let root = self.svc.load(load(session.clone())).await?.items;
        let mut library = Vec::new();
        if let Some(key) = root
            .iter()
            .find(|it| it.title.eq_ignore_ascii_case("library"))
            .and_then(|it| it.item_key.clone())
        {
            self.svc
                .browse(BrowseOptions {
                    hierarchy: Some("browse".into()),
                    multi_session_key: session.clone(),
                    item_key: Some(key),
                    zone_or_output_id: zone_id,
                    ..Default::default()
                })
                .await?;
            library = self.svc.load(load(session)).await?.items;
        }
        let titles = |items: &[attacca_core::BrowseItem]| {
            serde_json::Value::Array(
                items
                    .iter()
                    .filter(|it| it.item_key.is_some())
                    .map(|it| serde_json::Value::String(it.title.clone()))
                    .collect(),
            )
            .to_string()
        };
        let (root, library) = (titles(&root), titles(&library));
        tracing::info!("nav: root {root}, library {library}");
        push(qt, move |mut app| {
            app.as_mut().nav_loaded(QString::from(&root), QString::from(&library));
        });
        Ok(())
    }

    async fn home(&mut self, qt: &CxxQtThread<App>, zone_id: Option<String>) {
        self.saved = None;
        self.hierarchy = "browse".to_owned();
        self.go(
            qt,
            BrowseOptions {
                hierarchy: Some("browse".into()),
                pop_all: Some(true),
                zone_or_output_id: zone_id,
                ..Default::default()
            },
        )
        .await;
    }
}

/// Experimental queue editing over Roon's internal protocol. Exists only
/// while the user has opted in; dropping the editor closes its connection.
struct BrokerCtx {
    qt: CxxQtThread<App>,
    target: Option<attacca_broker::Target>,
    editor: Option<attacca_broker::Editor>,
    /// (zone_id, track_id) of the last favorite report, so a click acts
    /// only on the track the UI is showing.
    shown_track: std::sync::Arc<std::sync::Mutex<Option<(String, i64)>>>,
    /// What we last asked favorites for (zone_id, title).
    asked: Option<(String, String)>,
}

fn clear_favorites(qt: &CxxQtThread<App>) {
    push(qt, |mut app| app.as_mut().set_favorite_known(false));
}

fn set_edit_state(qt: &CxxQtThread<App>, state: &str, note: &str) {
    let (state, note) = (state.to_owned(), note.to_owned());
    push(qt, move |mut app| {
        app.as_mut().set_queue_edit_state(QString::from(&state));
        app.as_mut().set_queue_edit_note(QString::from(&note));
    });
}

impl BrokerCtx {
    fn new(qt: &CxxQtThread<App>, host: &str, core_id: &str) -> Self {
        let target = attacca_broker::server_broker_id(core_id).map(|id| attacca_broker::Target {
            host: host.to_owned(),
            server_broker_id: id,
            client_name: format!("Attacca {}", attacca_core::VERSION),
        });
        if target.is_none() {
            tracing::warn!("core id {core_id:?} is not a UUID; experimental features unavailable");
        }
        Self {
            qt: qt.clone(),
            target,
            editor: None,
            shown_track: Default::default(),
            asked: None,
        }
    }

    fn set_enabled(&mut self, on: bool) {
        if !on {
            self.editor = None;
            self.asked = None;
            set_edit_state(&self.qt, "off", "");
            clear_favorites(&self.qt);
            return;
        }
        if self.editor.is_some() {
            return;
        }
        let Some(target) = self.target.clone() else {
            set_edit_state(&self.qt, "unavailable", "This Core's id could not be mapped.");
            return;
        };
        let qt = self.qt.clone();
        let shown = self.shown_track.clone();
        self.editor = Some(attacca_broker::Editor::spawn(target, move |ev| match ev {
            attacca_broker::Event::Favorites { zone_id, track_id, track, album, has_album } => {
                *shown.lock().unwrap() = Some((zone_id, track_id));
                push(&qt, move |mut app| {
                    app.as_mut().set_track_favorite(track);
                    app.as_mut().set_album_favorite(album);
                    app.as_mut().set_has_album(has_album);
                    app.as_mut().set_favorite_known(true);
                });
            }
            attacca_broker::Event::Status(s) => match s {
                attacca_broker::Status::Connecting => set_edit_state(&qt, "connecting", ""),
                attacca_broker::Status::Ready => set_edit_state(&qt, "ready", ""),
                attacca_broker::Status::Unavailable(why) => {
                    set_edit_state(&qt, "unavailable", &why)
                }
            },
            attacca_broker::Event::Playlists(list) => {
                let json = serde_json::Value::Array(
                    list.into_iter()
                        .map(|(id, name)| serde_json::json!({ "id": id, "name": name }))
                        .collect(),
                )
                .to_string();
                push(&qt, move |mut app| app.as_mut().playlists_loaded(QString::from(&json)));
            }
            attacca_broker::Event::SignalPath { quality, steps, .. } => {
                use attacca_broker::signal_path::quality_name;
                let json = serde_json::json!({
                    "quality": quality,
                    "qualityName": quality_name(quality),
                    "steps": steps.into_iter().map(|(q, text)| serde_json::json!({
                        "quality": q,
                        "qualityName": quality_name(q),
                        "text": text,
                    })).collect::<Vec<_>>(),
                })
                .to_string();
                push(&qt, move |mut app| app.as_mut().signal_path_loaded(QString::from(&json)));
            }
            attacca_broker::Event::History(list) => {
                let json = serde_json::Value::Array(
                    list.into_iter()
                        .map(|h| {
                            serde_json::json!({
                                "title": h.title,
                                "artist": h.artist,
                                "album": h.album,
                                "playedAt": h.played_at_ms,
                                "secondsPlayed": h.seconds_played,
                                "fromRadio": h.from_radio,
                            })
                        })
                        .collect(),
                )
                .to_string();
                push(&qt, move |mut app| app.as_mut().history_loaded(QString::from(&json)));
            }
            attacca_broker::Event::Tags(list) => {
                let json = serde_json::Value::Array(
                    list.into_iter()
                        .map(|(id, name)| serde_json::json!({ "id": id, "name": name }))
                        .collect(),
                )
                .to_string();
                push(&qt, move |mut app| app.as_mut().tags_loaded(QString::from(&json)));
            }
            attacca_broker::Event::Done(msg) | attacca_broker::Event::Failed(msg) => {
                push(&qt, move |mut app| app.as_mut().toast(QString::from(&msg)));
            }
        }));
    }

    /// Ask for the favorite state when the selected zone's track changes.
    fn now_playing_changed(&mut self, zone: Option<&Zone>) {
        if self.editor.is_none() {
            return;
        }
        let key = zone.and_then(|z| {
            let title = z.now_playing.as_ref()?.one_line.line1.clone();
            Some((z.zone_id.clone(), title))
        });
        if key == self.asked {
            return;
        }
        self.asked = key.clone();
        *self.shown_track.lock().unwrap() = None;
        clear_favorites(&self.qt);
        if let Some((zone_id, _)) = key {
            self.send(attacca_broker::Op::RefreshFavorites { zone_id });
        }
    }

    fn set_favorite(&self, zone_id: &str, album: bool, on: bool) {
        let shown = self.shown_track.lock().unwrap().clone();
        match shown {
            Some((z, track_id)) if z == zone_id => self.send(attacca_broker::Op::SetFavorite {
                zone_id: z,
                expect_track_id: track_id,
                album,
                on,
            }),
            _ => tracing::debug!("favorite click ignored: state not known yet"),
        }
    }

    fn add_playing(&self, zone_id: &str, playlist_id: String) {
        let shown = self.shown_track.lock().unwrap().clone();
        match shown {
            Some((z, track_id)) if z == zone_id => {
                self.send(attacca_broker::Op::AddPlayingToPlaylist {
                    zone_id: z,
                    expect_track_id: track_id,
                    playlist_id,
                })
            }
            _ => tracing::debug!("add to playlist ignored: track not known yet"),
        }
    }

    /// The playing track's library id, if the editor reported it for `zone_id`.
    fn shown_track_id(&self, zone_id: &str) -> Option<i64> {
        match self.shown_track.lock().unwrap().clone() {
            Some((z, track_id)) if z == zone_id => Some(track_id),
            _ => None,
        }
    }

    fn start_radio(&self, zone_id: &str) {
        match self.shown_track_id(zone_id) {
            Some(expect_track_id) => self.send(attacca_broker::Op::StartRadio {
                zone_id: zone_id.to_owned(),
                expect_track_id,
            }),
            None => tracing::debug!("start radio ignored: track not known yet"),
        }
    }

    fn tag_playing(&self, zone_id: &str, tag_id: String, album: bool) {
        match self.shown_track_id(zone_id) {
            Some(expect_track_id) => self.send(attacca_broker::Op::TagPlaying {
                zone_id: zone_id.to_owned(),
                expect_track_id,
                tag_id,
                album,
            }),
            None => tracing::debug!("tag ignored: track not known yet"),
        }
    }

    fn rename_album(&self, zone_id: &str, title: Option<String>) {
        match self.shown_track_id(zone_id) {
            Some(expect_track_id) => self.send(attacca_broker::Op::RenameAlbum {
                zone_id: zone_id.to_owned(),
                expect_track_id,
                title,
            }),
            None => tracing::debug!("rename album ignored: track not known yet"),
        }
    }

    fn send(&self, op: attacca_broker::Op) {
        match &self.editor {
            Some(e) => e.send(op),
            None => tracing::debug!("queue edit ignored: experimental features are off"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn session(
    core: Core,
    events: &mut tokio::sync::broadcast::Receiver<RoonEvent>,
    rx: &mut UnboundedReceiver<Cmd>,
    qt: &CxxQtThread<App>,
    mpris_server: &Option<MprisServer>,
    mut broker: BrokerCtx,
    experimental: &mut bool,
) -> anyhow::Result<()> {
    broker.set_enabled(*experimental);
    let transport = core.transport();
    let mut zone_rx = transport.subscribe_zones().await?;

    let mut zones: Vec<Zone> = Vec::new();
    let mut sel_id: Option<String> = None;
    let mut last_art: Option<String> = None;
    let mut browse = BrowseCtx {
        svc: core.browse(),
        hierarchy: "browse".to_owned(),
        count: 0,
        loaded: 0,
        level: 0,
        saved: None,
    };
    let mut did_home = false;

    let mut queue_items: Vec<QueueItem> = Vec::new();
    let mut queue_rx: Option<tokio::sync::mpsc::Receiver<QueueEvent>> = None;
    let mut queue_key: Option<u32> = None;
    let mut queue_zone: Option<String> = None;
    // Grouping/ungrouping dissolves zone ids; keep following the output that
    // anchored our selection into whatever zone it re-forms in.
    let mut follow_output: Option<String> = None;

    // Re-point the queue subscription at the currently selected zone,
    // unsubscribing the old one so the core can free it.
    macro_rules! sync_queue_sub {
        ($sel_id:expr) => {
            if *$sel_id != queue_zone {
                queue_zone = $sel_id.clone();
                queue_items.clear();
                push_queue(qt, &queue_items);
                queue_rx = None;
                if let Some(k) = queue_key.take() {
                    if let Err(e) = transport.unsubscribe_queue(k).await {
                        tracing::debug!("unsubscribe_queue failed: {e}");
                    }
                }
                if let Some(zid) = queue_zone.clone() {
                    match transport.subscribe_queue(&zid, 100).await {
                        Ok((k, rx)) => {
                            queue_key = Some(k);
                            queue_rx = Some(rx);
                        }
                        Err(e) => tracing::warn!("subscribe_queue failed: {e}"),
                    }
                }
            }
        };
    }

    loop {
        tokio::select! {
            ev = zone_rx.recv() => {
                let Some(ev) = ev else { return Ok(()) };
                let mut seek_only = false;
                match ev {
                    ZoneEvent::Initial(zs) => {
                        tracing::info!("received {} zone(s)", zs.len());
                        zones = zs;
                    }
                    ZoneEvent::Added(zs) | ZoneEvent::Changed(zs) => {
                        for z in zs {
                            match zones.iter_mut().find(|e| e.zone_id == z.zone_id) {
                                Some(e) => *e = z,
                                None => zones.push(z),
                            }
                        }
                    }
                    ZoneEvent::Removed(ids) => zones.retain(|z| !ids.contains(&z.zone_id)),
                    ZoneEvent::Seeked(seeks) => {
                        seek_only = true;
                        for s in &seeks {
                            if let Some(z) = zones.iter_mut().find(|z| z.zone_id == s.zone_id) {
                                z.seek_position = s.seek_position;
                            }
                        }
                    }
                }

                zones.sort_by(|a, b| a.display_name.cmp(&b.display_name));
                if sel_id.as_deref().is_none_or(|id| !zones.iter().any(|z| z.zone_id == id)) {
                    sel_id = follow_output
                        .as_ref()
                        .and_then(|oid| {
                            zones
                                .iter()
                                .find(|z| z.outputs.iter().any(|o| &o.output_id == oid))
                                .map(|z| z.zone_id.clone())
                        })
                        .or_else(|| zones.first().map(|z| z.zone_id.clone()));
                }
                let sel = zones.iter().position(|z| Some(z.zone_id.as_str()) == sel_id.as_deref()).unwrap_or(0);
                let zone = zones.get(sel);
                if let Some(z) = zone {
                    follow_output = z.outputs.first().map(|o| o.output_id.clone());
                }

                if seek_only {
                    if let Some(pos) = zone.and_then(|z| z.seek_position) {
                        mpris::update_position(mpris_server, (pos * 1_000_000.0) as i64);
                        push(qt, move |mut app| app.as_mut().set_seek_position(pos));
                    }
                } else {
                    push_zone_list(qt, &zones, sel);
                    push_view(qt, zone, mpris_server);
                    broker.now_playing_changed(zone);
                    let key = zone
                        .and_then(|z| z.now_playing.as_ref())
                        .and_then(|np| np.image_key.as_deref());
                    update_art(qt, &core, key, &mut last_art, mpris_server);
                }

                if !seek_only {
                    sync_queue_sub!(&sel_id);
                }

                if !did_home {
                    did_home = true;
                    browse.home(qt, sel_id.clone()).await;
                    if let Err(e) = browse.load_nav(qt, sel_id.clone()).await {
                        tracing::warn!("loading sidebar sections failed: {e}");
                    }
                }
            }

            qev = async { queue_rx.as_mut().unwrap().recv().await }, if queue_rx.is_some() => {
                match qev {
                    Some(QueueEvent::Subscribed(items)) => {
                        tracing::info!("queue: subscribed with {} item(s)", items.len());
                        queue_items = items;
                        push_queue(qt, &queue_items);
                    }
                    Some(QueueEvent::Changed(changes)) => {
                        for c in changes {
                            match c.operation {
                                QueueOperation::Remove => {
                                    let start = c.index.min(queue_items.len());
                                    let end = (c.index + c.count.unwrap_or(0)).min(queue_items.len());
                                    queue_items.drain(start..end);
                                }
                                QueueOperation::Insert => {
                                    if let Some(items) = c.items {
                                        let at = c.index.min(queue_items.len());
                                        queue_items.splice(at..at, items);
                                    }
                                }
                                QueueOperation::Unknown => {
                                    tracing::debug!("unmodelled queue operation at {}", c.index)
                                }
                            }
                        }
                        push_queue(qt, &queue_items);
                    }
                    None => queue_rx = None,
                }
            }

            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                let sel = zones.iter().position(|z| Some(z.zone_id.as_str()) == sel_id.as_deref());
                let zone = sel.and_then(|i| zones.get(i));

                let result = match cmd {
                    Cmd::SelectZone(i) => {
                        if let Some(z) = zones.get(i) {
                            sel_id = Some(z.zone_id.clone());
                            push_zone_list(qt, &zones, i);
                            push_view(qt, Some(z), mpris_server);
                            broker.now_playing_changed(Some(z));
                            let key = z.now_playing.as_ref().and_then(|np| np.image_key.as_deref());
                            update_art(qt, &core, key, &mut last_art, mpris_server);
                            sync_queue_sub!(&sel_id);
                        }
                        Ok(())
                    }
                    Cmd::PlayFromHere(id) => match zone {
                        Some(z) => transport.play_from_here(&z.zone_id, id).await,
                        None => Ok(()),
                    },
                    Cmd::SetExperimental(on) => {
                        *experimental = on;
                        broker.set_enabled(on);
                        broker.now_playing_changed(zone);
                        Ok(())
                    }
                    Cmd::ListPlaylists => {
                        broker.send(attacca_broker::Op::ListPlaylists);
                        Ok(())
                    }
                    Cmd::SaveQueue(name) => {
                        if let Some(z) = zone {
                            broker.send(attacca_broker::Op::SaveQueue {
                                zone_id: z.zone_id.clone(),
                                name,
                            });
                        }
                        Ok(())
                    }
                    Cmd::AddPlayingToPlaylist(id) => {
                        if let Some(z) = zone {
                            broker.add_playing(&z.zone_id, id);
                        }
                        Ok(())
                    }
                    Cmd::StartRadio => {
                        if let Some(z) = zone {
                            broker.start_radio(&z.zone_id);
                        }
                        Ok(())
                    }
                    Cmd::SignalPath => {
                        if let Some(z) = zone {
                            broker.send(attacca_broker::Op::SignalPath { zone_id: z.zone_id.clone() });
                        }
                        Ok(())
                    }
                    Cmd::RenameAlbum(title) => {
                        if let Some(z) = zone {
                            broker.rename_album(&z.zone_id, title);
                        }
                        Ok(())
                    }
                    Cmd::History => {
                        broker.send(attacca_broker::Op::History { max: 50 });
                        Ok(())
                    }
                    Cmd::ListTags => {
                        broker.send(attacca_broker::Op::ListTags);
                        Ok(())
                    }
                    Cmd::TagPlaying { id, album } => {
                        if let Some(z) = zone {
                            broker.tag_playing(&z.zone_id, id, album);
                        }
                        Ok(())
                    }
                    Cmd::SetFavorite { album, on } => {
                        if let Some(z) = zone {
                            broker.set_favorite(&z.zone_id, album, on);
                        }
                        Ok(())
                    }
                    Cmd::QueueRemove(id) => {
                        if let Some(z) = zone {
                            broker.send(attacca_broker::Op::Remove {
                                zone_id: z.zone_id.clone(),
                                ids: vec![id],
                            });
                        }
                        Ok(())
                    }
                    Cmd::QueueMove { id, anchor, after } => {
                        if let Some(z) = zone {
                            let to = if after {
                                attacca_broker::Placement::After(anchor)
                            } else {
                                attacca_broker::Placement::Before(anchor)
                            };
                            broker.send(attacca_broker::Op::Move {
                                zone_id: z.zone_id.clone(),
                                ids: vec![id],
                                to,
                            });
                        }
                        Ok(())
                    }
                    Cmd::QueueClearUpcoming => {
                        if let Some(z) = zone {
                            broker.send(attacca_broker::Op::ClearUpcoming {
                                zone_id: z.zone_id.clone(),
                            });
                        }
                        Ok(())
                    }
                    Cmd::RaiseWindow => {
                        push(qt, |mut app| app.as_mut().raise_window());
                        Ok(())
                    }
                    Cmd::SetShuffle(on) => match zone {
                        Some(z) => transport.change_settings(&z.zone_id, Some(on), None, None).await,
                        None => Ok(()),
                    },
                    Cmd::SetLoop(mode) => match zone {
                        Some(z) => {
                            transport.change_settings(&z.zone_id, None, Some(&mode), None).await
                        }
                        None => Ok(()),
                    },
                    Cmd::SetRadio(on) => match zone {
                        Some(z) => transport.change_settings(&z.zone_id, None, None, Some(on)).await,
                        None => Ok(()),
                    },
                    Cmd::GroupInfo => {
                        let cur_ids: Vec<&str> = zone
                            .map(|z| z.outputs.iter().map(|o| o.output_id.as_str()).collect())
                            .unwrap_or_default();
                        let compat: Vec<&str> = zone
                            .and_then(|z| z.outputs.first())
                            .map(|o| o.can_group_with_output_ids.iter().map(String::as_str).collect())
                            .unwrap_or_default();
                        let json = serde_json::Value::Array(
                            zones
                                .iter()
                                .flat_map(|z| z.outputs.iter().map(move |o| (z, o)))
                                .map(|(z, o)| {
                                    let in_current = cur_ids.contains(&o.output_id.as_str());
                                    serde_json::json!({
                                        "outputId": o.output_id,
                                        "name": o.display_name,
                                        "zoneName": z.display_name,
                                        "inCurrent": in_current,
                                        "canGroup": in_current
                                            || compat.is_empty()
                                            || compat.contains(&o.output_id.as_str()),
                                    })
                                })
                                .collect(),
                        )
                        .to_string();
                        push(qt, move |mut app| {
                            app.as_mut().group_info(QString::from(&json));
                        });
                        Ok(())
                    }
                    Cmd::ApplyGrouping(keep) => {
                        let cur: Vec<String> = zone
                            .map(|z| z.outputs.iter().map(|o| o.output_id.clone()).collect())
                            .unwrap_or_default();
                        // Keep the current zone's ordering (primary output first),
                        // then append newly added outputs.
                        let kept: Vec<&str> = cur
                            .iter()
                            .filter(|id| keep.contains(id))
                            .chain(keep.iter().filter(|id| !cur.contains(id)))
                            .map(String::as_str)
                            .collect();
                        let removed: Vec<&str> = cur
                            .iter()
                            .filter(|id| !keep.contains(id))
                            .map(String::as_str)
                            .collect();
                        let has_added = keep.iter().any(|id| !cur.contains(id));

                        follow_output = kept.first().map(|s| s.to_string());
                        let mut result = Ok(());
                        if !removed.is_empty() {
                            result = transport.ungroup_outputs(&removed).await;
                        }
                        if result.is_ok() && has_added && kept.len() >= 2 {
                            result = transport.group_outputs(&kept).await;
                        }
                        result
                    }
                    Cmd::PlayPause => match zone {
                        Some(z) => transport.control(&z.zone_id, ControlAction::PlayPause).await,
                        None => Ok(()),
                    },
                    Cmd::Next => match zone {
                        Some(z) => transport.control(&z.zone_id, ControlAction::Next).await,
                        None => Ok(()),
                    },
                    Cmd::Previous => match zone {
                        Some(z) => transport.control(&z.zone_id, ControlAction::Previous).await,
                        None => Ok(()),
                    },
                    Cmd::SetVolume(v) => match zone.and_then(|z| z.outputs.first()) {
                        Some(o) => transport.change_volume(&o.output_id, VolumeMode::Absolute, v).await,
                        None => Ok(()),
                    },
                    Cmd::Seek(s) => match zone {
                        Some(z) => transport.seek(&z.zone_id, SeekMode::Absolute, s as i64).await,
                        None => Ok(()),
                    },
                    Cmd::BrowseHome => {
                        browse.home(qt, sel_id.clone()).await;
                        Ok(())
                    }
                    Cmd::BrowseInto(item_key) => {
                        browse.leave_actions(sel_id.clone()).await;
                        let opts = BrowseOptions {
                            hierarchy: Some(browse.hierarchy.clone()),
                            item_key: Some(item_key),
                            zone_or_output_id: sel_id.clone(),
                            ..Default::default()
                        };
                        browse.go(qt, opts).await;
                        Ok(())
                    }
                    Cmd::BrowseBack => {
                        browse.leave_actions(sel_id.clone()).await;
                        let opts = BrowseOptions {
                            hierarchy: Some(browse.hierarchy.clone()),
                            pop_levels: Some(1),
                            zone_or_output_id: sel_id.clone(),
                            ..Default::default()
                        };
                        browse.go(qt, opts).await;
                        Ok(())
                    }
                    Cmd::Search(query) => {
                        browse.saved = None;
                        browse.hierarchy = "search".to_owned();
                        let opts = BrowseOptions {
                            hierarchy: Some("search".into()),
                            input: Some(query),
                            pop_all: Some(true),
                            zone_or_output_id: sel_id.clone(),
                            ..Default::default()
                        };
                        browse.go(qt, opts).await;
                        Ok(())
                    }
                    Cmd::BrowsePath(path) => {
                        browse.go_path(qt, path, sel_id.clone()).await;
                        Ok(())
                    }
                    Cmd::RunAction(key) => {
                        browse.run_action(qt, key, sel_id.clone()).await;
                        Ok(())
                    }
                    Cmd::PlayNow(key) => {
                        browse.play_now(qt, key, sel_id.clone()).await;
                        Ok(())
                    }
                    Cmd::DismissActions => {
                        browse.leave_actions(sel_id.clone()).await;
                        Ok(())
                    }
                    Cmd::LoadMore => {
                        if let Err(e) = browse.load_page(qt).await {
                            tracing::warn!("load more failed: {e}");
                        }
                        Ok(())
                    }
                };
                if let Err(e) = result {
                    tracing::warn!("command failed: {e}");
                }
            }

            ev = events.recv() => {
                match ev? {
                    RoonEvent::CoreLost { .. } | RoonEvent::CoreUnpaired { .. } => return Ok(()),
                    _ => {}
                }
            }
        }
    }
}
