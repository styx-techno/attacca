//! The QML-facing QObject. All Roon state arrives from the worker thread via
//! `CxxQtThread::queue`; all user actions leave as `Cmd`s on a channel. The
//! QObject itself holds no protocol logic.

use crate::worker::{self, Cmd};
use core::pin::Pin;
use cxx_qt::{CxxQtType, Threading};
use tokio::sync::mpsc::UnboundedSender;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("cxx-qt-lib/qstringlist.h");
        type QStringList = cxx_qt_lib::QStringList;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, connection_state, cxx_name = "connectionState")]
        #[qproperty(QString, core_name, cxx_name = "coreName")]
        #[qproperty(QStringList, zone_list, cxx_name = "zoneList")]
        #[qproperty(i32, zone_index, cxx_name = "zoneIndex")]
        #[qproperty(QString, title)]
        #[qproperty(QString, artist)]
        #[qproperty(QString, album)]
        #[qproperty(QString, art_url, cxx_name = "artUrl")]
        #[qproperty(QString, play_state, cxx_name = "playState")]
        #[qproperty(bool, can_next, cxx_name = "canNext")]
        #[qproperty(bool, can_previous, cxx_name = "canPrevious")]
        #[qproperty(f64, seek_position, cxx_name = "seekPosition")]
        #[qproperty(f64, track_length, cxx_name = "trackLength")]
        #[qproperty(bool, has_volume, cxx_name = "hasVolume")]
        #[qproperty(f64, volume)]
        #[qproperty(f64, volume_min, cxx_name = "volumeMin")]
        #[qproperty(f64, volume_max, cxx_name = "volumeMax")]
        #[qproperty(QString, image_base, cxx_name = "imageBase")]
        #[qproperty(bool, browse_busy, cxx_name = "browseBusy")]
        #[qproperty(bool, shuffle)]
        #[qproperty(bool, auto_radio, cxx_name = "autoRadio")]
        /// "loop" | "loop_one" | "disabled"
        #[qproperty(QString, loop_mode, cxx_name = "loopMode")]
        /// Experimental queue editing over Roon's internal protocol:
        /// "off" | "connecting" | "ready" | "unavailable"
        #[qproperty(QString, queue_edit_state, cxx_name = "queueEditState")]
        /// Why editing is unavailable (for the UI), else empty.
        #[qproperty(QString, queue_edit_note, cxx_name = "queueEditNote")]
        /// Favorite state of the playing track (experimental; valid while
        /// `favorite_known`).
        #[qproperty(bool, favorite_known, cxx_name = "favoriteKnown")]
        #[qproperty(bool, track_favorite, cxx_name = "trackFavorite")]
        #[qproperty(bool, album_favorite, cxx_name = "albumFavorite")]
        #[qproperty(bool, has_album, cxx_name = "hasAlbum")]
        /// Every zone for the zone picker, as JSON, in zoneList order:
        /// [{name, state, nowPlaying, volume (or null), outputs}, …]
        #[qproperty(QString, zone_details, cxx_name = "zoneDetails")]
        type App = super::AppRust;

        /// Emitted when the browse view changes to a new list; the UI should
        /// clear its model. `in_search` marks the search hierarchy;
        /// `subtitle` and `image_key` describe the list itself (an album's
        /// artist and cover, an artist's picture), empty when absent.
        #[qsignal]
        #[cxx_name = "browseReset"]
        fn browse_reset(
            self: Pin<&mut App>,
            title: QString,
            level: i32,
            count: i32,
            in_search: bool,
            subtitle: QString,
            image_key: QString,
        );

        /// A JSON array of items to append to the browse model:
        /// [{title, subtitle, imageKey, itemKey, hint}, …]
        #[qsignal]
        #[cxx_name = "browseItems"]
        fn browse_items(self: Pin<&mut App>, items_json: QString);

        /// Transient user-facing notification.
        #[qsignal]
        fn toast(self: Pin<&mut App>, message: QString);

        /// Another launch asked us to come to the front (MPRIS Raise).
        #[qsignal]
        #[cxx_name = "raiseWindow"]
        fn raise_window(self: Pin<&mut App>);

        /// Full queue snapshot for the selected zone as a JSON array:
        /// [{queueItemId, title, subtitle, imageKey, length}, …]
        #[qsignal]
        #[cxx_name = "queueItems"]
        fn queue_items(self: Pin<&mut App>, items_json: QString);

        /// Grouping candidates for the selected zone as a JSON array:
        /// [{outputId, name, zoneName, inCurrent, canGroup}, …]
        /// Writable playlists as a JSON array: [{id, name}, …]
        #[qsignal]
        #[cxx_name = "playlistsLoaded"]
        fn playlists_loaded(self: Pin<&mut App>, playlists_json: QString);

        /// Signal path of the selected zone as JSON:
        /// {quality, qualityName, steps: [{quality, qualityName, text}, …]}
        #[qsignal]
        #[cxx_name = "signalPathLoaded"]
        fn signal_path_loaded(self: Pin<&mut App>, json: QString);

        /// Recent plays as a JSON array:
        /// [{title, artist, album, playedAt (Unix ms), secondsPlayed, fromRadio}, …]
        #[qsignal]
        #[cxx_name = "historyLoaded"]
        fn history_loaded(self: Pin<&mut App>, json: QString);

        /// Sidebar sections: titles of the browse root's items and of the
        /// Library's items, each a JSON array of strings.
        #[qsignal]
        #[cxx_name = "navLoaded"]
        fn nav_loaded(self: Pin<&mut App>, root_json: QString, library_json: QString);

        /// An action list to show as a popup over the current list:
        /// [{title, itemKey}, …]. Answer with runAction or dismissActions.
        #[qsignal]
        #[cxx_name = "actionsLoaded"]
        fn actions_loaded(self: Pin<&mut App>, title: QString, actions_json: QString);

        /// Tags as a JSON array: [{id, name}, …]
        #[qsignal]
        #[cxx_name = "tagsLoaded"]
        fn tags_loaded(self: Pin<&mut App>, tags_json: QString);

        #[qsignal]
        #[cxx_name = "groupInfo"]
        fn group_info(self: Pin<&mut App>, outputs_json: QString);

        /// Start discovery + the worker thread. Idempotent; call from QML once.
        #[qinvokable]
        fn start(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "selectZone"]
        fn select_zone(self: Pin<&mut Self>, index: i32);

        #[qinvokable]
        #[cxx_name = "playPause"]
        fn play_pause(self: Pin<&mut Self>);

        #[qinvokable]
        fn next(self: Pin<&mut Self>);

        #[qinvokable]
        fn previous(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "changeVolume"]
        fn change_volume(self: Pin<&mut Self>, value: f64);

        #[qinvokable]
        #[cxx_name = "seekTo"]
        fn seek_to(self: Pin<&mut Self>, seconds: f64);

        #[qinvokable]
        #[cxx_name = "browseHome"]
        fn browse_home(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "browseInto"]
        fn browse_into(self: Pin<&mut Self>, item_key: &QString);

        #[qinvokable]
        #[cxx_name = "browseBack"]
        fn browse_back(self: Pin<&mut Self>);

        /// `path_json` is a JSON array of item titles from the browse root.
        #[qinvokable]
        #[cxx_name = "browsePath"]
        fn browse_path(self: Pin<&mut Self>, path_json: &QString);

        #[qinvokable]
        #[cxx_name = "runAction"]
        fn run_action(self: Pin<&mut Self>, item_key: &QString);

        #[qinvokable]
        #[cxx_name = "dismissActions"]
        fn dismiss_actions(self: Pin<&mut Self>);

        /// Play an item right away (Roon's "Play Now"), e.g. an album tile
        /// or the album page's play button, without opening a popup.
        #[qinvokable]
        #[cxx_name = "playNow"]
        fn play_now(self: Pin<&mut Self>, item_key: &QString);

        #[qinvokable]
        fn search(self: Pin<&mut Self>, text: &QString);

        #[qinvokable]
        #[cxx_name = "loadMore"]
        fn load_more(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "playFromHere"]
        fn play_from_here(self: Pin<&mut Self>, queue_item_id: f64);

        #[qinvokable]
        #[cxx_name = "toggleShuffle"]
        fn toggle_shuffle(self: Pin<&mut Self>);

        /// Cycles disabled → loop → loop_one → disabled.
        #[qinvokable]
        #[cxx_name = "cycleLoop"]
        fn cycle_loop(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "toggleRadio"]
        fn toggle_radio(self: Pin<&mut Self>);

        /// Opt in to (or out of) features that use Roon's internal protocol.
        #[qinvokable]
        #[cxx_name = "setExperimental"]
        fn set_experimental(self: Pin<&mut Self>, on: bool);

        #[qinvokable]
        #[cxx_name = "removeQueueItem"]
        fn remove_queue_item(self: Pin<&mut Self>, queue_item_id: f64);

        /// Move `queue_item_id` directly before or after `anchor_id`.
        #[qinvokable]
        #[cxx_name = "moveQueueItem"]
        fn move_queue_item(self: Pin<&mut Self>, queue_item_id: f64, anchor_id: f64, after: bool);

        /// Remove everything after the current track.
        #[qinvokable]
        #[cxx_name = "clearUpcoming"]
        fn clear_upcoming(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "saveQueueAsPlaylist"]
        fn save_queue_as_playlist(self: Pin<&mut Self>, name: &QString);

        #[qinvokable]
        #[cxx_name = "requestPlaylists"]
        fn request_playlists(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "addPlayingToPlaylist"]
        fn add_playing_to_playlist(self: Pin<&mut Self>, playlist_id: &QString);

        /// Start Roon Radio from the playing track (replaces the queue).
        #[qinvokable]
        #[cxx_name = "startRadioFromTrack"]
        fn start_radio_from_track(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "requestSignalPath"]
        fn request_signal_path(self: Pin<&mut Self>);

        /// Set a local title for the playing album.
        #[qinvokable]
        #[cxx_name = "renameAlbum"]
        fn rename_album(self: Pin<&mut Self>, title: &QString);

        /// Drop the local title edit of the playing album.
        #[qinvokable]
        #[cxx_name = "resetAlbumTitle"]
        fn reset_album_title(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "requestHistory"]
        fn request_history(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "requestTags"]
        fn request_tags(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "tagPlaying"]
        fn tag_playing(self: Pin<&mut Self>, tag_id: &QString, album: bool);

        #[qinvokable]
        #[cxx_name = "toggleTrackFavorite"]
        fn toggle_track_favorite(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "toggleAlbumFavorite"]
        fn toggle_album_favorite(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "requestGroupInfo"]
        fn request_group_info(self: Pin<&mut Self>);

        /// `ids_json` is a JSON array of the output ids that should form the
        /// selected zone after applying.
        #[qinvokable]
        #[cxx_name = "applyGrouping"]
        fn apply_grouping(self: Pin<&mut Self>, ids_json: &QString);
    }

    impl cxx_qt::Threading for App {}
}

