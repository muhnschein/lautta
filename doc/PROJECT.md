# Lautta

*File manager for Sailfish OS, for Jolla's Harbour store.*

## What this is

- Usable store app today: user's folders, SD cards, USB drives, archives, Trash. Browse, preview, open, share, copy, move.
- Showcase for platform file access: with netvfs installed, SFTP, SMB, WebDAV and FTPS servers from Settings → Accounts become ordinary locations, plus persistent, resumable transfer queue.

## What this isn't

- **No network code.** Remote access only through netvfs bridge. App has no `Internet` permission.
- **No paths handed to netvfs.** App opens local files itself, passes file descriptors.
- **No helpers, daemons, background work.** One sandboxed process; unfinished transfers resume at next start.
- **No root mode, account setup, share links, cloud OAuth.** Accounts live in Settings.
- **No other store, no other architecture.** Harbour, aarch64, Sailfish OS 5.2+.

## Two modes

| | Standalone (Harbour default) | With netvfs bridge |
|---|---|---|
| Locations | user folders, Android folders, removable media, archives | + netvfs accounts with *Files* on, Nearby as hints |
| Network | none | none in app; bridge does it |
| Credentials | none | accounts in Settings only: app never sees, asks for or passes one |
| UI | no *Servers*, no *Nearby*, no trace of bridge | full |
| Detection | bridge socket absent | socket present, handshake succeeds |

Standalone is what Harbour reviewers and most users see: must be useful and polished alone. Store text names network locations neutrally ("works with network locations provided by netvfs, if installed"), never as main feature.

### With netvfs

- Discovery: socket `~/.local/share/org.netvfs/lautta/netvfs/bridge.sock`, checked at start, back in foreground, on inotify create, move or delete of it or its folder; never polled. Absent → standalone, no message. App never creates it.
- Connection: p2p D-Bus (`zbus`, unix socket, fd passing), `org.netvfs.Bridge1`. `Hello` first, then `GetFeatures`: optional parts (`storage-settings`, `drives`) offered only while bridge names them; unknown names ignored.
- Access: until `decided`, *Servers* shows one row, "Network locations need your permission", with *Ask again*. Then user's level per server (`ListLocations` info `access`): `full`, `read-add`, `read`, `add`; not allowed = not listed. Folder shows level (lock + name) and offers only what it allows: `read-add` adds, changes nothing; `add` lists folders only, conflicts there keep both. Narrowed level ends sessions; refused transfer says what is left.
- Purge: account missing from list is forgotten only when `Disconnect` answers `NotFound`; one not allowed (`PermissionDenied`) keeps favourites and recents.
- Accounts handed off: *Add server*, *Edit server*, *Update sign-in*, *Review server identity* open Settings via bridge. App never edits accounts, pins, secrets; never opens or closes connections.
- Every server is a netvfs account: app takes no address, secret, code or trust answer. *Nearby* row opens a dialog; accepting hands off to Settings' add-account flow for that provider.
- Server row status: one dot, no text, no protocol or host. Connected = highlight; not connected = primary; connecting = pulsing (only on screen, app in front); failed = red; sign-in or identity needs user = orange. Not connected stays browsable; opening connects.
- Names and paths cross as bytes (`ay`): netvfs names may be non-UTF-8, D-Bus strings may not.
- Local data never by path: uploads pass read-only fd, downloads a writable fd to app-created temp file, archive streams a pipe end, or, where server takes files only whole (WebDAV, FTPS) and for 7z, is packed on phone first and uploaded with its size.
- Every request carries lane hint (`interactive`, `bulk`, `stream`); bridge owns connection pools.
- Jobs report progress (≤ 4 Hz) and finish. Intent persisted in queue before start: crash or bridge restart never loses transfer. Temp names `.<name>.lautta-<shortid>.partial`, final `Rename` separate. Not `.part`: Nextcloud refuses every name ending `.part` or `.filepart`. Replace where server has `AtomicPut` (Nextcloud): written to file itself, no temp name; rename over it would drop share links, favourite, versions.
- Bridge lost → server rows show connecting, reconnect with backoff 1, 2, 4, 8, 15 s while in foreground, then rows show not connected until Retry, foreground or socket change; running transfers wait, then resume. Socket gone after last try → standalone. First contact refused → same backoff, silent.

