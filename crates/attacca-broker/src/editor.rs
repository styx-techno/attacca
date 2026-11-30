//! A background task that owns at most one [`Session`] and runs queue edits
//! on it, so UI code only sends requests and receives status.
//!
//! - Lazy: nothing connects until [`Editor::spawn`] is called (the user
//!   opted in), and the probe runs once to decide whether to offer editing.
//! - Short-lived: the session closes after [`IDLE`] without edits and is
//!   reopened on the next one.
//! - Fail-closed: an incompatible Core flips the status to `Unavailable` and
//!   the editor stops connecting until it is re-created.

use crate::favorites;
use crate::metadata::{self, TitleEdit};
use crate::playlists;
use crate::queue::{self, Placement};
use crate::radio;
use crate::signal_path;
use crate::tags;
use crate::session::{Error, Session};
use std::time::Duration;
use tokio::sync::mpsc;

/// Close an unused session after this long.
pub const IDLE: Duration = Duration::from_secs(90);
/// Don't hammer a Core that just refused us.
const RETRY_AFTER: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct Target {
    pub host: String,
    pub server_broker_id: [u8; 16],
    pub client_name: String,
}

#[derive(Debug, Clone)]
pub enum Op {
    Remove { zone_id: String, ids: Vec<u64> },
    Move { zone_id: String, ids: Vec<u64>, to: Placement },
    ClearUpcoming { zone_id: String },
    /// Report the playing track's favorite state (answered with
    /// [`Event::Favorites`]).
    RefreshFavorites { zone_id: String },
    /// Heart or un-heart the playing track or its album — only if the
    /// playing track is still `expect_track_id`.
    SetFavorite {
        zone_id: String,
        expect_track_id: i64,
        album: bool,
        on: bool,
    },
    /// List writable playlists (answered with [`Event::Playlists`]).
    ListPlaylists,
    /// Save the zone's queue as a new playlist.
    SaveQueue { zone_id: String, name: String },
    /// Append the playing track (if still `expect_track_id`) to a playlist.
    AddPlayingToPlaylist {
        zone_id: String,
        expect_track_id: i64,
        playlist_id: String,
    },
    /// Start Roon Radio seeded by the playing track (if still
    /// `expect_track_id`). Replaces the zone's queue.
    StartRadio { zone_id: String, expect_track_id: i64 },
    /// Read the zone's signal path (answered with [`Event::SignalPath`]).
    SignalPath { zone_id: String },
    /// List tags (answered with [`Event::Tags`]).
    ListTags,
    /// Set a local title for the playing album (`None` drops the user's
    /// title edit again), if the playing track is still `expect_track_id`.
    RenameAlbum {
        zone_id: String,
        expect_track_id: i64,
        title: Option<String>,
    },
    /// The last `max` plays (answered with [`Event::History`]).
    History { max: usize },
    /// Tag the playing track (or its album), if still `expect_track_id`.
    TagPlaying {
        zone_id: String,
        expect_track_id: i64,
        tag_id: String,
        album: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Probing the Core.
    Connecting,
    /// Edits are possible.
    Ready,
    /// This Core does not speak the protocol we know; edits stay off.
    Unavailable(String),
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(Status),
    /// An edit failed; the message is meant for the user.
    Failed(String),
    /// Favorite state of the track playing in `zone_id`.
    Favorites {
        zone_id: String,
        track_id: i64,
        track: bool,
        album: bool,
        has_album: bool,
    },
    /// Writable playlists as (stable id, name).
    Playlists(Vec<(String, String)>),
    /// Signal path of `zone_id`: overall quality and (quality, text) steps.
    /// Qualities are Roon's levels, see [`signal_path::quality_name`].
    SignalPath {
        zone_id: String,
        quality: i64,
        steps: Vec<(i64, String)>,
    },
    /// Recent plays, newest first.
    History(Vec<tags::HistoryEntry>),
    /// Tags as (stable id, name).
    Tags(Vec<(String, String)>),
    /// An action succeeded; the message is meant for the user.
    Done(String),
}

/// Handle to the editor task. Dropping it stops the task and closes the
/// connection.
pub struct Editor {
    tx: mpsc::UnboundedSender<Op>,
}

impl Editor {
    pub fn spawn(target: Target, on_event: impl Fn(Event) + Send + Sync + 'static) -> Editor {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run(target, rx, on_event));
        Editor { tx }
    }

