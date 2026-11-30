import QtCore
import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Material
import QtQuick.Effects
import QtQuick.Layouts
import org.attacca

// Layout follows the convention Roon's desktop app established — sidebar
// navigation, a persistent transport bar along the bottom, and the queue as a
// right-hand panel — so muscle memory carries over. The icons are our own.
ApplicationWindow {
    id: root
    visible: true
    width: 1180
    height: 780
    minimumWidth: 640
    minimumHeight: 560
    title: "Attacca"
    color: "#0f0f13"
    Material.theme: Material.Dark
    Material.accent: "#e8735a"
    Material.background: "#0f0f13"

    readonly property color panelColor: "#141419"
    readonly property color railColor: "#0b0b0e"
    readonly property color lineColor: "#232329"
    readonly property color textDim: "#8a8b96"
    readonly property color textOff: "#55565f"

    property string browseTitle: ""
    property int browseLevel: 0
    property int browseCount: 0
    property bool inSearch: false
    property bool gridMode: false
    // What the shown list itself is: an album's artist and cover, an
    // artist's picture. Album and artist pages get Roon's header layout.
    property string browseSubtitle: ""
    property string browseImage: ""
    // "album", "artist" or "" for a plain list.
    property string pageKind: ""
    // The page's own "Play Album"/"Play Artist" entry, lifted out of the
    // list into the header's buttons (counted in browseSkipped).
    property string playKey: ""
    property int browseSkipped: 0
    property string activeNav: ""
    property bool queueOpen: false
    // Opt-in: queue editing through Roon's internal (unofficial) protocol.
    property bool experimentalQueue: false
    readonly property bool canEditQueue: app.queueEditState === "ready"
    property bool npOpen: false
    // Sidebar entry the user last opened, as a JSON path of browse titles.
    // Roon reopens where you left off; so do we (Albums on first start).
    property string lastNav: '["Library","Albums"]'
    property bool navRestored: false
    property var rootSections: []

    // At the browse root the sidebar already lists every section, so repeating
    // it in the content area is pure duplication — show a prompt instead.
    readonly property bool atRoot: browseLevel === 0 && !inSearch

    Settings {
        location: StandardPaths.writableLocation(StandardPaths.GenericConfigLocation)
                  + "/attacca/ui.conf"
        property alias windowWidth: root.width
        property alias windowHeight: root.height
        property alias queueOpen: root.queueOpen
        property alias experimentalQueue: root.experimentalQueue
        property alias lastNav: root.lastNav
    }

    // A reconnect starts again at the browse root; reopen the last section.
    Connections {
        target: app
        function onConnectionStateChanged() {
            if (app.connectionState !== "connected")
                root.navRestored = false
        }
    }

    function openNav(pathJson) {
        root.activeNav = pathJson
        root.lastNav = pathJson
        root.npOpen = false
        app.browsePath(pathJson)
    }

    Shortcut {
        sequence: "Space"
        enabled: !searchField.activeFocus
        onActivated: app.playPause()
    }
    Shortcut { sequence: "Ctrl+Right"; onActivated: app.next() }
    Shortcut { sequence: "Ctrl+Left"; onActivated: app.previous() }
    Shortcut {
        sequence: "Ctrl+F"
        onActivated: {
            root.npOpen = false
            searchField.forceActiveFocus()
            searchField.selectAll()
        }
    }
    Shortcut {
        sequence: "Ctrl+Q"
        onActivated: root.queueOpen = !root.queueOpen
    }
    Shortcut {
        sequence: "Escape"
        enabled: searchField.activeFocus || root.npOpen
                 || root.browseLevel > 0 || root.inSearch
        onActivated: {
            if (root.npOpen)
                root.npOpen = false
            else if (searchField.activeFocus)
                searchField.focus = false
            else if (root.inSearch && root.browseLevel === 0)
                app.browseHome()
            else
                app.browseBack()
        }
    }

    App {
        id: app
        Component.onCompleted: {
            app.start()
            app.setExperimental(root.experimentalQueue)
        }

        onBrowseReset: (title, level, count, isSearch, subtitle, imageKey) => {
            browseModel.clear()
            root.browseSubtitle = subtitle
            root.browseImage = imageKey
            root.pageKind = ""
            root.playKey = ""
            root.browseSkipped = 0
            root.browseTitle = title
            root.browseLevel = level
            root.browseCount = count
            root.inSearch = isSearch
            if (level === 0 && !isSearch) {
                root.activeNav = ""
                if (!root.navRestored) {
                    root.navRestored = true
                    if (root.lastNav !== "")
                        root.openNav(root.lastNav)
                }
            }
        }

        onBrowseItems: json => {
            let items = JSON.parse(json)
            const firstBatch = browseModel.count === 0 && root.browseSkipped === 0

            // An album or artist opens with a "Play Album"/"Play Artist"
            // entry; Roon shows that as buttons in a header, not a row.
            if (firstBatch && items.length > 0 && root.browseLevel > 0
                    && items[0].hint === "action_list"
                    && items[0].title.indexOf("Play ") === 0) {
                root.playKey = items[0].itemKey
                root.browseSkipped = 1
                items = items.slice(1)
            }

            for (const it of items)
                browseModel.append(it)

            if (firstBatch && items.length > 0) {
                let withArt = 0
                for (const it of items)
                    if (it.imageKey !== "")
                        withArt++
                root.gridMode = app.imageBase.toString() !== ""
                        && withArt / items.length >= 0.5
                if (root.playKey !== "")
                    root.pageKind = root.gridMode ? "artist" : "album"
            }
        }

        // The sidebar is built from what the core actually offers, laid out
        // the way Roon's desktop app does: the services and radio first, then
        // "My Library" opened up (Albums, Artists, …) with Playlists, and
        // Roon's Settings in the menu instead of the list.
        onNavLoaded: (rootJson, libraryJson) => {
            const top = JSON.parse(rootJson)
            const lib = JSON.parse(libraryJson)
            root.rootSections = top
            const skip = t => ["library", "settings", "search", "playlists"]
                              .indexOf(t.toLowerCase()) >= 0
            navModel.clear()
            for (const t of top)
                if (!skip(t))
                    navModel.append({ header: false, title: t, path: JSON.stringify([t]) })
            if (lib.length > 0 || top.indexOf("Playlists") >= 0)
                navModel.append({ header: true, title: "My Library", path: "" })
            const libPath = top.find(t => t.toLowerCase() === "library") || "Library"
            for (const t of lib)
                if (t.toLowerCase() !== "search")
                    navModel.append({ header: false, title: t, path: JSON.stringify([libPath, t]) })
            for (const t of top)
                if (t.toLowerCase() === "playlists")
                    navModel.append({ header: false, title: t, path: JSON.stringify([t]) })
        }

        onActionsLoaded: (title, json) => {
            actionModel.clear()
            for (const a of JSON.parse(json))
                actionModel.append(a)
            actionMenu.heading = title
            actionMenu.chosen = ""
            if (actionModel.count > 0)
                actionMenu.popup()
            else
                app.dismissActions()
        }

        onToast: message => {
            toastLabel.text = message
            toastTimer.restart()
        }

        onQueueItems: json => {
            const items = JSON.parse(json)
            queueModel.clear()
            for (const it of items)
                queueModel.append(it)
        }

        onPlaylistsLoaded: json => {
            playlistModel.clear()
            for (const p of JSON.parse(json))
                playlistModel.append(p)
            if (playlistModel.count > 0)
                playlistMenu.open()
            else {
                toastLabel.text = "No editable playlists"
                toastTimer.restart()
            }
        }

        onSignalPathLoaded: json => {
            const sp = JSON.parse(json)
            signalPathModel.clear()
            for (const st of sp.steps)
                signalPathModel.append(st)
            signalPathPopup.overall = sp.steps.length > 0 ? sp.qualityName : ""
            signalPathPopup.open()
        }

        onHistoryLoaded: json => {
            historyModel.clear()
            for (const h of JSON.parse(json))
                historyModel.append({
                    title: h.title,
                    detail: [h.artist, h.album].filter(x => x).join(" \u00b7 "),
                    when: h.playedAt ? root.playedWhen(h.playedAt) : "",
                    fromRadio: h.fromRadio
                })
            historyDialog.open()
        }

        onTagsLoaded: json => {
            tagModel.clear()
            for (const t of JSON.parse(json))
                tagModel.append(t)
            if (tagModel.count > 0)
                tagMenu.open()
            else {
                toastLabel.text = "No tags yet"
                toastTimer.restart()
            }
        }

        onRaiseWindow: {
            root.show()
            root.raise()
            root.requestActivate()
        }

        onGroupInfo: json => {
            const outputs = JSON.parse(json)
            groupModel.clear()
            for (const o of outputs)
                groupModel.append({
                    outputId: o.outputId,
                    name: o.name,
                    zoneName: o.zoneName,
                    canGroup: o.canGroup,
                    checked: o.inCurrent
                })
            groupDialog.open()
        }
    }

    ListModel { id: browseModel }
    ListModel { id: queueModel }
    ListModel { id: groupModel }
    ListModel { id: playlistModel }
    ListModel { id: tagModel }
    ListModel { id: signalPathModel }
    ListModel { id: actionModel }
    ListModel { id: historyModel }

    // "18:37" for today, otherwise "30.11. 18:37" in the user's locale.
    function playedWhen(ms) {
        const d = new Date(ms)
        const time = d.toLocaleTimeString(Qt.locale(), "HH:mm")
        if (d.toDateString() === new Date().toDateString())
            return time
        return d.toLocaleDateString(Qt.locale(), "dd.MM.") + " " + time
    }

    function qualityColor(q) {
        // Roon's colours: purple lossless/enhanced, green high, yellow low.
        if (q >= 3) return "#a678ff"
        if (q === 2) return "#4caf50"
        if (q === 1) return "#e0b030"
        return "#8a8b95"
    }
    ListModel { id: navModel }

    function fmt(s) {
        s = Math.max(0, Math.round(s))
        var m = Math.floor(s / 60)
        var sec = s % 60
        return m + ":" + (sec < 10 ? "0" : "") + sec
    }

    function thumb(key, px) {
        return key === "" ? ""
                          : app.imageBase + key + "?scale=fit&width=" + px
                            + "&height=" + px + "&format=image/jpeg"
    }

    function maybeLoadMore() {
        if (browseModel.count + root.browseSkipped < root.browseCount && !app.browseBusy)
            app.loadMore()
    }

    function rootHas(title) {
        return root.rootSections.indexOf(title) >= 0
    }

    function navIcon(title) {
        const t = title.toLowerCase()
        if (t.indexOf("artist") >= 0 || t.indexOf("composer") >= 0) return "qrc:/icons/artist.svg"
        if (t.indexOf("track") >= 0) return "qrc:/icons/note.svg"
        if (t.indexOf("tag") >= 0) return "qrc:/icons/tag.svg"
        if (t.indexOf("album") >= 0) return "qrc:/icons/album.svg"
        if (t.indexOf("playlist") >= 0) return "qrc:/icons/playlist.svg"
        if (t.indexOf("radio") >= 0) return "qrc:/icons/radio.svg"
        if (t.indexOf("search") >= 0) return "qrc:/icons/search.svg"
        if (t.indexOf("setting") >= 0) return "qrc:/icons/settings.svg"
        return "qrc:/icons/library.svg"
    }

    // Flickable's built-in wheel handling is tuned for touch physics and
    // crawls on a desktop mouse wheel; scroll a real step per notch instead.
    // Trust angleDelta: on Wayland a mouse wheel ALSO carries a tiny
    // pixelDelta (~15px per notch from libinput), which must not win.
    // Full notches glide via `anim` (the target accumulates, so fast spinning
    // keeps momentum); sub-notch deltas from touchpads/free-spin wheels are
    // applied directly to preserve their native smoothness.
    function wheelScroll(view, anim, event) {
        view.cancelFlick()
        const maxY = view.originY + Math.max(0, view.contentHeight - view.height)
        const clamp = y => Math.max(view.originY, Math.min(maxY, y))
        const dy = event.angleDelta.y !== 0 ? event.angleDelta.y / 120 * 240
                                            : event.pixelDelta.y
        if (Math.abs(event.angleDelta.y) >= 120) {
            const base = anim.running ? anim.to : view.contentY
            anim.stop()
            anim.from = view.contentY
            anim.to = clamp(base - dy)
            anim.start()
        } else {
            anim.stop()
            view.contentY = clamp(view.contentY - dy)
        }
        event.accepted = true
    }

    function countText(n, one, many) {
        return Number(n).toLocaleString(Qt.locale(), "f", 0) + " " + (n === 1 ? one : many)
    }

    // Track rows on an album page come as "3. Title"; split off the number
    // so it can sit in its own column like in Roon.
    function trackParts(title) {
        const m = /^(\d+)\.\s+(.*)$/.exec(title)
        return m ? { number: m[1], title: m[2] } : { number: "", title: title }
    }

    // ── Page header: Roon's album/artist layout, or a large title ──
    // A Component, not an inline component: those can't see this file's ids.
    Component {
        id: pageHeaderBody
        Item {
            readonly property bool rich: root.pageKind !== ""
            implicitHeight: rich ? hero.implicitHeight + 40 : plain.implicitHeight + 28

            // Album / artist: artwork left, text and play buttons right.
            RowLayout {
                id: hero
                visible: parent.rich
                anchors { left: parent.left; right: parent.right; top: parent.top }
                anchors.margins: 16
                anchors.topMargin: 22
                spacing: 24

                Rectangle {
                    Layout.preferredWidth: root.pageKind === "artist" ? 168 : 216
                    Layout.preferredHeight: Layout.preferredWidth
                    Layout.alignment: Qt.AlignTop
                    radius: root.pageKind === "artist" ? width / 2 : 4
                    color: "#191920"
                    clip: true

                    Image {
                        id: heroArt
                        anchors.fill: parent
                        source: root.thumb(root.browseImage, 480)
                        fillMode: Image.PreserveAspectCrop
                        asynchronous: true
                        visible: root.pageKind !== "artist"
                    }
                    // Round artist picture, as in Roon.
                    MultiEffect {
                        anchors.fill: parent
                        source: heroArt
                        visible: root.pageKind === "artist"
                        maskEnabled: true
                        maskSource: heroMask
                    }
                    Item {
                        id: heroMask
                        anchors.fill: parent
                        layer.enabled: true
                        visible: false
                        Rectangle {
                            anchors.fill: parent
                            radius: width / 2
                        }
                    }
                    Image {
                        anchors.centerIn: parent
                        source: root.pageKind === "artist" ? "qrc:/icons/artist.svg"
                                                           : "qrc:/icons/album.svg"
                        sourceSize.width: 48
                        sourceSize.height: 48
                        opacity: 0.15
                        visible: root.browseImage === ""
                    }
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.alignment: Qt.AlignVCenter
                    spacing: 6

                    Label {
                        text: root.pageKind === "artist" ? "ARTIST" : "ALBUM"
                        font.pixelSize: 11
                        font.bold: true
                        font.letterSpacing: 1.2
                        color: root.textDim
                    }
                    Label {
                        Layout.fillWidth: true
                        text: root.browseTitle
                        font.pixelSize: 30
                        font.bold: true
                        wrapMode: Text.WordWrap
                        maximumLineCount: 2
                        elide: Text.ElideRight
                    }
                    Label {
                        Layout.fillWidth: true
                        text: root.browseSubtitle
                        font.pixelSize: 16
                        color: "#c9cad4"
                        elide: Text.ElideRight
                        visible: text !== ""
                    }
                    Label {
                        text: root.pageKind === "artist"
                              ? root.countText(browseModel.count, "album", "albums")
                              : root.countText(browseModel.count, "track", "tracks")
                        font.pixelSize: 12
                        color: root.textDim
                    }

                    RowLayout {
                        Layout.topMargin: 10
                        spacing: 8

                        Button {
                            text: "Play now"
                            icon.source: "qrc:/icons/play.svg"
                            icon.width: 16
                            icon.height: 16
                            icon.color: "#101014"
                            Material.background: root.Material.accent
                            Material.foreground: "#101014"
                            onClicked: app.playNow(root.playKey)
                        }
                        // Everything else Roon offers for it (Add Next, Queue,
                        // Start Radio, Shuffle, …) in the usual popup.
                        Button {
                            text: "\u22ef"
                            flat: true
                            ToolTip.visible: hovered
                            ToolTip.text: "More options"
                            onClicked: app.browseInto(root.playKey)
                        }
                    }
                }
            }

            // Any other list: large title with the item count, like Roon's
            // "Albums · 1,964".
            RowLayout {
                id: plain
                visible: !parent.rich
                anchors { left: parent.left; right: parent.right; top: parent.top }
                anchors.margins: 16
                anchors.topMargin: 18
                spacing: 12

                Label {
                    text: root.browseTitle
                    font.pixelSize: 26
                    font.bold: true
                    elide: Text.ElideRight
                    Layout.maximumWidth: parent.width * 0.7
                }
                Label {
                    Layout.alignment: Qt.AlignBaseline
                    text: root.countText(root.browseCount - root.browseSkipped, "item", "items")
                    font.pixelSize: 13
                    color: root.textDim
                }
                Item { Layout.fillWidth: true }
            }
        }
    }

    // ══════════════════════════════ Main shell ═════════════════════════════
    Item {
        anchors.fill: parent
        visible: app.connectionState === "connected"

        // ───────────────────────────── Sidebar ─────────────────────────────
        Rectangle {
            id: sidebar
            anchors { left: parent.left; top: parent.top; bottom: transport.top }
            width: 224
            color: root.railColor

            Rectangle {
                anchors { right: parent.right; top: parent.top; bottom: parent.bottom }
                width: 1
                color: root.lineColor
            }

            ColumnLayout {
                anchors.fill: parent
                anchors.rightMargin: 1
                spacing: 0

                // Menu button, wordmark and core, where Roon keeps its
                // hamburger menu and the name of the core you are on.
                RowLayout {
                    Layout.fillWidth: true
                    Layout.margins: 10
                    Layout.bottomMargin: 8
                    spacing: 6

                    ToolButton {
                        id: mainMenuButton
                        text: "\u2630"
                        font.pixelSize: 18
                        ToolTip.visible: hovered
                        ToolTip.text: "Menu"
                        onClicked: mainMenu.open()

                        Menu {
                            id: mainMenu
                            y: mainMenuButton.height

                            MenuItem {
                                text: "Play to this computer\u2026"
                                onTriggered: bridgeWizard.open()
                            }
                            MenuItem {
                                text: "Group zones\u2026"
                                onTriggered: app.requestGroupInfo()
                            }
                            MenuItem {
                                text: "Recently played\u2026"
                                enabled: root.canEditQueue
                                onTriggered: app.requestHistory()
                            }
                            MenuItem {
                                text: "Roon settings"
                                visible: root.rootHas("Settings")
                                height: visible ? implicitHeight : 0
                                // Not remembered as the last section: the
                                // app should never reopen into settings.
                                onTriggered: {
                                    root.activeNav = ""
                                    root.npOpen = false
                                    app.browsePath(JSON.stringify(["Settings"]))
                                }
                            }
                            MenuSeparator {}
                            MenuItem {
                                text: "Experimental features"
                                checkable: true
                                checked: root.experimentalQueue
                                onTriggered: {
                                    if (root.experimentalQueue) {
                                        root.experimentalQueue = false
                                        app.setExperimental(false)
                                    } else {
                                        experimentalDialog.open()
                                    }
                                }
                            }
                        }
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 0

                        Label {
                            text: "Attacca"
                            font.pixelSize: 17
                            font.bold: true
                            font.letterSpacing: 0.5
                        }
                        Label {
                            Layout.fillWidth: true
                            text: app.coreName
                            font.pixelSize: 11
                            color: root.textDim
                            elide: Text.ElideRight
                            visible: text !== ""
                        }
                    }
                }

                ListView {
                    id: nav
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    clip: true
                    model: navModel
                    boundsBehavior: Flickable.StopAtBounds
                    ScrollBar.vertical: ScrollBar {}

                    delegate: ItemDelegate {
                        id: navRow
                        required property bool header
                        required property string title
                        required property string path
                        readonly property bool active: !header && root.activeNav === path

                        width: nav.width
                        height: header ? 40 : 36
                        enabled: !header
                        highlighted: active
                        onClicked: root.openNav(path)

                        // Roon marks the active section with a bar down the
                        // leading edge rather than a filled row.
                        Rectangle {
                            anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
                            width: 3
                            color: root.Material.accent
                            visible: navRow.active
                        }

                        contentItem: Item {
                            // Section heading, small caps like Roon's
                            // "MY LIBRARY".
                            Label {
                                anchors.left: parent.left
                                anchors.bottom: parent.bottom
                                anchors.bottomMargin: 4
                                visible: navRow.header
                                text: navRow.title.toUpperCase()
                                font.pixelSize: 11
                                font.bold: true
                                font.letterSpacing: 1.2
                                color: root.textDim
                            }

                            RowLayout {
                                anchors.fill: parent
                                spacing: 12
                                visible: !navRow.header

                                Image {
                                    source: root.navIcon(navRow.title)
                                    sourceSize.width: 17
                                    sourceSize.height: 17
                                    opacity: navRow.active ? 0.95 : 0.5
                                }
                                Label {
                                    Layout.fillWidth: true
                                    text: navRow.title
                                    font.pixelSize: 13
                                    elide: Text.ElideRight
                                    color: navRow.active ? "#f0f0f5" : "#b9bac4"
                                }
                            }
                        }
                    }
                }

                Item { Layout.preferredHeight: 10 }
            }
        }

        // ──────────────────────────── Main column ──────────────────────────
        Item {
            id: mainArea
            anchors {
                left: sidebar.right
                right: queuePanel.visible ? queuePanel.left : parent.right
                top: parent.top
                bottom: transport.top
            }

            ColumnLayout {
                anchors.fill: parent
                spacing: 0

                // Top bar: history, breadcrumb, search
                Item {
                    Layout.fillWidth: true
                    Layout.preferredHeight: 58

                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 14
                        anchors.rightMargin: 14
                        spacing: 6

                        ToolButton {
                            icon.source: "qrc:/icons/back.svg"
                            icon.width: 20
                            icon.height: 20
                            icon.color: enabled ? "#c9cad4" : root.textOff
                            enabled: root.browseLevel > 0 || root.inSearch
                            ToolTip.visible: hovered && enabled
                            ToolTip.text: "Back"
                            onClicked: (root.inSearch && root.browseLevel === 0)
                                       ? app.browseHome() : app.browseBack()
                        }

                        Label {
                            Layout.fillWidth: true
                            Layout.leftMargin: 6
                            text: root.atRoot || root.inSearch ? root.browseTitle : ""
                            font.pixelSize: 17
                            font.bold: true
                            elide: Text.ElideRight
                        }

                        BusyIndicator {
                            implicitWidth: 24
                            implicitHeight: 24
                            running: app.browseBusy
                            visible: app.browseBusy
                        }

                        TextField {
                            id: searchField
                            Layout.preferredWidth: Math.min(300, mainArea.width * 0.34)
                            leftPadding: 34
                            placeholderText: "Search"
                            onAccepted: app.search(text)

                            Image {
                                anchors.left: parent.left
                                anchors.leftMargin: 8
                                anchors.verticalCenter: parent.verticalCenter
                                source: "qrc:/icons/search.svg"
                                sourceSize.width: 16
                                sourceSize.height: 16
                                opacity: 0.45
                            }
                        }
                    }

                    Rectangle {
                        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
                        height: 1
                        color: root.lineColor
                    }
                }

                // Root prompt — the sidebar carries the sections themselves.
                // Centred by anchors, not layout alignment: the ColumnLayout
                // collapsed to its widest child and stranded this at the left.
                Item {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    visible: root.atRoot

                    ColumnLayout {
                        anchors.centerIn: parent
                        spacing: 10

                        Image {
                            Layout.alignment: Qt.AlignHCenter
                            source: "qrc:/icons/library.svg"
                            sourceSize.width: 44
                            sourceSize.height: 44
                            opacity: 0.13
                        }
                        Label {
                            Layout.alignment: Qt.AlignHCenter
                            text: "Choose a section in the sidebar"
                            font.pixelSize: 15
                            color: root.textDim
                        }
                        Label {
                            Layout.alignment: Qt.AlignHCenter
                            text: "or press Ctrl+F to search your library, TIDAL and Qobuz"
                            font.pixelSize: 12
                            color: root.textOff
                        }
                    }
                }

                // Artwork grid
                Item {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    Layout.leftMargin: 14
                    Layout.rightMargin: 6
                    visible: root.gridMode && !root.atRoot

                    GridView {
                        id: grid
                        anchors.fill: parent
                        clip: true
                        model: root.gridMode ? browseModel : null
                        cellWidth: Math.floor(width / Math.max(2, Math.floor(width / 176)))
                        cellHeight: cellWidth + 46
                        onAtYEndChanged: if (atYEnd) maybeLoadMore()
                        onDraggingChanged: if (dragging) gridAnim.stop()
                        header: Component { Loader { width: grid.width; sourceComponent: pageHeaderBody } }

                        ScrollBar.vertical: ScrollBar {}

                        delegate: Item {
                            width: grid.cellWidth
                            height: grid.cellHeight
                            scale: tileHover.hovered ? 1.03 : 1.0
                            z: tileHover.hovered ? 1 : 0

                            Behavior on scale { NumberAnimation { duration: 120 } }

                            HoverHandler {
                                id: tileHover
                                cursorShape: Qt.PointingHandCursor
                            }

                            ColumnLayout {
                                anchors.fill: parent
                                anchors.margins: 8
                                spacing: 4

                                Rectangle {
                                    Layout.fillWidth: true
                                    Layout.preferredHeight: width
                                    radius: 4
                                    color: "#191920"

                                    Image {
                                        anchors.fill: parent
                                        source: thumb(model.imageKey, 320)
                                        fillMode: Image.PreserveAspectCrop
                                        asynchronous: true
                                    }

                                    // Roon reveals a play affordance on hover
                                    Rectangle {
                                        anchors.fill: parent
                                        color: "#000000"
                                        opacity: tileHover.hovered ? 0.35 : 0
                                        Behavior on opacity { NumberAnimation { duration: 120 } }
                                    }
                                }
                                Label {
                                    Layout.fillWidth: true
                                    text: model.title
                                    font.pixelSize: 13
                                    elide: Text.ElideRight
                                }
                                Label {
                                    Layout.fillWidth: true
                                    text: model.subtitle
                                    font.pixelSize: 11
                                    color: root.textDim
                                    elide: Text.ElideRight
                                    visible: model.subtitle !== ""
                                }
                            }

                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: if (model.itemKey !== "") app.browseInto(model.itemKey)
                            }

                            // Roon's hover play button plays the album
                            // straight away; the rest of the tile opens it.
                            RoundButton {
                                x: (parent.width - width) / 2
                                y: 8 + (parent.width - 16 - height) / 2
                                implicitWidth: 52
                                implicitHeight: 52
                                visible: tileHover.hovered && model.itemKey !== ""
                                         && (model.hint === "list" || model.hint === "action_list")
                                icon.source: "qrc:/icons/play.svg"
                                icon.width: 22
                                icon.height: 22
                                icon.color: "#101014"
                                Material.background: root.Material.accent
                                ToolTip.visible: hovered
                                ToolTip.text: "Play now"
                                onClicked: app.playNow(model.itemKey)
                            }
                        }
                    }

                    NumberAnimation {
                        id: gridAnim
                        target: grid
                        property: "contentY"
                        duration: 160
                        easing.type: Easing.OutCubic
                    }

                    MouseArea {
                        anchors.fill: parent
                        acceptedButtons: Qt.NoButton
                        onWheel: wheel => root.wheelScroll(grid, gridAnim, wheel)
                    }
                }

                // Track / section list
                Item {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    Layout.leftMargin: 8
                    Layout.rightMargin: 6
                    visible: !root.gridMode && !root.atRoot

                    ListView {
                        id: list
                        // Full-bleed rows on a wide monitor strand the chevron
                        // metres from the title; cap the column like Roon does.
                        anchors.top: parent.top
                        anchors.bottom: parent.bottom
                        anchors.horizontalCenter: parent.horizontalCenter
                        width: Math.min(parent.width, 940)
                        clip: true
                        model: root.gridMode ? null : browseModel
                        onAtYEndChanged: if (atYEnd) maybeLoadMore()
                        onDraggingChanged: if (dragging) listAnim.stop()
                        header: Component { Loader { width: list.width; sourceComponent: pageHeaderBody } }

                        ScrollBar.vertical: ScrollBar {}

                        delegate: ItemDelegate {
                            id: row
                            width: list.width
                            onClicked: if (model.itemKey !== "") app.browseInto(model.itemKey)
                            readonly property var parts: root.pageKind === "album"
                                                         ? root.trackParts(model.title) : null
                            readonly property bool playable: model.hint === "action_list"
                                                             || model.hint === "list"

                            contentItem: RowLayout {
                                spacing: 12

                                // Album pages: track number column that
                                // turns into a play button on hover.
                                Item {
                                    implicitWidth: 28
                                    implicitHeight: 36
                                    visible: row.parts !== null

                                    Label {
                                        anchors.centerIn: parent
                                        text: row.parts ? row.parts.number : ""
                                        font.pixelSize: 13
                                        color: root.textDim
                                        visible: !row.hovered
                                    }
                                    ToolButton {
                                        anchors.centerIn: parent
                                        visible: row.hovered && row.playable
                                        icon.source: "qrc:/icons/play.svg"
                                        icon.width: 16
                                        icon.height: 16
                                        icon.color: "#f0f0f5"
                                        ToolTip.visible: hovered
                                        ToolTip.text: "Play now"
                                        onClicked: app.playNow(model.itemKey)
                                    }
                                }

                                Rectangle {
                                    implicitWidth: 40
                                    implicitHeight: 40
                                    radius: 3
                                    color: "#191920"
                                    visible: model.imageKey !== ""

                                    Image {
                                        anchors.fill: parent
                                        source: thumb(model.imageKey, 88)
                                        fillMode: Image.PreserveAspectCrop
                                        asynchronous: true
                                    }
                                }

                                ColumnLayout {
                                    Layout.fillWidth: true
                                    spacing: 0

                                    Label {
                                        Layout.fillWidth: true
                                        text: row.parts ? row.parts.title : model.title
                                        font.pixelSize: 14
                                        elide: Text.ElideRight
                                    }
                                    Label {
                                        Layout.fillWidth: true
                                        text: model.subtitle
                                        font.pixelSize: 12
                                        color: root.textDim
                                        elide: Text.ElideRight
                                        visible: model.subtitle !== ""
                                    }
                                }

                                Label {
                                    text: "›"
                                    color: root.textOff
                                    font.pixelSize: 18
                                    visible: model.hint === "list" || model.hint === "action_list"
                                }
                            }
                        }
                    }

                    NumberAnimation {
                        id: listAnim
                        target: list
                        property: "contentY"
                        duration: 160
                        easing.type: Easing.OutCubic
                    }

                    MouseArea {
                        anchors.fill: parent
                        acceptedButtons: Qt.NoButton
                        onWheel: wheel => root.wheelScroll(list, listAnim, wheel)
                    }
                }
            }
        }

        // ─────────────────────────── Queue panel ───────────────────────────
        Rectangle {
            id: queuePanel
            anchors { right: parent.right; top: parent.top; bottom: transport.top }
            width: 336
            color: root.panelColor
            visible: root.queueOpen

            Rectangle {
                anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
                width: 1
                color: root.lineColor
            }

            ColumnLayout {
                anchors.fill: parent
                anchors.leftMargin: 1
                spacing: 0

                RowLayout {
                    Layout.fillWidth: true
                    Layout.preferredHeight: 58
                    Layout.leftMargin: 16
                    Layout.rightMargin: 8

                    Label {
                        Layout.fillWidth: true
                        text: "Queue"
                        font.pixelSize: 15
                        font.bold: true
                    }
                    Label {
                        text: queueModel.count > 0 ? queueModel.count : ""
                        font.pixelSize: 12
                        color: root.textDim
                    }
                    ToolButton {
                        id: queueMenuButton
                        text: "\u22ef"
                        font.pixelSize: 16
                        ToolTip.visible: hovered
                        ToolTip.text: "Queue options"
                        onClicked: queueOptionsMenu.open()

                        Menu {
                            id: queueOptionsMenu
                            y: queueMenuButton.height

                            MenuItem {
                                text: "Save queue as playlist\u2026"
                                enabled: root.canEditQueue && queueModel.count > 0
                                onTriggered: {
                                    playlistNameField.text = ""
                                    savePlaylistDialog.open()
                                }
                            }
                            MenuItem {
                                text: "Clear upcoming"
                                enabled: root.canEditQueue && queueModel.count > 1
                                onTriggered: app.clearUpcoming()
                            }
                            MenuItem {
                                text: "Recently played\u2026"
                                enabled: root.canEditQueue
                                onTriggered: app.requestHistory()
                            }
                        }
                    }
                    ToolButton {
                        icon.source: "qrc:/icons/forward.svg"
                        icon.width: 18
                        icon.height: 18
                        icon.color: "#c9cad4"
                        ToolTip.visible: hovered
                        ToolTip.text: "Hide queue"
                        onClicked: root.queueOpen = false
                    }
                }

                Rectangle {
                    Layout.fillWidth: true
                    height: 1
                    color: root.lineColor
                }

                Label {
                    Layout.fillWidth: true
                    Layout.margins: 10
                    visible: root.experimentalQueue && app.queueEditState !== "ready"
                    wrapMode: Text.WordWrap
                    font.pixelSize: 11
                    color: root.textDim
                    text: app.queueEditState === "connecting"
                          ? "Connecting for queue editing\u2026"
                          : app.queueEditState === "unavailable"
                            ? "Queue editing is unavailable with this Roon version. "
                              + "Everything else works as usual. (" + app.queueEditNote + ")"
                            : ""
                }

                Item {
                    Layout.fillWidth: true
                    Layout.fillHeight: true

                    ListView {
                        id: queueList
                        anchors.fill: parent
                        anchors.margins: 6
                        clip: true
                        model: queueModel
                        onDraggingChanged: if (dragging) queueAnim.stop()

                        ScrollBar.vertical: ScrollBar {}

                        delegate: ItemDelegate {
                            id: queueDelegate
                            width: queueList.width
                            onClicked: app.playFromHere(model.queueItemId)

                            // Right-click: edit actions (experimental, opt-in).
                            TapHandler {
                                acceptedButtons: Qt.RightButton
                                enabled: root.canEditQueue
                                onTapped: queueItemMenu.popup()
                            }

                            Menu {
                                id: queueItemMenu

                                MenuItem {
                                    text: "Play from here"
                                    onTriggered: app.playFromHere(model.queueItemId)
                                }
                                MenuItem {
                                    text: "Play next"
                                    enabled: index > 1
                                    onTriggered: app.moveQueueItem(model.queueItemId,
                                                                   queueModel.get(0).queueItemId, true)
                                }
                                MenuItem {
                                    text: "Move up"
                                    enabled: index > 1
                                    onTriggered: app.moveQueueItem(model.queueItemId,
                                                                   queueModel.get(index - 1).queueItemId, false)
                                }
                                MenuItem {
                                    text: "Move down"
                                    enabled: index > 0 && index < queueModel.count - 1
                                    onTriggered: app.moveQueueItem(model.queueItemId,
                                                                   queueModel.get(index + 1).queueItemId, true)
                                }
                                MenuSeparator {}
                                MenuItem {
                                    text: "Remove from queue"
                                    enabled: index > 0
                                    onTriggered: app.removeQueueItem(model.queueItemId)
                                }
                            }

                            contentItem: RowLayout {
                                spacing: 10

                                Rectangle {
                                    implicitWidth: 38
                                    implicitHeight: 38
                                    radius: 3
                                    color: "#191920"

                                    Image {
                                        anchors.fill: parent
                                        source: thumb(model.imageKey, 76)
                                        fillMode: Image.PreserveAspectCrop
                                        asynchronous: true
                                        visible: model.imageKey !== ""
                                    }
                                    Rectangle {
                                        anchors.fill: parent
                                        color: "#000000"
                                        opacity: 0.45
                                        visible: index === 0
                                    }
                                    Image {
                                        anchors.centerIn: parent
                                        source: app.playState === "Playing"
                                                ? "qrc:/icons/pause.svg" : "qrc:/icons/play.svg"
                                        sourceSize.width: 16
                                        sourceSize.height: 16
                                        visible: index === 0
                                    }
                                }

                                ColumnLayout {
                                    Layout.fillWidth: true
                                    spacing: 0

                                    Label {
                                        Layout.fillWidth: true
                                        text: model.title
                                        font.pixelSize: 13
                                        elide: Text.ElideRight
                                        color: index === 0 ? root.Material.accent : "#e8e8ee"
                                    }
                                    Label {
                                        Layout.fillWidth: true
                                        text: model.subtitle
                                        font.pixelSize: 11
                                        color: root.textDim
                                        elide: Text.ElideRight
                                        visible: model.subtitle !== ""
                                    }
                                }

                                Label {
                                    text: fmt(model.length)
                                    color: root.textDim
                                    font.pixelSize: 11
                                    visible: model.length > 0
                                }
                            }
                        }
                    }

                    ColumnLayout {
                        anchors.centerIn: parent
                        width: parent.width - 48
                        spacing: 6
                        visible: queueModel.count === 0

                        Label {
                            Layout.alignment: Qt.AlignHCenter
                            text: "Queue is empty"
                            color: root.textDim
                        }
                        Label {
                            Layout.fillWidth: true
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.WordWrap
                            font.pixelSize: 11
                            color: root.textOff
                            text: root.canEditQueue
                                  ? "Add music from the library to fill the queue."
                                  : "Roon's API allows jumping within the queue, "
                                    + "but not adding, removing or reordering."
                        }
                    }

                    NumberAnimation {
                        id: queueAnim
                        target: queueList
                        property: "contentY"
                        duration: 160
                        easing.type: Easing.OutCubic
                    }

                    MouseArea {
                        anchors.fill: parent
                        acceptedButtons: Qt.NoButton
                        onWheel: wheel => root.wheelScroll(queueList, queueAnim, wheel)
                    }
                }
            }
        }

        // ────────────────────────── Transport bar ──────────────────────────
        Rectangle {
            id: transport
            anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
            height: 92
            color: root.panelColor

            Rectangle {
                anchors { left: parent.left; right: parent.right; top: parent.top }
                height: 1
                color: root.lineColor
            }

            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 14
                anchors.rightMargin: 14
                spacing: 16

                // Now playing: art, metadata, expand.
                // The left and right groups both fill and share the remainder
                // equally, which is what keeps the fixed-width transport group
                // optically centred in the window.
                RowLayout {
                    // Equal preferredWidth on both flanking groups is what
                    // makes them share the remainder evenly; left to their own
                    // size hints the right group claims most of it and shoves
                    // the transport controls off centre.
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    Layout.minimumWidth: 210
                    spacing: 12

                    Rectangle {
                        implicitWidth: 62
                        implicitHeight: 62
                        radius: 4
                        color: "#191920"

                        Image {
                            anchors.fill: parent
                            source: app.artUrl
                            fillMode: Image.PreserveAspectCrop
                            asynchronous: true
                            visible: status === Image.Ready
                        }
                        Image {
                            anchors.centerIn: parent
                            source: "qrc:/icons/note.svg"
                            sourceSize.width: 22
                            sourceSize.height: 22
                            opacity: 0.16
                            visible: app.artUrl.toString() === ""
                        }
                        Rectangle {
                            anchors.fill: parent
                            radius: 4
                            color: "#000000"
                            opacity: artHover.hovered ? 0.45 : 0
                            Behavior on opacity { NumberAnimation { duration: 120 } }
                        }
                        Image {
                            anchors.centerIn: parent
                            source: root.npOpen ? "qrc:/icons/chevron_down.svg"
                                                : "qrc:/icons/chevron_up.svg"
                            sourceSize.width: 22
                            sourceSize.height: 22
                            opacity: artHover.hovered ? 0.95 : 0
                            Behavior on opacity { NumberAnimation { duration: 120 } }
                        }
                        HoverHandler {
                            id: artHover
                            cursorShape: Qt.PointingHandCursor
                        }
                        TapHandler { onTapped: root.npOpen = !root.npOpen }
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.maximumWidth: 260
                        spacing: 1

                        Label {
                            Layout.fillWidth: true
                            text: app.title
                            font.pixelSize: 14
                            font.bold: true
                            elide: Text.ElideRight
                        }
                        Label {
                            Layout.fillWidth: true
                            text: app.artist
                            font.pixelSize: 12
                            color: "#b9bac4"
                            elide: Text.ElideRight
                        }
                        Label {
                            Layout.fillWidth: true
                            text: app.album
                            font.pixelSize: 11
                            color: root.textDim
                            elide: Text.ElideRight
                            visible: text !== ""
                        }
                    }
                    ToolButton {
                        visible: root.experimentalQueue && app.favoriteKnown
                        icon.source: app.trackFavorite ? "qrc:/icons/heart.svg"
                                                       : "qrc:/icons/heart_outline.svg"
                        icon.width: 18
                        icon.height: 18
                        icon.color: app.trackFavorite ? root.Material.accent : "#c9cad4"
                        ToolTip.visible: hovered
                        ToolTip.text: app.trackFavorite ? "Remove track from favorites"
                                                        : "Add track to favorites"
                        onClicked: app.toggleTrackFavorite()
                    }
                    Item { Layout.fillWidth: true }
                }

                // Transport + seek.
                // fillWidth must be set false explicitly: a layout nested in
                // another layout defaults to true, which stretches this group
                // and drags the play button off centre.
                ColumnLayout {
                    Layout.fillWidth: false
                    Layout.preferredWidth: 560
                    spacing: 0

                    RowLayout {
                        Layout.alignment: Qt.AlignHCenter
                        spacing: 6

                        ToolButton {
                            icon.source: "qrc:/icons/shuffle.svg"
                            icon.width: 17
                            icon.height: 17
                            icon.color: app.shuffle ? root.Material.accent : "#6a6b75"
                            ToolTip.visible: hovered
                            ToolTip.text: app.shuffle ? "Shuffle on" : "Shuffle off"
                            onClicked: app.toggleShuffle()
                        }

                        ToolButton {
                            icon.source: "qrc:/icons/prev.svg"
                            icon.width: 22
                            icon.height: 22
                            icon.color: enabled ? "#c9cad4" : root.textOff
                            enabled: app.canPrevious
                            onClicked: app.previous()
                        }

                        RoundButton {
                            implicitWidth: 44
                            implicitHeight: 44
                            icon.source: app.playState === "Playing" ? "qrc:/icons/pause.svg"
                                                                     : "qrc:/icons/play.svg"
                            icon.width: 21
                            icon.height: 21
                            icon.color: "#101014"
                            Material.background: root.Material.accent
                            onClicked: app.playPause()
                        }

                        ToolButton {
                            icon.source: "qrc:/icons/next.svg"
                            icon.width: 22
                            icon.height: 22
                            icon.color: enabled ? "#c9cad4" : root.textOff
                            enabled: app.canNext
                            onClicked: app.next()
                        }

                        ToolButton {
                            icon.source: app.loopMode === "loop_one"
                                         ? "qrc:/icons/repeat_one.svg" : "qrc:/icons/repeat.svg"
                            icon.width: 17
                            icon.height: 17
                            icon.color: app.loopMode !== "disabled" ? root.Material.accent : "#6a6b75"
                            ToolTip.visible: hovered
                            ToolTip.text: app.loopMode === "loop" ? "Repeat queue"
                                        : app.loopMode === "loop_one" ? "Repeat track" : "Repeat off"
                            onClicked: app.cycleLoop()
                        }

                        ToolButton {
                            icon.source: "qrc:/icons/radio.svg"
                            icon.width: 17
                            icon.height: 17
                            icon.color: app.autoRadio ? root.Material.accent : "#6a6b75"
                            ToolTip.visible: hovered
                            ToolTip.text: app.autoRadio ? "Roon Radio on \u2014 keeps playing after the queue"
                                                        : "Roon Radio off"
                            onClicked: app.toggleRadio()
                        }
                    }

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        Label {
                            text: fmt(seek.pressed ? seek.value : app.seekPosition)
                            font.pixelSize: 11
                            color: root.textDim
                        }

                        Slider {
                            id: seek
                            Layout.fillWidth: true
                            from: 0
                            to: Math.max(1, app.trackLength)
                            enabled: app.trackLength > 0
                            onPressedChanged: if (!pressed) app.seekTo(value)

                            Binding on value {
                                when: !seek.pressed
                                value: app.seekPosition
                            }
                        }

                        Label {
                            text: fmt(app.trackLength)
                            font.pixelSize: 11
                            color: root.textDim
                        }
                    }
                }

                // Volume, queue toggle, zone
                RowLayout {
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    Layout.minimumWidth: 340
                    spacing: 4

                    Item { Layout.fillWidth: true }

                    Image {
                        source: "qrc:/icons/volume.svg"
                        sourceSize.width: 17
                        sourceSize.height: 17
                        opacity: app.hasVolume ? 0.55 : 0.2
                        visible: app.hasVolume
                    }
                    Slider {
                        id: volume
                        Layout.preferredWidth: 96
                        from: app.volumeMin
                        to: app.volumeMax
                        visible: app.hasVolume
                        onMoved: app.changeVolume(value)

                        Binding on value {
                            when: !volume.pressed
                            value: app.volume
                        }
                    }

                    ToolButton {
                        icon.source: "qrc:/icons/queue.svg"
                        icon.width: 19
                        icon.height: 19
                        icon.color: root.queueOpen ? root.Material.accent : "#c9cad4"
                        ToolTip.visible: hovered
                        ToolTip.text: root.queueOpen ? "Hide queue (Ctrl+Q)" : "Show queue (Ctrl+Q)"
                        onClicked: root.queueOpen = !root.queueOpen
                    }

                    // Zone picker, in Roon's bottom-right corner position
                    ItemDelegate {
                        id: zoneButton
                        implicitHeight: 44
                        // Size from the delegate's own padding, not a guess,
                        // or the zone name elides to "DX3 P…".
                        implicitWidth: Math.min(260, zoneRow.implicitWidth
                                                + leftPadding + rightPadding)
                        onClicked: zoneMenu.open()

                        contentItem: RowLayout {
                            id: zoneRow
                            spacing: 8

                            Image {
                                source: "qrc:/icons/speaker.svg"
                                sourceSize.width: 17
                                sourceSize.height: 17
                                opacity: 0.65
                            }
                            Label {
                                Layout.maximumWidth: 200
                                text: app.zoneIndex >= 0 && app.zoneIndex < app.zoneList.length
                                      ? app.zoneList[app.zoneIndex] : "No zone"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        // Roon's zone picker: every zone with what it is
                        // playing, the volume of the selected one, and
                        // grouping, in one panel above the button.
                        Popup {
                            id: zoneMenu
                            readonly property var zones: JSON.parse(app.zoneDetails)
                            width: 340
                            x: zoneButton.width - width
                            y: -height - 6
                            padding: 8

                            ColumnLayout {
                                width: parent.width
                                spacing: 2

                                Label {
                                    Layout.margins: 8
                                    text: "ZONES"
                                    font.pixelSize: 11
                                    font.bold: true
                                    font.letterSpacing: 1.2
                                    color: root.textDim
                                }

                                Repeater {
                                    model: zoneMenu.zones

                                    ItemDelegate {
                                        id: zoneRowItem
                                        required property int index
                                        required property var modelData
                                        readonly property bool current: index === app.zoneIndex
                                        Layout.fillWidth: true
                                        highlighted: current
                                        onClicked: {
                                            app.selectZone(index)
                                            zoneMenu.close()
                                        }

                                        contentItem: RowLayout {
                                            spacing: 12

                                            Image {
                                                source: "qrc:/icons/speaker.svg"
                                                sourceSize.width: 18
                                                sourceSize.height: 18
                                                opacity: zoneRowItem.current ? 0.95 : 0.5
                                            }
                                            ColumnLayout {
                                                Layout.fillWidth: true
                                                spacing: 0
                                                Label {
                                                    Layout.fillWidth: true
                                                    text: zoneRowItem.modelData.name
                                                    font.pixelSize: 14
                                                    font.bold: zoneRowItem.current
                                                    color: zoneRowItem.current ? root.Material.accent : "#e8e8ee"
                                                    elide: Text.ElideRight
                                                }
                                                Label {
                                                    Layout.fillWidth: true
                                                    text: zoneRowItem.modelData.nowPlaying !== ""
                                                          ? zoneRowItem.modelData.nowPlaying : "Nothing playing"
                                                    font.pixelSize: 11
                                                    color: root.textDim
                                                    elide: Text.ElideRight
                                                }
                                            }
                                            Image {
                                                source: zoneRowItem.modelData.state === "Playing"
                                                        ? "qrc:/icons/play.svg" : "qrc:/icons/pause.svg"
                                                sourceSize.width: 12
                                                sourceSize.height: 12
                                                opacity: 0.5
                                                visible: zoneRowItem.modelData.state === "Playing"
                                                         || zoneRowItem.modelData.state === "Paused"
                                            }
                                        }
                                    }
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    Layout.margins: 8
                                    visible: app.hasVolume
                                    spacing: 8
                                    Image {
                                        source: "qrc:/icons/volume.svg"
                                        sourceSize.width: 16
                                        sourceSize.height: 16
                                        opacity: 0.6
                                    }
                                    Slider {
                                        id: zoneVolume
                                        Layout.fillWidth: true
                                        from: app.volumeMin
                                        to: app.volumeMax
                                        onMoved: app.changeVolume(value)
                                        Binding on value {
                                            when: !zoneVolume.pressed
                                            value: app.volume
                                        }
                                    }
                                    Label {
                                        text: Math.round(app.volume)
                                        font.pixelSize: 12
                                        color: root.textDim
                                        Layout.preferredWidth: 28
                                    }
                                }

                                MenuSeparator { Layout.fillWidth: true }

                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 4
                                    Button {
                                        flat: true
                                        text: "Group zones\u2026"
                                        icon.source: "qrc:/icons/link.svg"
                                        icon.color: "#c9cad4"
                                        onClicked: {
                                            zoneMenu.close()
                                            app.requestGroupInfo()
                                        }
                                    }
                                    Item { Layout.fillWidth: true }
                                    Button {
                                        flat: true
                                        text: "This computer\u2026"
                                        ToolTip.visible: hovered
                                        ToolTip.text: "Play to this computer"
                                        onClicked: {
                                            zoneMenu.close()
                                            bridgeWizard.open()
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // ══════════════════ Full-screen now playing (from the bar) ═════════════
    // Like Roon, the transport bar stays visible underneath; Now Playing
    // only takes over the area above it.
    Rectangle {
        id: npView
        anchors.fill: parent
        anchors.bottomMargin: app.connectionState === "connected" ? transport.height : 0
        color: "#0f0f13"
        visible: opacity > 0
        opacity: root.npOpen ? 1 : 0

        Behavior on opacity { NumberAnimation { duration: 160 } }

        Image {
            id: npBackdropSource
            anchors.fill: parent
            source: app.artUrl
            fillMode: Image.PreserveAspectCrop
            asynchronous: true
            visible: false
        }
        MultiEffect {
            anchors.fill: parent
            source: npBackdropSource
            blurEnabled: true
            blur: 1.0
            blurMax: 64
            opacity: 0.30
        }
        Rectangle {
            anchors.fill: parent
            color: "#0f0f13"
            opacity: 0.45
        }

        ColumnLayout {
            anchors.fill: parent
            spacing: 12

            RowLayout {
                Layout.fillWidth: true
                Layout.margins: 12
                Layout.bottomMargin: 0

                ToolButton {
                    icon.source: "qrc:/icons/chevron_down.svg"
                    icon.width: 22
                    icon.height: 22
                    icon.color: "#c9cad4"
                    ToolTip.visible: hovered
                    ToolTip.text: "Back to library (Esc)"
                    onClicked: root.npOpen = false
                }
                Item { Layout.fillWidth: true }
                Label {
                    text: app.zoneIndex >= 0 && app.zoneIndex < app.zoneList.length
                          ? app.zoneList[app.zoneIndex] : ""
                    font.pixelSize: 12
                    color: root.textDim
                }
            }

            // Roon's Now Playing: cover on the left, big type on the right;
            // stacked on narrow windows.
            GridLayout {
                id: npBody
                readonly property bool wide: npView.width >= 900
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.leftMargin: 40
                Layout.rightMargin: 40
                Layout.bottomMargin: 32
                columns: wide ? 2 : 1
                columnSpacing: 48
                rowSpacing: 16

            Item {
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.preferredWidth: npBody.wide ? npBody.width * 0.45 : -1

                Rectangle {
                    id: npArt
                    anchors.centerIn: parent
                    width: Math.min(parent.width, parent.height)
                    height: width
                    radius: 8
                    color: "#191920"
                    border.color: "#26262e"

                    Image {
                        anchors.fill: parent
                        anchors.margins: 1
                        source: app.artUrl
                        fillMode: Image.PreserveAspectFit
                        asynchronous: true
                        visible: status === Image.Ready
                    }
                    Image {
                        anchors.centerIn: parent
                        source: "qrc:/icons/note.svg"
                        sourceSize.width: npArt.width / 4
                        sourceSize.height: npArt.width / 4
                        opacity: 0.12
                        visible: app.artUrl.toString() === ""
                    }
                }
            }

            ColumnLayout {
                Layout.fillWidth: true
                Layout.preferredWidth: npBody.wide ? npBody.width * 0.55 : -1
                Layout.alignment: npBody.wide ? Qt.AlignVCenter : Qt.AlignTop
                spacing: 6

                Label {
                    Layout.fillWidth: true
                    text: app.title
                    font.pixelSize: npBody.wide ? 38 : 24
                    font.bold: true
                    wrapMode: Text.WordWrap
                    maximumLineCount: 3
                    elide: Text.ElideRight
                    horizontalAlignment: npBody.wide ? Text.AlignLeft : Text.AlignHCenter
                }
                Label {
                    Layout.fillWidth: true
                    text: app.artist
                    font.pixelSize: npBody.wide ? 20 : 15
                    color: "#c9cad4"
                    elide: Text.ElideRight
                    horizontalAlignment: npBody.wide ? Text.AlignLeft : Text.AlignHCenter
                }
                Label {
                    Layout.fillWidth: true
                    text: app.album
                    font.pixelSize: npBody.wide ? 16 : 13
                    color: root.textDim
                    elide: Text.ElideRight
                    horizontalAlignment: npBody.wide ? Text.AlignLeft : Text.AlignHCenter
                }
                Label {
                    Layout.fillWidth: true
                    Layout.topMargin: 4
                    text: app.zoneIndex >= 0 && app.zoneIndex < app.zoneList.length
                          ? "Playing on " + app.zoneList[app.zoneIndex] : ""
                    font.pixelSize: 12
                    color: root.textOff
                    horizontalAlignment: npBody.wide ? Text.AlignLeft : Text.AlignHCenter
                }
                // Wraps on narrow widths instead of pushing buttons off-screen.
                Flow {
                    Layout.fillWidth: true
                    Layout.alignment: npBody.wide ? Qt.AlignLeft : Qt.AlignHCenter
                    Layout.topMargin: 10
                    visible: root.experimentalQueue && app.favoriteKnown
                    spacing: 8

                    Button {
                        flat: true
                        text: "Track"
                        icon.source: app.trackFavorite ? "qrc:/icons/heart.svg"
                                                       : "qrc:/icons/heart_outline.svg"
                        icon.color: app.trackFavorite ? root.Material.accent : "#c9cad4"
                        onClicked: app.toggleTrackFavorite()
                    }
                    Button {
                        id: addToPlaylistButton
                        flat: true
                        text: "Add to playlist"
                        icon.source: "qrc:/icons/playlist.svg"
                        icon.color: "#c9cad4"
                        onClicked: app.requestPlaylists()

                        Menu {
                            id: playlistMenu
                            y: addToPlaylistButton.height

                            Repeater {
                                model: playlistModel
                                delegate: MenuItem {
                                    text: model.name
                                    onTriggered: app.addPlayingToPlaylist(model.id)
                                }
                            }
                        }
                    }
                    Button {
                        id: tagButton
                        flat: true
                        text: "Tag"
                        icon.source: "qrc:/icons/tag.svg"
                        icon.color: "#c9cad4"
                        onClicked: app.requestTags()

                        Menu {
                            id: tagMenu
                            y: tagButton.height

                            MenuItem {
                                text: "Tag this track with:"
                                enabled: false
                            }
                            Repeater {
                                model: tagModel
                                delegate: MenuItem {
                                    text: model.name
                                    onTriggered: app.tagPlaying(model.id, false)
                                }
                            }
                            MenuSeparator { visible: app.hasAlbum }
                            MenuItem {
                                text: "Tag this album with:"
                                enabled: false
                                visible: app.hasAlbum
                                height: visible ? implicitHeight : 0
                            }
                            Repeater {
                                model: app.hasAlbum ? tagModel : null
                                delegate: MenuItem {
                                    text: model.name
                                    onTriggered: app.tagPlaying(model.id, true)
                                }
                            }
                        }
                    }
                    Button {
                        id: signalPathButton
                        flat: true
                        text: "Signal path"
                        icon.source: "qrc:/icons/speaker.svg"
                        icon.color: "#c9cad4"
                        onClicked: app.requestSignalPath()

                        Popup {
                            id: signalPathPopup
                            property string overall: ""
                            y: signalPathButton.height
                            width: 360
                            padding: 14

                            ColumnLayout {
                                width: parent.width
                                spacing: 8
                                Label {
                                    text: signalPathPopup.overall === ""
                                          ? "No signal path (nothing playing)"
                                          : "Signal path: " + signalPathPopup.overall
                                    font.bold: true
                                    color: "#e6e7ee"
                                }
                                Repeater {
                                    model: signalPathModel
                                    delegate: RowLayout {
                                        Layout.fillWidth: true
                                        spacing: 8
                                        Rectangle {
                                            width: 10; height: 10; radius: 5
                                            color: root.qualityColor(model.quality)
                                        }
                                        Label {
                                            Layout.fillWidth: true
                                            text: model.text
                                            wrapMode: Text.WordWrap
                                            color: "#c9cad4"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Button {
                        flat: true
                        text: "Radio"
                        icon.source: "qrc:/icons/radio.svg"
                        icon.color: "#c9cad4"
                        ToolTip.visible: hovered
                        ToolTip.text: "Start Roon Radio from this track"
                        onClicked: startRadioDialog.open()
                    }
                    ToolButton {
                        id: albumMoreButton
                        text: "\u22ef"
                        visible: app.hasAlbum
                        ToolTip.visible: hovered
                        ToolTip.text: "Album options"
                        onClicked: albumMoreMenu.open()

                        Menu {
                            id: albumMoreMenu
                            y: albumMoreButton.height
                            MenuItem {
                                text: "Rename album\u2026"
                                onTriggered: {
                                    albumTitleField.text = app.album
                                    renameAlbumDialog.open()
                                }
                            }
                            MenuItem {
                                text: "Restore original title"
                                onTriggered: app.resetAlbumTitle()
                            }
                        }
                    }
                    Button {
                        flat: true
                        text: "Album"
                        visible: app.hasAlbum
                        icon.source: app.albumFavorite ? "qrc:/icons/heart.svg"
                                                       : "qrc:/icons/heart_outline.svg"
                        icon.color: app.albumFavorite ? root.Material.accent : "#c9cad4"
                        onClicked: app.toggleAlbumFavorite()
                    }
                }
            }
            }
        }
    }

    // ═══════════════════════════ Group zones dialog ════════════════════════
    Dialog {
        id: savePlaylistDialog
        modal: true
        title: "Save queue as playlist"
        anchors.centerIn: parent
        width: Math.min(420, root.width - 48)
        standardButtons: Dialog.Save | Dialog.Cancel
        onAccepted: app.saveQueueAsPlaylist(playlistNameField.text)

        TextField {
            id: playlistNameField
            width: parent.width
            placeholderText: "Playlist name"
            onAccepted: savePlaylistDialog.accept()
        }
    }

    Dialog {
        id: renameAlbumDialog
        modal: true
        title: "Rename album"
        anchors.centerIn: parent
        width: Math.min(420, root.width - 48)
        standardButtons: Dialog.Save | Dialog.Cancel
        onAccepted: app.renameAlbum(albumTitleField.text)

        ColumnLayout {
            width: parent.width
            spacing: 8
            TextField {
                id: albumTitleField
                Layout.fillWidth: true
                placeholderText: "Album title"
                onAccepted: renameAlbumDialog.accept()
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                font.pixelSize: 12
                color: root.textDim
                text: "Changes the title in your Roon library. \"Restore original title\" "
                      + "in the same menu undoes it."
            }
        }
    }

    Dialog {
        id: historyDialog
        modal: true
        title: "Recently played"
        anchors.centerIn: parent
        width: Math.min(520, root.width - 48)
        height: Math.min(560, root.height - 48)
        standardButtons: Dialog.Close

        ListView {
            anchors.fill: parent
            clip: true
            model: historyModel
            ScrollBar.vertical: ScrollBar {}
            delegate: RowLayout {
                width: ListView.view.width
                height: 48
                spacing: 10
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 2
                    Label {
                        Layout.fillWidth: true
                        text: model.title
                        elide: Text.ElideRight
                        color: "#e6e7ee"
                    }
                    Label {
                        Layout.fillWidth: true
                        text: model.detail + (model.fromRadio ? "  \u00b7 Roon Radio" : "")
                        elide: Text.ElideRight
                        font.pixelSize: 12
                        color: root.textDim
                    }
                }
                Label {
                    text: model.when
                    font.pixelSize: 12
                    color: root.textDim
                }
            }
            Label {
                anchors.centerIn: parent
                visible: historyModel.count === 0
                text: "No plays yet"
                color: root.textDim
            }
        }
    }

    Dialog {
        id: startRadioDialog
        modal: true
        title: "Start Roon Radio"
        anchors.centerIn: parent
        width: Math.min(420, root.width - 48)
        standardButtons: Dialog.Ok | Dialog.Cancel
        onAccepted: app.startRadioFromTrack()

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            text: "Start Roon Radio based on \u201c" + app.title + "\u201d? "
                  + "This replaces the current queue of this zone."
        }
    }

    Dialog {
        id: experimentalDialog
        modal: true
        title: "Experimental features"
        anchors.centerIn: parent
        width: Math.min(460, root.width - 48)
        standardButtons: Dialog.Ok | Dialog.Cancel

        onAccepted: {
            root.experimentalQueue = true
            app.setExperimental(true)
        }

        Label {
            width: parent.width
            wrapMode: Text.WordWrap
            text: "Roon's official extension API cannot edit the queue or set favorites. "
                  + "This option uses Roon's internal desktop protocol instead.\n\n"
                  + "That protocol is undocumented and not supported by Roon Labs. "
                  + "A Roon update can break it at any time; Attacca then turns queue "
                  + "editing off by itself and everything else keeps working.\n\n"
                  + "When on: right-click a queue item to move or remove it, "
                  + "use the heart next to the playing track, save the queue "
                  + "or the playing track to playlists, tag it, start "
                  + "Roon Radio from it, and see its signal path. "
                  + "\"Recently played\" in this menu shows your play history."
        }
    }

    Dialog {
        id: groupDialog
        modal: true
        title: "Group zones"
        anchors.centerIn: parent
        // Grow with the list, but never past the window. contentHeight comes
        // from the layout's implicit height, so header, footer and footnote
        // are accounted for by Dialog itself.
        width: Math.min(460, root.width - 48)
        contentHeight: Math.min(groupLayout.implicitHeight, root.height - 200)
        standardButtons: Dialog.Apply | Dialog.Cancel

        onApplied: {
            const ids = []
            for (let i = 0; i < groupModel.count; i++)
                if (groupModel.get(i).checked)
                    ids.push(groupModel.get(i).outputId)
            if (ids.length > 0)
                app.applyGrouping(JSON.stringify(ids))
            close()
        }

        ColumnLayout {
            id: groupLayout
            anchors.fill: parent
            spacing: 8

            ListView {
                id: groupList
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.preferredHeight: contentHeight
                clip: true
                model: groupModel
                boundsBehavior: Flickable.StopAtBounds

                ScrollBar.vertical: ScrollBar {
                    policy: groupList.contentHeight > groupList.height
                            ? ScrollBar.AlwaysOn : ScrollBar.AsNeeded
                }

                delegate: CheckDelegate {
                    id: groupDelegate
                    width: groupList.width - (groupList.ScrollBar.vertical.visible
                                              ? groupList.ScrollBar.vertical.width : 0)
                    checked: model.checked
                    enabled: model.canGroup
                    onToggled: groupModel.setProperty(index, "checked", checked)

                    contentItem: ColumnLayout {
                        spacing: 0

                        Label {
                            Layout.fillWidth: true
                            text: model.name
                            elide: Text.ElideRight
                            color: groupDelegate.enabled ? "#e8e8ee" : "#5a5b65"
                        }
                        Label {
                            Layout.fillWidth: true
                            text: model.zoneName
                            font.pixelSize: 11
                            color: root.textDim
                            elide: Text.ElideRight
                            visible: model.zoneName !== model.name
                        }
                    }
                }
            }

            Label {
                Layout.fillWidth: true
                visible: {
                    for (let i = 0; i < groupModel.count; i++)
                        if (!groupModel.get(i).canGroup)
                            return true
                    return false
                }
                wrapMode: Text.WordWrap
                font.pixelSize: 12
                color: root.textDim
                text: "Greyed-out outputs use a different audio protocol — "
                      + "Roon can only group matching outputs (e.g. RAAT with RAAT)."
            }
        }
    }

    BridgeWizard { id: bridgeWizard }

    // ═══════════════════════ Action popup (Play Now, …) ════════════════════
    // Roon's browse API hands out actions as one more list level; Roon's own
    // app shows them as a menu where you clicked, and so do we. Exactly one
    // of runAction/dismissActions answers each popup, from onClosed, so the
    // worker always gets back to the list on screen.
    Menu {
        id: actionMenu
        property string heading: ""
        property string chosen: ""

        onClosed: {
            const key = chosen
            chosen = ""
            if (key !== "")
                app.runAction(key)
            else
                app.dismissActions()
        }

        MenuItem {
            text: actionMenu.heading
            enabled: false
            visible: actionMenu.heading !== ""
            height: visible ? implicitHeight : 0
        }
        MenuSeparator {
            visible: actionMenu.heading !== ""
            height: visible ? implicitHeight : 0
        }
        Repeater {
            model: actionModel

            MenuItem {
                required property string title
                required property string itemKey
                text: title
                onTriggered: actionMenu.chosen = itemKey
            }
        }
    }

    // ═════════════════════════ Connection overlay ══════════════════════════
    ColumnLayout {
        anchors.centerIn: parent
        spacing: 18
        visible: app.connectionState !== "connected"

        BusyIndicator {
            Layout.alignment: Qt.AlignHCenter
            running: visible
        }
        Label {
            Layout.alignment: Qt.AlignHCenter
            horizontalAlignment: Text.AlignHCenter
            color: "#b9bac4"
            text: app.connectionState === "pairing"
                  ? "Waiting for approval —\nenable “Attacca” in Roon Settings → Extensions"
                  : "Looking for your Roon Core… (" + app.connectionState + ")"
        }
    }

    // ═══════════════════════════════ Toast ═════════════════════════════════
    Rectangle {
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: 112
        radius: 8
        color: "#2a2a33"
        opacity: toastTimer.running ? 0.95 : 0
        visible: opacity > 0
        width: toastLabel.implicitWidth + 32
        height: toastLabel.implicitHeight + 20

        Behavior on opacity { NumberAnimation { duration: 200 } }

        Label {
            id: toastLabel
            anchors.centerIn: parent
            color: "#e8e8ee"
        }

        Timer {
            id: toastTimer
            interval: 2500
        }
    }
}