## Architecture

```
Silica QML
        |  models, facades, image providers
lautta-qt (qmetaobject-rs; no logic)
        |
lautta-core (no Qt): providers (local, archive, netvfs),
planner, transfer queue, caches, SQLite
        |  p2p D-Bus + fd passing, unix socket
netvfs-bridge (not part of this app) -> SFTP / SMB / WebDAV / FTPS servers
```

- QObjects on GUI thread only; core answers via queued callbacks.
- Providers behind one trait; UI and planner see `Capabilities`, never provider names.
- Blocking file system calls on `spawn_blocking`, so slow SD card never stalls runtime.

## Platform

- Sailfish OS 5.2+, aarch64, Qt 5.6, Silica. Rust 1.95, cross-built against 5.2 SDK.
- Harbour validator is authority; CI runs it on every RPM. Rules the design leans on:
  - Files only under `/usr/bin/harbour-lautta`, `/usr/share/harbour-lautta/`, desktop file, icons.
  - Links only: libc, libm, libpthread, libdl, librt, libgcc_s, libstdc++, Qt5 Core/Gui/Qml/Quick/Multimedia, libsailfishapp, libsqlite3, libz. Rest static Rust, no RPATH.
  - QML imports only from Harbour's allowed list; private modules `Lautta.*`.
  - `X-Nemo-Application-Type=no-invoker`: bridge serves only peer running registered `/usr/bin/harbour-lautta`, booster would be another binary. Validator warning accepted in `harbour-warnings.md`.

## Sandbox

```ini
[X-Sailjail]
OrganizationName=org.netvfs
ApplicationName=lautta
Permissions=UserDirs;RemovableMedia;Audio;Camera
ExecDBus=harbour-lautta
```

| Permission | Why | Grants |
|---|---|---|
| `UserDirs` | user's files, their thumbnails | `~/Documents`, `~/Downloads`, `~/Pictures`, `~/Music`, `~/Playlists`, `~/Videos`, `~/Public`, `~/android_storage/{Documents,Download,Pictures,DCIM,Music,Podcasts,Movies}`; via `Pictures`/`Videos` also `Thumbnails`: `thumbnaild-pdf`, `thumbnaild-video`, `~/.cache/org.nemomobile/thumbnails`, D-Bus `org.nemomobile.Thumbnailer` |
| `RemovableMedia` | SD cards, USB drives | `/run/media`, UDisks2 signals |
| `Audio` | sound in audio/video preview | PulseAudio, GStreamer cache |
| `Camera` | document scan (*Add* → *Scan document*); camera runs only while scan's camera page is in front | camera devices |

Not requested, on purpose: `Internet` (app opens no sockets; netvfs does), `Accounts`, `Secrets` (credentials stay in netvfs), `MediaIndexing`, `Compatibility`.

Implicit: `~/.local/share/org.netvfs/lautta`, `~/.cache/org.netvfs/lautta`, `~/.config/org.netvfs/lautta`, D-Bus name `org.netvfs.lautta` (notification actions, `ExecDBus` activation).

File system seen (firejail `whitelist`): tmpfs on `$HOME`, each granted folder and app's own folders bind-mounted one by one. No folder on `$HOME`'s device: `rename(2)` between two fails `EXDEV` even on one ext4, so moves between folders, and into Trash, are copies. `/run/media` is host's, but sandbox has own mount namespace: inotify on it can miss a mount, so volumes are also rescanned.

## Pages

```
Home ─┬─ Directory ─┬─ Directory …
        │             ├─ Viewers
        │             ├─ Add ── Scan (camera, page view, adjust, save as PDF)
        │             └─ Search results
        ├─ Recents
        ├─ Trash
        ├─ Activity ── Transfer details
        ├─ Nearby server ── set up in Settings
        └─ Settings / About
```

## Performance budgets

Reference: current Jolla phone, aarch64.