    pub fn send(&self, op: Op) {
        let _ = self.tx.send(op);
    }
}

async fn open(target: &Target) -> Result<Session, Error> {
    let s = Session::connect(&target.host, target.server_broker_id, &target.client_name).await?;
    let zones = queue::probe(&s).await?;
    tracing::info!("broker: connected to {} ({zones} zone(s))", target.host);
    Ok(s)
}

/// Whether a failure means "this Core is incompatible" rather than "try again".
fn is_fatal(e: &Error) -> bool {
    matches!(e, Error::Handshake(_) | Error::Unsupported(_) | Error::Protocol(_))
}

async fn run(target: Target, mut rx: mpsc::UnboundedReceiver<Op>, on_event: impl Fn(Event)) {
    on_event(Event::Status(Status::Connecting));
    let mut session = match open(&target).await {
        Ok(s) => {
            on_event(Event::Status(Status::Ready));
            Some(s)
        }
        Err(e) => {
            tracing::warn!("broker: probe failed: {e}");
            on_event(Event::Status(Status::Unavailable(e.to_string())));
            if is_fatal(&e) {
                // Drain and refuse: re-enabling creates a fresh editor.
                while rx.recv().await.is_some() {}
                return;
            }
            None
        }
    };
    let mut last_fail: Option<tokio::time::Instant> = None;

    loop {
        let op = if session.is_some() {
            match tokio::time::timeout(IDLE, rx.recv()).await {
                Ok(op) => op,
                Err(_) => {
                    tracing::debug!("broker: idle, closing session");
                    session = None;
                    continue;
                }
            }
        } else {
            rx.recv().await
        };
        let Some(op) = op else { return };

        if session.as_ref().is_some_and(Session::is_closed) {
            session = None;
        }
        if session.is_none() {
            if last_fail.is_some_and(|t| t.elapsed() < RETRY_AFTER) {
                on_event(Event::Failed("Roon Core not reachable for editing right now".into()));
                continue;
            }
            match open(&target).await {
                Ok(s) => {
                    session = Some(s);
                    on_event(Event::Status(Status::Ready));
                }
                Err(e) => {
                    tracing::warn!("broker: reconnect failed: {e}");
                    last_fail = Some(tokio::time::Instant::now());
                    if is_fatal(&e) {
                        on_event(Event::Status(Status::Unavailable(e.to_string())));
                        while rx.recv().await.is_some() {}
                        return;
                    }
                    on_event(Event::Failed(format!("Queue edit failed: {e}")));
                    continue;
                }
            }
        }
        let Some(s) = session.as_ref() else { continue };

        let res = match &op {
            Op::Remove { zone_id, ids } => queue::remove(s, zone_id, ids).await,
            Op::Move { zone_id, ids, to } => queue::move_items(s, zone_id, ids, *to).await,
            Op::ClearUpcoming { zone_id } => queue::clear_upcoming(s, zone_id).await.map(|_| ()),
            Op::RefreshFavorites { zone_id } => report_favorites(s, zone_id, &on_event).await,
            Op::SetFavorite { zone_id, expect_track_id, album, on } => {
                set_favorite(s, zone_id, *expect_track_id, *album, *on, &on_event).await
            }
            Op::ListPlaylists => playlists::list(s).await.map(|v| {
                on_event(Event::Playlists(
                    v.into_iter()
                        .filter(|p| p.writable && !p.id.is_empty())
                        .map(|p| (p.id, p.name))
                        .collect(),
                ))
            }),
            Op::SaveQueue { zone_id, name } => playlists::save_queue(s, zone_id, name)
                .await
                .map(|_| on_event(Event::Done(format!("Saved queue as \"{name}\"")))),
            Op::AddPlayingToPlaylist { zone_id, expect_track_id, playlist_id } => {
                add_playing(s, zone_id, *expect_track_id, playlist_id, &on_event).await
            }
            Op::StartRadio { zone_id, expect_track_id } => {
                start_radio(s, zone_id, *expect_track_id, &on_event).await
            }
            Op::SignalPath { zone_id } => signal_path::get(s, zone_id).await.map(|sp| {
                on_event(Event::SignalPath {
                    zone_id: zone_id.clone(),
                    quality: sp.quality,
                    steps: sp.steps.into_iter().map(|st| (st.quality, st.text)).collect(),
                })
            }),
            Op::RenameAlbum { zone_id, expect_track_id, title } => {
                rename_album(s, zone_id, *expect_track_id, title.as_deref(), &on_event).await
            }
            Op::History { max } => {
                tags::history(s, *max).await.map(|v| on_event(Event::History(v)))
            }
            Op::ListTags => tags::list(s).await.map(|v| {
                on_event(Event::Tags(
                    v.into_iter().filter(|t| !t.id.is_empty()).map(|t| (t.id, t.name)).collect(),
                ))
            }),
            Op::TagPlaying { zone_id, expect_track_id, tag_id, album } => {
                tag_playing(s, zone_id, *expect_track_id, tag_id, *album, &on_event).await
            }
        };
        if let Err(e) = res {
            tracing::warn!("broker: {op:?} failed: {e}");
            if matches!(op, Op::RefreshFavorites { .. }) {
                // Nothing playing or not loaded: not worth a toast.
                continue;
            }
            let what = match op {
                Op::SetFavorite { .. } => "Favorite",
                Op::ListPlaylists | Op::SaveQueue { .. } | Op::AddPlayingToPlaylist { .. } => {
                    "Playlist"
                }
                Op::StartRadio { .. } => "Roon Radio",
                Op::SignalPath { .. } => "Signal path",
                Op::ListTags | Op::TagPlaying { .. } => "Tag",
                Op::History { .. } => "History",
                Op::RenameAlbum { .. } => "Rename album",
                _ => "Queue edit",
            };
            on_event(Event::Failed(format!("{what} failed: {e}")));
            // Start from a fresh session (and fresh handles) next time.
            session = None;
        }
    }
}

async fn report_favorites(s: &Session, zone_id: &str, on_event: &impl Fn(Event)) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if let Some(track_id) = np.track_id {
        on_event(Event::Favorites {
            zone_id: zone_id.to_owned(),
            track_id,
            track: np.track_favorite,
            album: np.album_favorite,
            has_album: np.album_id.is_some(),
        });
    }
    Ok(())
}