use cxx_qt_lib::{QString, QStringList};

pub struct AppRust {
    cmd_tx: Option<UnboundedSender<Cmd>>,

    connection_state: QString,
    core_name: QString,
    zone_list: QStringList,
    zone_index: i32,
    title: QString,
    artist: QString,
    album: QString,
    art_url: QString,
    play_state: QString,
    can_next: bool,
    can_previous: bool,
    seek_position: f64,
    track_length: f64,
    has_volume: bool,
    volume: f64,
    volume_min: f64,
    volume_max: f64,
    image_base: QString,
    browse_busy: bool,
    shuffle: bool,
    auto_radio: bool,
    loop_mode: QString,
    queue_edit_state: QString,
    queue_edit_note: QString,
    favorite_known: bool,
    track_favorite: bool,
    album_favorite: bool,
    has_album: bool,
    zone_details: QString,
}

impl Default for AppRust {
    fn default() -> Self {
        Self {
            cmd_tx: None,
            connection_state: QString::from("starting"),
            core_name: QString::default(),
            zone_list: QStringList::default(),
            zone_index: -1,
            title: QString::default(),
            artist: QString::default(),
            album: QString::default(),
            art_url: QString::default(),
            play_state: QString::from("Stopped"),
            can_next: false,
            can_previous: false,
            seek_position: 0.0,
            track_length: 0.0,
            has_volume: false,
            volume: 0.0,
            volume_min: 0.0,
            volume_max: 100.0,
            image_base: QString::default(),
            browse_busy: false,
            shuffle: false,
            auto_radio: false,
            loop_mode: QString::from("disabled"),
            queue_edit_state: QString::from("off"),
            queue_edit_note: QString::default(),
            favorite_known: false,
            track_favorite: false,
            album_favorite: false,
            has_album: false,
            zone_details: QString::from("[]"),
        }
    }
}

