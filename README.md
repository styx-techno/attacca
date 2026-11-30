# Attacca

**A native Roon client for Linux.** Roon ships desktop clients for Windows and macOS, but Linux users only get the headless Roon Server and Roon Bridge — the community has been asking for a GUI [since 2017](https://community.roonlabs.com/t/linux-roon-control-gui-please-not-on-roadmap-you-may-try-to-use-wine/23081). Attacca aims to be the daily-driver client Linux never got: browse your library and TIDAL/Qobuz, control every zone, and play to the machine it runs on.

*Attacca* (It., music): proceed to the next movement without pause.

![Attacca browsing an album library](packaging/screenshots/albums.png)

> **Status: working alpha.** Qt 6/QML desktop app with Now Playing, full
> browse/search (library, TIDAL, Qobuz), live queue with click-to-jump, zone
> grouping, shuffle/repeat/Roon Radio, keyboard shortcuts, an MPRIS2 bridge
> (media keys / desktop widgets), and a guided Roon Bridge setup for playing
> to the computer it runs on. Daily-driven against Roon 2.70 on KDE/Wayland.
> Expect rough edges.

## Architecture

```mermaid
flowchart LR
    UI["attacca-ui<br/>Qt 6 / QML"] --> CORE["attacca-core<br/>session + state models"]
    CLI["attacca-cli<br/>debug tool"] --> CORE
    CORE -- "SOOD (UDP 9003) + MOO over WebSocket<br/>official extension API, via roon-api crate" --> ROON[(Roon Core)]
    UI -. "opt-in, experimental<br/>internal protocol (TCP 9332)" .-> BROKER["attacca-broker"]
    BROKER -.-> ROON
    ROON -- RAAT --> BRIDGE["Roon Bridge<br/>local audio endpoint"]
```

- **Control plane**: Roon's official, Apache-2.0-licensed extension API (the protocol behind [node-roon-api](https://github.com/RoonLabs/node-roon-api)), via the [`roon-api`](https://crates.io/crates/roon-api) Rust SDK. The Core is discovered via SOOD multicast; its SOOD response advertises the MOO/WebSocket port (`http_port`).
- **Audio plane**: a locally running [Roon Bridge](https://help.roonlabs.com/portal/kb/articles/linux-install) makes this machine a first-class RAAT zone. Attacca's guided setup downloads Bridge from Roon's servers on request (Roon's terms do not permit bundling it) and runs it as a per-user service.
- **UI**: Qt 6 / QML — GPU scene graph, virtualized grids for large artwork libraries, first-class Wayland fractional scaling.

## What it can and cannot become

Built on the official API (see [research.md](research.md) for the fully sourced analysis):

| Works | Out of reach (API ceiling) |
|---|---|
| Transport, zones, grouping, volume | Queue editing (only "play from here") |
| Live queue + now-playing display | Playlist creation/editing |
| Library, TIDAL & Qobuz browsing, search | DSP configuration, signal path |
| Artwork, internet radio | Daily Mixes / Home recommendations, metadata editing |

Attacca is honest about being a very capable client, not a 1:1 clone of the native app.

### Experimental: beyond the official API

Some of what the official API cannot do is reachable through Roon's
*internal* desktop protocol (`Sooloos.Broker.Remoting`, TCP 9332), which was
publicly reverse-engineered in 2026 by
[roon-api-reverse-engineering](https://github.com/arthursoares/roon-api-reverse-engineering)
(MIT). `crates/attacca-broker` is a Rust port of its wire format. Roon's CTO
[said](https://community.roonlabs.com/t/reverse-engineering-the-roon-desktop-clients-local-protocol-typescript-client-docs/321731)
Roon does not mind interoperability tinkering, but that the protocol is
internal, changes often and is not hardened against misbehaving clients.
Attacca therefore treats it strictly as an add-on:

- **Off by default.** Enable it per machine in the queue panel's ⋯ menu
  ("Edit queue (experimental)").
- **Fail-closed.** Attacca checks that the Core looks as expected before
  offering anything. If a Roon update changes the protocol, the edit actions
  disappear with a note, and everything built on the official API keeps working.
- **Write-only.** What you see still comes from the official API; the internal
  protocol only performs the edit.
- **Light on the Core.** One short-lived connection, opened on demand and
  closed after 90 s without edits.

Currently available: **queue editing** — right-click a queue item to play it
next, move it up or down, or remove it; "Clear upcoming" in the ⋯ menu.
Tested against Roon 2.75 (build 1727).

## Requirements

- A **Roon Core** on your network and an active Roon subscription.
- **Qt 6** (`qt6-base`, `qt6-declarative`, `qt6-svg`) and a **Rust** toolchain.
- For playback *on this machine*: a running [Roon Bridge](https://help.roonlabs.com/portal/kb/articles/linux-install).
  Attacca controls any zone without it — Bridge is only what makes this
  computer itself an endpoint. The app sets it up for you: zone menu →
  *Play to this computer…* (native installs only; the Flatpak sandbox
  cannot install a host service).
  Since Roon Bridge moved to .NET 10 (build 1683, August 2026) it needs
  **libicu** (e.g. `icu` on Arch, `libicu76`/`libicu74` on Debian/Ubuntu),
  **OpenSSL 1.1.1+** and **glibc 2.27+** — on 32-bit ARM its installer
  check demands **glibc 2.34+**. The setup runs Roon's own requirement check
  first and names the missing library if one is absent.

The package installs two binaries: **`attacca`** is the desktop app;
**`attacca-cli`** is a diagnostic tool you will probably never need.

## Install

**Arch and derivatives.** The PKGBUILD is self-contained — it clones this
repository itself, so you do not need the source to build it:

```sh
curl -O https://raw.githubusercontent.com/styx-techno/attacca/main/packaging/aur/PKGBUILD
makepkg -si
```

> Not on the AUR yet: new AUR account registration is currently closed
> following the 2025 malware incidents. The PKGBUILD above is the same one
> that will be submitted once registration reopens.

**From source, any distro** (user scope):

```sh
cargo build --release -p attacca-ui -p attacca-cli
install -Dm755 target/release/attacca ~/.local/bin/attacca
install -Dm755 target/release/attacca-cli ~/.local/bin/attacca-cli
install -Dm644 packaging/attacca.desktop ~/.local/share/applications/attacca.desktop
install -Dm644 packaging/attacca.svg ~/.local/share/icons/hicolor/scalable/apps/attacca.svg
```

**Flatpak.** Builds and runs against the KDE 6.11 runtime; not on Flathub yet.

```sh
flatpak install --user flathub org.flatpak.Builder \
    org.kde.Sdk//6.11 org.kde.Platform//6.11 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08
cd packaging/flatpak
flatpak run org.flatpak.Builder --user --install --force-clean \
    build-dir org.attacca.Attacca.yml
```

> The Flatpak is a separate Roon extension authorization from a host install —
> its config lives in `~/.var/app/org.attacca.Attacca/` — so it needs its own
> approval in Roon's Settings → Extensions. Run one or the other, not both:
> they share the extension identity `org.attacca.client`, and the Core resets
> connections when the same identity connects twice.

## First run

Launch `attacca`, then approve **Attacca** in Roon's
**Settings → Extensions**. The Core is found automatically over SOOD multicast.
Pairing tokens are stored in `~/.config/attacca/tokens.json`.

> If registration seems to hang, it is almost always waiting for that approval.
> Note that adding a newly required service to an existing install invalidates
> the previous grant, so you may need to re-enable the extension after upgrades.

To play *to this computer*, open the zone menu (bottom right) →
**Play to this computer…**. Attacca downloads Roon Bridge from Roon's servers
and runs it as a service for your user — no root needed. Devices are then
enabled in Roon **Settings → Audio** (from Roon on your phone or another
computer — that screen is beyond the extension API's reach). Each enabled
device can run **exclusive** (bit-perfect, Roon's recommendation) or
**desktop mix** (through PipeWire, sharing the output with other apps;
needs `pipewire-alsa`).

Shortcuts: `Space` play/pause · `Ctrl+←/→` previous/next · `Ctrl+F` search · `Esc` back.

## Diagnostic CLI

`attacca-cli` pairs as its own extension (`org.attacca.cli`), so it never fights
the running app over the Core connection:

```sh
attacca-cli --help              # full usage
attacca-cli discover            # list Cores on the LAN, with host/port/version
attacca-cli                     # pair + watch zone events
attacca-cli toggle kitchen      # play/pause a zone by name substring
```

The `x-…` commands (`x-zones`, `x-queue`, `x-move`, `x-remove`, `x-clear`)
use the experimental internal protocol and need no pairing; `queue ZONE`
prints the same queue via the official API for comparison.

Useful when the app cannot find your Core: `discover` shows whether SOOD
replies are arriving at all, which is the usual failure when a Roon Bridge on
the same machine is holding the discovery port.

## Development

`vendor/roon-api` is a patched copy of the upstream crate — it adds the queue
subscription calls (`subscribe_queue`, `play_from_here`) that upstream does not
implement yet. See [`vendor/roon-api/VENDORED.md`](vendor/roon-api/VENDORED.md);
the plan is to upstream it and drop the patch.

For QML language-server support in your editor, create an untracked
`crates/attacca-ui/.qmlls.ini` pointing at your own checkout — the path must be
absolute, which is why it is not committed:

```ini
[General]
buildDir="/absolute/path/to/attacca/target/cxxqt/qml_modules"
no-cmake-calls=true
```

## Roadmap

1. ✅ Protocol spike: discover, pair, subscribe, control
2. ✅ Now Playing + zone picker + volume (QML)
3. ✅ Browse: artwork grid, search, play actions (TIDAL/Qobuz included)
4. ✅ Queue view, keyboard shortcuts, MPRIS2 bridge, icons/backdrop polish
5. ✅ Zone grouping UI, shuffle/repeat/Roon Radio, single-instance handling
6. ✅ Packaging: PKGBUILD and Flatpak manifest both build and run
7. ✅ Guided Roon Bridge setup — per-user install of Roon's current Bridge
   (validated against the .NET 10 build 1683), with per-device exclusive vs.
   PipeWire desktop-mix modes
8. Flathub and AUR publication, forum announcement
9. Upstream the queue protocol support —
   [roon-rs#13](https://github.com/shin1ohno/roon-rs/pull/13) is open; the
   vendored copy in `vendor/` goes away once it lands in a release

## Legal

Attacca is an independent community project, not affiliated with, endorsed by, or supported by Roon Labs LLC or Harman International. "Roon" is a trademark of Roon Labs LLC. By default Attacca uses only Roon's publicly published extension API; the opt-in experimental features use Roon's internal protocol for interoperability, as described above. Attacca does not redistribute any Roon software. A Roon subscription and a Roon Core on your network are required.

License: [MIT](LICENSE).