async fn set_favorite(
    s: &Session,
    zone_id: &str,
    expect_track_id: i64,
    album: bool,
    on: bool,
    on_event: &impl Fn(Event),
) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if np.track_id != Some(expect_track_id) {
        // The track changed under the user's click; don't heart the wrong one.
        return report_favorites(s, zone_id, on_event).await;
    }
    let target = if album { favorites::Target::Album } else { favorites::Target::Track };
    favorites::set_favorite(s, &np, target, on).await?;
    // The Core pushes the new state to this session; report it once it lands.
    s.wait_for(Duration::from_secs(3), |g| {
        favorites::state(g, zone_id, album) == Some(on)
    })
    .await;
    report_favorites(s, zone_id, on_event).await
}

async fn add_playing(
    s: &Session,
    zone_id: &str,
    expect_track_id: i64,
    playlist_id: &str,
    on_event: &impl Fn(Event),
) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if np.track_id != Some(expect_track_id) {
        return Err(Error::Unsupported("the track changed; try again".into()));
    }
    let pl = playlists::find(s, playlist_id).await?;
    let name = playlists::name_of(s, pl).unwrap_or_default();
    playlists::add_track(s, pl, &np).await?;
    on_event(Event::Done(format!("Added \"{}\" to \"{name}\"", np.title)));
    Ok(())
}

async fn start_radio(
    s: &Session,
    zone_id: &str,
    expect_track_id: i64,
    on_event: &impl Fn(Event),
) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if np.track_id != Some(expect_track_id) {
        return Err(Error::Unsupported("the track changed; try again".into()));
    }
    radio::start_from_track(s, zone_id, &np).await?;
    on_event(Event::Done(format!("Roon Radio started from \"{}\"", np.title)));
    Ok(())
}

async fn tag_playing(
    s: &Session,
    zone_id: &str,
    expect_track_id: i64,
    tag_id: &str,
    album: bool,
    on_event: &impl Fn(Event),
) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if np.track_id != Some(expect_track_id) {
        return Err(Error::Unsupported("the track changed; try again".into()));
    }
    let tag = tags::list(s)
        .await?
        .into_iter()
        .find(|t| t.id == tag_id)
        .ok_or_else(|| Error::Unsupported("tag not found".into()))?;
    tags::tag_playing(s, tag.oid, &np, album, true).await?;
    let name = tag.name;
    let what = if album { &np.album_title } else { &np.title };
    on_event(Event::Done(format!("Tagged \"{what}\" with \"{name}\"")));
    Ok(())
}

async fn rename_album(
    s: &Session,
    zone_id: &str,
    expect_track_id: i64,
    title: Option<&str>,
    on_event: &impl Fn(Event),
) -> Result<(), Error> {
    let np = favorites::now_playing(s, zone_id).await?;
    if np.track_id != Some(expect_track_id) {
        return Err(Error::Unsupported("the track changed; try again".into()));
    }
    let id = np
        .album_id
        .ok_or_else(|| Error::Unsupported("this album is not in the library".into()))?;
    let edit = match title {
        Some(t) => TitleEdit::Set(t.to_owned()),
        None => TitleEdit::Clear,
    };
    metadata::edit_album_title(s, id, &edit).await?;
    on_event(Event::Done(match title {
        Some(t) => format!("Renamed \"{}\" to \"{t}\"", np.album_title),
        None => format!("Restored the original title of \"{}\"", np.album_title),
    }));
    Ok(())
}