impl qobject::App {
    pub fn start(mut self: Pin<&mut Self>) {
        if self.cmd_tx.is_some() {
            return;
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let qt_thread = self.qt_thread();
        let worker_tx = tx.clone();
        self.as_mut().rust_mut().cmd_tx = Some(tx);
        std::thread::spawn(move || worker::run(qt_thread, worker_tx, rx));
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    pub fn select_zone(self: Pin<&mut Self>, index: i32) {
        if index >= 0 {
            self.send(Cmd::SelectZone(index as usize));
        }
    }

    pub fn play_pause(self: Pin<&mut Self>) {
        self.send(Cmd::PlayPause);
    }

    pub fn next(self: Pin<&mut Self>) {
        self.send(Cmd::Next);
    }

    pub fn previous(self: Pin<&mut Self>) {
        self.send(Cmd::Previous);
    }

    pub fn change_volume(self: Pin<&mut Self>, value: f64) {
        self.send(Cmd::SetVolume(value));
    }

    pub fn seek_to(self: Pin<&mut Self>, seconds: f64) {
        self.send(Cmd::Seek(seconds));
    }

    pub fn browse_home(self: Pin<&mut Self>) {
        self.send(Cmd::BrowseHome);
    }

    pub fn browse_into(self: Pin<&mut Self>, item_key: &QString) {
        self.send(Cmd::BrowseInto(item_key.to_string()));
    }

    pub fn browse_back(self: Pin<&mut Self>) {
        self.send(Cmd::BrowseBack);
    }

    pub fn browse_path(self: Pin<&mut Self>, path_json: &QString) {
        match serde_json::from_str::<Vec<String>>(&path_json.to_string()) {
            Ok(path) => self.send(Cmd::BrowsePath(path)),
            Err(e) => tracing::warn!("browsePath: bad path: {e}"),
        }
    }

    pub fn run_action(self: Pin<&mut Self>, item_key: &QString) {
        self.send(Cmd::RunAction(item_key.to_string()));
    }

    pub fn dismiss_actions(self: Pin<&mut Self>) {
        self.send(Cmd::DismissActions);
    }

    pub fn play_now(self: Pin<&mut Self>, item_key: &QString) {
        self.send(Cmd::PlayNow(item_key.to_string()));
    }

    pub fn search(self: Pin<&mut Self>, text: &QString) {
        let text = text.to_string();
        if !text.trim().is_empty() {
            self.send(Cmd::Search(text));
        }
    }

    pub fn load_more(self: Pin<&mut Self>) {
        self.send(Cmd::LoadMore);
    }

    pub fn play_from_here(self: Pin<&mut Self>, queue_item_id: f64) {
        self.send(Cmd::PlayFromHere(queue_item_id as u64));
    }

    pub fn toggle_shuffle(self: Pin<&mut Self>) {
        let next = !*self.shuffle();
        self.send(Cmd::SetShuffle(next));
    }

    pub fn cycle_loop(self: Pin<&mut Self>) {
        let next = match self.loop_mode().to_string().as_str() {
            "disabled" => "loop",
            "loop" => "loop_one",
            _ => "disabled",
        };
        self.send(Cmd::SetLoop(next.to_owned()));
    }

    pub fn toggle_radio(self: Pin<&mut Self>) {
        let next = !*self.auto_radio();
        self.send(Cmd::SetRadio(next));
    }

    pub fn set_experimental(self: Pin<&mut Self>, on: bool) {
        self.send(Cmd::SetExperimental(on));
    }

    pub fn remove_queue_item(self: Pin<&mut Self>, queue_item_id: f64) {
        self.send(Cmd::QueueRemove(queue_item_id as u64));
    }

    pub fn move_queue_item(self: Pin<&mut Self>, queue_item_id: f64, anchor_id: f64, after: bool) {
        self.send(Cmd::QueueMove {
            id: queue_item_id as u64,
            anchor: anchor_id as u64,
            after,
        });
    }

    pub fn clear_upcoming(self: Pin<&mut Self>) {
        self.send(Cmd::QueueClearUpcoming);
    }

    pub fn save_queue_as_playlist(self: Pin<&mut Self>, name: &QString) {
        let name = name.to_string().trim().to_owned();
        if !name.is_empty() {
            self.send(Cmd::SaveQueue(name));
        }
    }

    pub fn request_playlists(self: Pin<&mut Self>) {
        self.send(Cmd::ListPlaylists);
    }

    pub fn add_playing_to_playlist(self: Pin<&mut Self>, playlist_id: &QString) {
        self.send(Cmd::AddPlayingToPlaylist(playlist_id.to_string()));
    }

    pub fn start_radio_from_track(self: Pin<&mut Self>) {
        self.send(Cmd::StartRadio);
    }

    pub fn request_signal_path(self: Pin<&mut Self>) {
        self.send(Cmd::SignalPath);
    }

    pub fn rename_album(self: Pin<&mut Self>, title: &QString) {
        let title = title.to_string().trim().to_owned();
        if !title.is_empty() {
            self.send(Cmd::RenameAlbum(Some(title)));
        }
    }

    pub fn reset_album_title(self: Pin<&mut Self>) {
        self.send(Cmd::RenameAlbum(None));
    }

    pub fn request_history(self: Pin<&mut Self>) {
        self.send(Cmd::History);
    }

    pub fn request_tags(self: Pin<&mut Self>) {
        self.send(Cmd::ListTags);
    }

    pub fn tag_playing(self: Pin<&mut Self>, tag_id: &QString, album: bool) {
        self.send(Cmd::TagPlaying { id: tag_id.to_string(), album });
    }

    pub fn toggle_track_favorite(self: Pin<&mut Self>) {
        let on = !*self.track_favorite();
        self.send(Cmd::SetFavorite { album: false, on });
    }

    pub fn toggle_album_favorite(self: Pin<&mut Self>) {
        let on = !*self.album_favorite();
        self.send(Cmd::SetFavorite { album: true, on });
    }

    pub fn request_group_info(self: Pin<&mut Self>) {
        self.send(Cmd::GroupInfo);
    }

    pub fn apply_grouping(self: Pin<&mut Self>, ids_json: &QString) {
        match serde_json::from_str::<Vec<String>>(&ids_json.to_string()) {
            Ok(ids) if !ids.is_empty() => self.send(Cmd::ApplyGrouping(ids)),
            Ok(_) => {}
            Err(e) => tracing::warn!("applyGrouping: bad ids payload: {e}"),
        }
    }
}