| Budget |
|---|
| Cached folder visible ≤ 100 ms after tap; local folder of 1 000 entries ≤ 150 ms |
| First remote batch rendered ≤ 3 × RTT + 100 ms on warm bridge connection |
| No frame > 32 ms scrolling 20 000-entry list (thumbnails off) |
| RSS ≤ 150 MB with 20 000-entry folder open |
| Launch to Home ≤ 1.0 s warm, ≤ 2.0 s cold |
| Local copy ≥ 90 % of `cp` throughput on same storage |
| Browsing latency within ± 20 % while 2 bulk transfers run |
| 0 % CPU, no timers while idle in background |

Remote throughput is netvfs's budget; app must not be bottleneck (fd passing, no copies through app for local↔remote).

## Roadmap

| Milestone | Scope | Exit criteria |
|---|---|---|
| M0 skeleton | workspace, SailfishApp bootstrap from Rust, rpmvalidator in CI, Home with user folders | validator clean; launches on device |
| M1 local MVP | directory page, sort/filter, cache, file operations, clipboard, folder picker, Trash, image/text viewers, local thumbnails, local transfers, cover | Harbour submission of standalone 1.0 candidate; folder, scroll, launch budgets met |
| M2 bridge | netvfs provider, consent, accounts, remote browse and operations, local↔remote transfers with resume, remote thumbnails | contract tests with netvfs green; device test with SFTP and SMB |
| M3 depth | streaming, share target, search, archives, Nearby | parity list below done |
| M4 power | server copy wherever available | — |

Standalone releases ship to Harbour from M1; bridge features ship only once the netvfs bridge they need is released.

### Parity

- Harbour File Browser (in sandbox): browse ✓, search ✓, share/open externally ✓, previews of images, audio, video, archives, PDFs ✓, multi-select ✓, bulk copy/move ✓, new folders ✓, hidden files ✓, edit/enter paths ✓, quick filter ✓, shortcuts ✓. Not: database previews (*Open with*), links, bulk rename, permissions, new empty files, per-folder view settings, multiple windows, root mode.
- Transmit/Cyberduck (bridge): saved servers ✓ (Settings), dual-location copy ✓, queue with concurrency ✓, resume ✓, server-side copy ✓, preserve timestamps ✓, Bonjour discovery ✓. Not: external edit with auto-upload, sync/compare, recursive permissions, quick connect (servers are Settings accounts only).
- iOS Files: Browse/Recents ✓, Favourites ✓, quick look ✓, Recently deleted ✓ (Trash), compress/uncompress ✓. Not: Tags, Connect to server (servers are Settings accounts only).

## Words on screen

- `qsTrId()` with `//%` engineering English; counts as one `%n` plural.
- Errors name thing and place, offer next step: "Not enough space on *Destination* (needs 4.1 GB, 1.2 GB free)." → *Choose another folder*. Same text for every location kind.

## Third-party

Lautta is LGPL-2.1-or-later. Bundled third-party parts keep their own licence and headers:

- `third_party/qttypes`, `third_party/hayro`: patched crates, changes in each one's `LAUTTA.md`.
- `qml/components/viewers/gallery/`: Jolla Gallery's image viewer, BSD-3-Clause (`BSD-3-Clause.txt`, provenance in `LAUTTA.md`).
- `fonts/`: JetBrains Mono, unmodified, SIL OFL 1.1 (`OFL.txt`, provenance in `README.md`); all monospace text.
- `qml/icons/types/`: JetBrains IntelliJ Platform file-type icons, Apache-2.0 (`LICENSE-Apache-2.0.txt`, provenance in `README.md`); `rust.svg` is Lautta's own.
- Fuzzy search: `nucleo-matcher` 0.3 (MPL-2.0, © Pascal Kuthe), unmodified from crates.io; matching and scores, fzf file-name scheme.
- Text highlighting: `syntect` 5.3 (MIT, © Tristan Hume, Keith Hall, Google Inc and contributors) embeds its default grammar set (`default_newlines.packdump`), made from the Sublime Text grammars of github.com/sublimehq/Packages, which that repository licenses as "Permission to copy, use, modify, sell and distribute this software is granted. This software is provided "as is" without express or implied warranty, and with no claim as to its suitability for any purpose", except files that carry a licence of their own. Crates it links in: `fancy-regex`, `bincode` 1 (MIT), `regex-automata`, `regex-syntax`, `bit-set`, `bit-vec`, `fnv` (MIT or Apache-2.0).
