# AGENTS.md

Working notes for Grapho. Read this before changing the app, especially if you
are an AI coding agent.

## Scope

Grapho is a single-user document editor with one Rust binary and plain browser
assets. It stores Markdown documents and JSON drawings on disk.

Do not add accounts, sharing, collaboration, a database, or a frontend framework
unless the user asks for them. The current features are the product, not a
starting point for every feature the app could have.

The optional password is not an account system: one shared secret, no users, no
roles, no per-document permissions. Keep it that way.

## Ground rules

### Speed and efficiency

- Keep the dependency graph small. A new crate has to pay for its compile time,
  binary size, and maintenance cost. Do not add one for something a few lines of
  code can do clearly.
- No JavaScript framework, CSS framework, bundler, icon package, remote font, or
  CDN. The UI is plain HTML/CSS/JS, and the fonts are bundled locally.
- Only explicitly paired Spaces may run background synchronization. Without
  a connection, keep the existing startup, network and filesystem behavior.
  Do not add other polling, background sync or speculative requests. The library
  loads once, search waits for a pause in typing, and the editor saves only
  after content changes.
- Keep keystroke work cheap. Client-side word counts are local; saves are
  debounced. Do not turn typing into synchronous I/O or a request per keystroke.
- Do not optimize on instinct. The realistic target is a person with a few hundred
  documents. Measure before introducing caches or more machinery.
- All browser assets are compiled into the binary with `include_str!` /
  `include_bytes!`. After editing anything under `assets/` or `src/`, rebuild or
  restart the server. A running process will not pick up the change.

### Clean UI

- Start from the existing visual system in `assets/app.css`: warm paper, dark ink,
  one blue accent, Literata for writing, Inter for controls. Extend it; do not add
  a second design language.
- Dark is the default theme; the menu's Light/Dark choice is remembered in
  `localStorage` and wins over the default. Do not make the default follow
  `prefers-color-scheme`.
- No feature bloat. The home screen and editor should stay focused. Avoid adding
  dashboards, template galleries, onboarding tours, settings pages, extra side
  panels, or promotional sections unless asked.
- Every new control has to earn its space. Prefer an existing menu, a keyboard
  shortcut, or no control at all.
- Use inline SVG icons. Do not add an icon library. Decoration should come from
  typography and spacing, not piles of borders, shadows, or gradients.
- Keep motion short and functional. Menus fade and settle into place over
  180ms (`menu-in` in `app.css`); `editor.js` names the side a fixed menu landed
  on in `data-side` and the grid card menu flips the sign in CSS, so a menu above
  its trigger rises out of it instead of dropping away. Closing is instant so it
  never delays the next action. Respect `prefers-reduced-motion`.
- Check both a desktop width and a 390px-wide viewport. There should be no
  horizontal overflow, focus states must remain visible, and primary actions must
  not be hidden behind hover on touch devices.
- Nothing should block typing or make the editor feel busy.
- Clickable buttons have opaque backgrounds. Bars, panels, fields, and cards may
  stay translucent, but a button's fill never uses `transparent` or an alpha
  color, even at rest; pick the solid color of the surface it sits on so flat
  toolbars stay flat.

### Documentation

- The README is for someone who wants to run Grapho. Keep it short and practical:
  what it is, how to run it, configuration, data, and real limitations. Aim for
  under about 80 lines.
- Write plainly. No marketing copy, badges, emoji, breathless adjectives, fake
  personas, or exhaustive feature inventories. Prefer short paragraphs, concrete
  commands, and specific facts.
- If setup, configuration, data, or deployment behavior changes, update the
  README. Do not document features that do not exist.
- Put engineering context and agent instructions in this file, not the README.
- Do not create extra Markdown files unless they solve a recurring need.

## Code map

```text
src/main.rs       configuration, CLI, startup, graceful shutdown
src/api.rs        routes, static assets, security headers, same-origin check
src/api/sync.rs   Space pairing, scoped peer protocol and outbound worker
src/store/connected.rs   dedicated folder checks for connected Spaces
src/store/history/portable/sync.rs   revision summaries and missing objects
assets/sync.js    Storage pairing, connection controls and conflict review
src/auth.rs       password gate: Argon2id, sessions, throttling, cookies
src/store.rs      document model, library persistence, HTML sanitization
src/store/drawing.rs  versioned drawing scenes and legacy drawing decoding
src/store/history.rs  checkpoints, deadlines, revision storage and restore
assets/history.js     shared on-demand version history dialog and comparisons
src/markdown.rs   Markdown bodies, GFM pipe tables, and relative image attachments on disk
src/settings.rs   data folder rules and the remembered folder choice
src/backup.rs     backup connectors: a background mirror of every save
src/sftp.rs       the system sftp client, driven in batch mode for SSH backups
src/drive.rs      Google Drive: loopback OAuth, token cache, and Drive calls
src/secrets.rs    connector secrets (OAuth client secret, refresh token)
src/disk.rs       free space for the storage page (statvfs / GetDiskFreeSpaceEx)
src/assets.rs     embedded HTML/CSS/JS/font lookup
assets/           browser UI; no build step (login.html is the password gate)
assets/doc/       the editor: model, layout, view, input, images, and PDF export
assets/doc/clipboard.js     rich copy/paste: selection HTML and sanitized pasted HTML
assets/doc/markdown.js      Markdown mode: rich blocks <-> editable source
assets/doc/markdown-edit.js Markdown mode: toolbar commands edit the source
assets/menu.js      the page menu on storage, version, shortcuts, and not-found
assets/home.js      the library: listing, search, view, sort, rename, duplicate, convert to board, delete
assets/extensions.js  the server-wide extension switches, shared by every page
assets/quick-open.js  the Ctrl+O document search, shared by every page except the gate
assets/shortcuts.html  the page listing every editor and app shortcut
assets/storage.html  the page for the data folder and backup connectors
assets/icons/     standalone SVG sources for the icons the pages inline
assets/pretext/   vendored text layout engine (MIT); do not edit
assets/fonts/     bundled Inter/Literata/Kalam files and their licenses
build.rs          git tag, commit, and commit date for /version
Dockerfile        static musl binary on a scratch runtime image
compose.yaml      local container: loopback port and grapho-data volume
Cross.toml        cross-rs target images
test/             browser tests for the editor and a real-server round trip
```

Data flow is deliberately simple:

1. The browser loads static HTML/CSS/JS. When a password is configured, every
   browser page and API call also needs a session cookie. Peer requests have
   separate Space authorization as described below.
2. The UI uses the JSON API for document operations.
3. The Rust store keeps documents in an in-memory map. A title-based `.md` or
   `.drawing.json` file holds the body. The shared `metadata.json` maps stable
   UUIDs to filenames and stores titles, dates, deletion state and layout.
   Relative links point to image files beside the Markdown.
4. The store reads the indexed files and sanitizes Markdown on startup. Keep the
   index versioned and use `#[serde(default)]` when adding optional fields.
   Version 1 Markdown indexes discover bodies and attachments by UUID on read.
   Startup leaves the files alone. The next document or Space change writes the
   current index. Pre-Markdown storage formats are unsupported.

Spaces are defined in the same `metadata.json`, which lives in the main data
folder. Documents without a Space ID belong to General. A named Space can use
the main folder or an absolute path configured in Storage. Bodies and images
move together while the document ID stays stable. Use the store's folder lookup
for file access. A move copies files first and commits the shared index
before cleaning up the previous location. Renames use the same order, and
case-only edits preserve filename capitalization. Backups keep UUID filenames,
retain all groups in their index, and omit machine-specific Space paths.
Creating a Space can opt into importing the folder's existing Markdown. Read
regular top-level `.md` files using the usual Markdown parser and sanitizer,
keep the filenames and bodies, and commit all document entries with the Space
in one metadata write. Queue their IDs as one batch for the backup worker.
A Space with its own folder can adopt Markdown added to it later. **Reload**, on
that Space's row on the Storage page, adds top-level `.md` files whose names the
index does not know; a name the index has is that document's body and is left
alone. A file that cannot be read or named portably is reported by the manual
reload and skipped by an automatic check. The same row carries a **Check for new
files** switch, stored on the Space in `metadata.json`: while it is on, the
library listing reads that folder at most once a minute and adopts new files.
That interval is in-memory bookkeeping. A burst of page loads reads each
folder once. A connected Space also uses this interval during sync. Adopted files go
through the usual index commit and backup batch; backups omit the switch with
the machine-specific folder paths. A Space that uses the main folder has no own
folder to look in, so its row hides both controls, and Reload is hidden while an
unavailable folder is being reconnected.

For indexed Markdown in a dedicated Space folder, the body on disk is current.
Opening a document reads its file. A listing uses the file's modified timestamp
and can show cached previews. Search checks the file's timestamp and size
before reusing parsed text. Editors receive a revision derived from the exact
Markdown bytes and send it back with each body save. A stale revision pauses
autosave and leaves the browser's edits available for download. Check the bytes
again just before replacing the body. No file watcher runs in the background;
outside an explicit sync connection, Grapho checks for new files automatically
only when the library listing loads for a watched Space.

The default data directory is per-user, not the working directory:
`$XDG_DATA_HOME/grapho` or `~/.local/share/grapho` on Linux,
`~/Library/Application Support/Grapho` on macOS, and `%LOCALAPPDATA%\Grapho` on
Windows. Package managers start the binary from arbitrary directories
(`brew services` from `/`, a Chocolatey shim from `System32`), so a relative
default would scatter documents. A `./data` folder with documents or Spaces
in its index wins, which keeps checkouts and copied folders portable, and
`GRAPHO_DATA_DIR` overrides everything. The container image sets that variable
to `/data` explicitly.

The folder is chosen in this order, and `settings.rs` owns the rules:
`GRAPHO_DATA_DIR`, the folder saved on the Storage page, `./data` when it holds
documents, and the per-user default. A saved folder is stronger than `./data`
because choosing it is an explicit instruction, and the environment stays
strongest: the Storage page refuses to change a folder that the environment
selected. The saved value lives outside the data directory, in the per-user
configuration directory (`~/.config/grapho/config.json`,
`~/Library/Preferences/Grapho/config.json`, `%APPDATA%\Grapho\config.json`), so
moving the documents cannot lose the record of where they went. A missing,
unreadable, or malformed settings file just means "no saved choice".

The Storage page (`/storage`, protected like the documents because it reveals a
filesystem path) shows the folder, document count, bytes used, and free space
from `statvfs` or `GetDiskFreeSpaceExW`. Changing the main folder copies its
documents, dictionary, and shared metadata before the store switches. The
previous files stay in place and Spaces with dedicated folders keep their
paths. A target can be empty or hold the library's own copies.
`GRAPHO_DATA_DIR` sets the main folder when supplied.

The same page adds backup connectors: a folder that receives a copy of every
save, an SSH server reached over SFTP, or a Google Drive folder. A OneDrive or
Dropbox folder works through its desktop sync client, and a mounted network share
works like any other folder. Adding one seeds the whole library through the
worker, then each create, update, delete, or restore queues a job. `backup.rs`
reads a committed snapshot and copies changed bodies and attachments. It writes
the index before removing obsolete copies, and carries forward the previous
index entries for bodies that this batch has yet to copy. It collapses a burst
of saves into one write per document and records the last failure per connector.
Failed batches keep their document IDs in `backup-retries.json` beside the
settings. The next document change retries each affected connector from the
current store state, including after a restart. Copies run off the request path,
so a slow share cannot slow a save. On shutdown `BackupMirror::flush` gives
queued copies a few seconds. Removing a connector stops mirroring and leaves
the files already there alone.

SSH connectors go through `sftp.rs`: Grapho runs the system OpenSSH `sftp` client
in batch mode. Nothing links an SSH
library, and no password or key material is stored; the client uses the user's key
file, agent, and known_hosts, with `BatchMode=yes` and
`StrictHostKeyChecking=accept-new`. The process runs in a staging folder, so
batch commands only need bare local file names. Each batch lists the remote
files before copying so it can remove old attachments. Adding an SSH connector
lists the remote folder first (which
proves the host, the account, and the path, and refuses another library's
documents), then seeds; the connector is remembered only if both work.

Google Drive connectors are native (`drive.rs`). The user creates a Desktop-app
OAuth client in their own Google Cloud project — Grapho cannot ship a client id
for every installation — and pastes its id and secret into the page. The browser
is sent to Google with a PKCE challenge and the `drive.file` scope, and Google
redirects back to the public `/oauth/google/callback`, which exchanges the code
for an access token and a refresh token. Only the refresh token and client secret
are kept, in `secrets.rs`'s file beside the settings; never in `config.json`, never
in the data folder. Each batch lists the Drive folder once (that is also how file
ids are found, so no local id map is needed), then uploads with resumable
requests through `ureq`. The folder is found by name or created; a folder holding
another library's documents is refused.

`build.rs` records `GRAPHO_TAG`, `GRAPHO_COMMIT`, and `GRAPHO_COMMIT_DATE` when
the build has a `.git` directory. `/version` renders them into
`assets/version.html`; a build without git, such as the container image from a
copied source tree, reports "unknown" and "not a tagged build" instead.

Every rendered page uses the asset bundle's content-derived `/assets/v-…/`
prefix, generated by `build.rs` even without git. Keep module, worker and CSS
dependencies relative to their own asset URLs so a browser or reverse proxy
cannot mix scripts from different builds. The old unversioned asset URLs remain
available for compatibility, but pages do not reference them.

The version page also asks GitHub for the latest release, so it is the one
response whose CSP allows `connect-src https://api.github.com`; every other
response keeps `connect-src 'self'`. The request happens once, when the page is
opened, and never in the background: if it fails, is rate limited, or the
browser has no network, the page says so and nothing else changes.

## Version history

Keep the live UUID and Space on every restore. A document's optional
`timeline` in the main index selects a generation under
`.grapho/history/<document UUID>/<generation>.json`. A live save stages that
generation before the body, swaps it with the metadata commit, then cleans
up the previous generation. A checkpoint, pin or name without a live edit
replaces only the selected generation. Content objects use SHA-256 names.
They include the exact Markdown or compact drawing source, kind, title,
layout, deletion flag and references to separately stored image bytes.
Snapshots never include a machine-specific path. Only the main data folder
carries history through relocation. Connector indexes omit the pointer.
Queue the usual mirror job after restoring a version.

Keep pending work and the first and last edit times durable. The server
sleeps until the earliest dirty deadline or a schedule change. Run overdue
deadlines at startup and before a competing save. No editor timer, folder
scan or file watcher drives checkpoints. An observed external edit first
preserves the prior state. Intermediate edits between reads are unknowable.
A file revision includes the live generation and, for dedicated Markdown,
the digest of the bytes. Boards and drawings also return an
`X-Grapho-Revision` header to keep their response bodies compatible.
History mutations recheck the revision, Space and latest checkpoint under
the store lock. Restore rechecks the proposed filename and disk bytes.
Keep previews read-only, on demand and inside the password gate. Sanitize
Markdown and validate scenes again before displaying or restoring them.
Use the normal board parser and drawing renderer, with separate clip IDs
and one shared view box for drawing comparisons.

## Portable Spaces

Manual transfers live in protected `src/api/portable.rs`, Storage's
`assets/portable.js` and `src/store/history/portable/`. No sync or polling.
The version 1 `.grapho` container is canonical uncompressed POSIX ustar.
`manifest.json`, its SHA-256 digest and unique `objects/<sha256>` regular
files are the only members. The JSON manifest lists the Space UUID and
name, scoped words and document IDs, filenames, dates, deletion timestamps,
exchange points and oldest-first Phase 1 revisions. Each revision references
a Phase 1 snapshot and its owned content objects. Export only reachable objects.
Never extract a member path, accept alternate tar headers, or trust archive
paths, scene data, image ownership or projected HTML. Validate before preview.
Temporary storage must be writable, including /tmp in scratch containers.

Use Space UUIDs for matching. General gets a private random ID on first export.
A fork remaps document IDs and attachment owners throughout history. Convert
same-origin document links on the wire, leaving the source files untouched.
An exchange point references a revision, independent of version numbering.
Seal pending work on export, keep the local fingerprint with the timeline and
retain both parent histories on resolution. Preserve version UUIDs while
linearizing the merged list for Phase 1. Identical automatic checkpoints
from the same parent share a single local entry. Match the exchange point
by ID and map it to that entry on each side. Never select a winner by timestamp.

Keep comparison read-only. Recompute the review under the store lock on
apply, including disk hashes and claimed names. Stage private generations and
files, journal old and new hashes before replacing bodies, and select them
with one local index commit. Recover the journal before loading documents.
For a dedicated folder, write its temporary `.grapho-<transaction>.pending`
marker before the journal and remove it after the journal. If the marker is
missing at recovery, keep the journal until the original mount is back.
Queue the backup worker after commit. A BroadcastChannel alerts same-origin
tabs. Sleeping tabs and other devices rely on ordinary save revision checks.
Do not export local folder paths, transaction IDs or connector settings.

The portable browser check reports per-step times and process peaks. Its
2300 × 2200 PNG fixture on Windows loopback (debug build) produced 27,018,240
bytes outbound and 27,024,896 back. One run took 1.24 s to export, 1.00 s
to upload and review, and 2.87 s to apply on the second server. The return
took 1.25 s, 2.44 s and 5.91 s respectively. Peak server working sets were
98.4 MiB on export, 93.1 MiB after import and 151.6 MiB after updating the
restarted first server. Browser memory and real network transfer are separate.
Use `--portable --small` for a quick check without the large bitmap.

## Connected Spaces

Sync is opt-in per named Space. One initiator contacts one receiving server.
Keep manual transfers independent. With no pairs, do not start a worker,
subscribe to document changes, open an event stream or scan folders. Pairing
can explicitly request a one-time preview. Store `sync_instance` in the
installation's settings, pair IDs and acknowledged heads in adjacent
`sync.json` and bearer keys through the existing secret store. Never copy
them into the library, a backup or an archive.

Keep management at `/api/sync` behind the browser session and same-origin
checks. Only `/api/peer/*` uses separate authorization. It rejects cookies
and browser origins. Require protected transport, a one-time invitation
or a scoped bearer key, matching instances, Space, pair and protocol version.
Only dial the configured HTTPS origin. Allow literal loopback IPs over HTTP
for tests. Never follow redirects, forward browser cookies or log tokens.
Keep the browser on its own origin, including change events. An invitation
alone never opens an event stream. The receiving browser can check pairing
when the code dialog closes or on request.

The initiator coalesces committed writes for 850 ms, checks remote changes
every 15 seconds when idle and retries with backoff and jitter. Use deadlines
and notifications only as hints. Rebuild work from committed timelines on
restart. The receiver never dials back. Check indexed Markdown bytes during
the exchange. Recheck large drawings and attachments on stamp changes and
at least every five minutes during regular successful exchanges. Respect
the folder discovery switch. Missing bodies, mounts and ambiguous renames
need recovery, never inferred deletion. Revalidate bytes before replacement.

Exchange summaries first. Reuse the portable revision comparator, validated
snapshots, journal and single index commit. Stage only missing objects in
bounded chunks. Reconstruct drawing bitmaps before normal scene validation.
Never hold a store lock across peer I/O. Only acknowledge matching heads
after durable application. Leave divergent heads for explicit review while
syncing independent changes. Keep both histories and propagate resolutions
through the same comparison. Queue the normal backup job and notify open
views after commit. Stale editors must retain their drafts.

The network check measures HTTP body bytes in both directions. On Windows
loopback with a debug build and a 1600 × 1200 PNG, the initial copy took
10,251,723 bytes, a text change 3,458 and moving a rectangle over the same
bitmap 3,792. An idle 17.5 seconds produced one 70-byte exchange, and zero
requests after disconnect. With a stalled peer, ten local saves took a median
19.8 ms and a maximum 26.3 ms. These timings depend on the machine and load.

## Library

The library's Extensions dialog switches opt-in features on or off for the whole
Grapho server. `assets/extensions.js` reads `GET /api/extensions` and writes
`PUT /api/extensions`, and the store keeps the enabled names in a small
`extensions.json` beside `metadata.json`, so every browser that signs in sees the
same switches, the next start keeps them, and moving the data folder carries
them. New Document shows a picker when a document extension is enabled or a
named Space exists: it chooses the document type and the Space the draft is
created in. The Space choice starts with the Space the library is filtered to,
or General when the library shows all documents, and the type links carry it as
`?space=` into the selected editor. Without either reason to
ask, New Document stays a direct link into a General document.

### Built-in document extensions

`src/extensions.rs` registers trusted tools. The protected manifest endpoint
supplies the picker, switch labels, creation URLs, suffixes and document types.
Keep editor HTML and assets compiled into the binary. Library data and game
profiles cannot provide code or paths. Keep the existing Markdown and drawing
codecs and URLs for older clients. Switching a tool off hides creation and
leaves existing documents accessible.

For another JSON type, supply a registered codec in `src/store/extension/`
and a unique suffix. Validate editable structure before opening, saving,
restoring or transferring. Provide plain search text and copy semantics.
`assets/extension-host.js` exposes same-origin documents, manifests, navigation,
UUIDs and history. The protected routes are in `src/api/extension.rs`.
Creating a document omits the revision. Replacing it requires the exact
acknowledged revision. A stale write returns 409. The index stores the type,
never the game profile or body. History and portable packages retain the
original source. Preserve existing source order when sending game JSON.

The Dialogue editor in `assets/dialogue/` uses this contract. Keep its graph,
node editor and simulator dark and lazy-loaded. Game-specific catalogues,
presets and JSON fixtures belong in each game project. Game export excludes
the authoring envelope. Use portable Spaces for complete copies with history.

### Boards

Boards use the ordinary document ID, filename, Space, and backup paths, with a
board flag in the index. Board saves keep the source Markdown verbatim and
derive a sanitized HTML projection for library previews and search. The board
page renders columns and cards in the browser. Visual edits, moves, and deletes
update the Markdown source, and both views share a debounced, serialized save
path. A card's delete button opens a confirmation; only the confirmed delete
calls `removeBoardCard`, which takes the card and its fenced details out of the
source. During a drag, the floating card and drop gap are temporary DOM.
Pointer release over a column commits a single move through the normal save
path. Keep board source out of the rich editor's HTML-to-Markdown save path.

The filter field above a board's columns narrows the cards as the writer types.
It is local and synchronous: `board.js`'s `applyFilter` keeps the cards whose
rendered title or description text contains the phrase, hides the rest, and
leaves the Markdown and autosave alone. Every render re-applies the current
query, because a save or a drag replaces the card elements; an empty column says
no cards match rather than looking like it never had any. `/` focuses the field
and Esc clears it, the same keys the library search uses.

A document's library card offers Convert to board while the extension is on. The
conversion is server-side (`POST /api/documents/{id}/board`): it adopts the
document's Markdown file as board source verbatim and synchronizes its `#` title
heading to the document title. It refuses when the scan finds no `##` column
heading outside a code fence, which is the same rule the board page parses by,
and when the document has images, because a board body's index entry drops the
attachment files. The answer is the library summary, so the card updates in
place, and a document that is already a board is left alone.

Draw adds a Drawing option to the same picker. A `.drawing.json` body holds
an ordered list of elements with stable UUIDs and integer coordinates.
Version 3 extends the coordinate range to fit the editor viewport, using a
uniform SVG scale with at least 1000 units on each axis. Version 4 adds optional
shape styles. Version 5 styles arrows and stores their routes and arrowheads.
Version 6 adds styled lines with optional intermediate vertices and closure.
Version 7 styles pencil strokes and stores their pressure samples. Version 8
styles text with three font presets. Version 9 embeds imported images in the
scene. Draw embeds the supplied bitmap bytes and places one scene unit per
source pixel, including for clipboard and drop imports. The whole drawing
request is unlimited by default. The Storage page can set a server-wide limit
in MiB, persisted in `config.json`. The drawing save route enforces that
limit on the full request, including embedded images, and reports it in the
editor while retaining unsaved edits.
Version 10 allows signed coordinates so the area exposed by panning is drawable.
Version 11 stores the canvas pattern. Drawings without a background field use
dots. Version 12 stores optional background and pattern colors. Each omitted
color uses the current theme. Version 13 adds image corners, opacity, links,
and crop insets in source pixels. Cropping clips the embedded image without
rewriting its bitmap. Version 14 adds an optional rotation angle for text,
shapes, pencil strokes, and images. Version 15 adds an optional text scale that
multiplies the font preset; it is bounded to 0.25 through 16 and omitted at one.
Version 16 adds an optional background color for text labels, painted behind the
label's writing. Version 17 adds an optional bend point for arrows and lines: a
shaft that curves through that middle point, stored beside its endpoints.
Version 18 adds an optional border color for text labels, drawn around the
label's background box. Version 19 adds a lock flag and optional horizontal and
vertical mirror flags, stored on every object. The drawing page requests
`?scene=true&version=19` and fits the saved scene on opening. Middle-button
dragging and horizontal scrolling pan the viewport.
Vertical scrolling zooms around the pointer. The view lives in memory. The store
rejects a legacy write when the saved scene contains data that the older client
could not represent.
The drawing page keeps its title in the header, where the editor's formatting
bar sits, and the tool palette floats over the top of the canvas instead of
taking a row above it, the way Excalidraw does. The canvas fills the rest of the
window. The shape-style panel floats below the palette on the left, in
`assets/draw.html`'s `.drawing-overlay`; it opens by itself on a desktop, and a
small toggle opens it on a phone. On a phone a fitted view also leaves the
palette's height free at the top, so a reopened drawing is not hidden behind
it; `floatingToolbarInset` in `assets/draw-tools.js` measures that gap.
Older fenced Markdown drawings convert on their next successful drawing save.
Draw controls creation in the picker, and existing drawings can always open
and save. `assets/draw-geometry.js` renders and hit-tests the shapes. The ink
group paints with an inherited stroke, so a renderer that adds a box-shaped node
sets its own stroke; a text label with no border paints `none` instead of
letting the ink outline show. `assets/draw-style.js` handles the shape panel.
It offers a property only to the element types whose scene style stores it,
using `DRAWING_STYLE_KEYS` from `assets/draw-clipboard.js` (the same per-type
table the clipboard reader enforces), so a control can never write a field the
store rejects: a border belongs to text labels only. With several objects
selected, one click changes every selected object that can carry the property,
as a single undo step, and a value that differs across the selection marks its
row `Mixed` in the panel (`assets/app.css` draws the suffix); the row above the
controls counts the selection. Locked objects are restyled like any other
selection member. Style and layer changes use the same history as drawing
gestures, and layer order follows the scene array.
`assets/draw-tools.js` previews pointer gestures and commits each finished
edit once. Unfinished click-to-draw lines stay in the preview until the user
finishes or closes the path. Every tool hands the canvas back to Select when
its gesture finishes: a finished shape or label does, and so does a finished
line, so the writer does not have to press V after each use. The pencil and
the eraser stay active after a stroke or sweep, so the next one needs no P or
E. `assets/draw.js` owns history and serialized autosave.
Selecting one text, shape, pencil stroke, or image paints a small rotation
handle above its frame; dragging it turns the element around its bounds centre,
Shift snaps to 15-degree steps, and resizing a turned element keeps the opposite
corner fixed on the page. A selected text label also paints four corner resize
handles: dragging one scales the label's font preset and keeps the opposite
corner fixed. A shape or pencil stroke resizes the same way through its corners,
an image keeps its aspect ratio while it scales, and a line or arrow with frame
corners scales its whole path. Holding Alt while dragging any of those corner
handles scales the element around its own centre instead. The angle is radians
stored beside the unchanged coordinates, so rendering, picking, and marquee
selection rotate the pointer's frame instead of rewriting the shape. Arrows and
lines do not rotate. A selected arrow or line is edited through its points, not
through a rectangle frame: a two-point shaft paints round endpoint handles and a
small middle dot, and dragging the dot bends it into a curve through that point.
A bend or a click-to-draw vertex gives it more than one segment, and the frame
returns with corner handles that scale the whole path, beside a round handle at
every point. Dragging an endpoint moves only that end. A bent arrow stores the
curved route, and choosing an arrow type in the style panel drops the hand-set
bend.
Ctrl+C, Ctrl+X, and Ctrl+V copy, cut, and paste every object type, not only
images. `assets/draw-clipboard.js` carries the selection as JSON under a private
clipboard type: copy leaves the ids out, and paste rebuilds the elements with
fresh ones, inserts the whole batch as one undo step, and selects the copies. A
paste that is already on screen lands beside its source; one from another
drawing is centred in the view. The reader checks that JSON against the same
rules as `src/store/drawing.rs`, because another page can write any clipboard
type: a field or element the store would reject is dropped before it can make
the drawing unsavable. Those store rules are the only schema the reader
enforces; it adds no byte cap of its own, so a selection the store accepts can
paste back unchanged. A cut removes the objects only after the payload it wrote
decodes back to the whole selection; otherwise it leaves the scene and the
clipboard alone. Locked objects are never cut, and a pasted or duplicated copy
starts unlocked. Copy also writes the labels as plain text and a single
picture as an embedded `<img>`, so a copy still works outside Draw.

Right-clicking the canvas opens a menu with Copy, Paste, Cut, Duplicate, Flip
Horizontal, Flip Vertical, Lock (or Unlock), and Delete. It selects the object
under the pointer the way the editor's picture menu does, and an empty-canvas
click leaves the selection alone. Copy and Cut go through the same payload the
keyboard uses; the system clipboard is written beside it where the browser
allows that, and Paste reads the private type from the system clipboard first
and falls back to the last payload this page copied when it may not.
A flip is a stored flag, never rewritten coordinates: `assets/draw-geometry.js`
mirrors the rendered node, picking, the selection frame, the drag targets, and
the resize math around the element's own bounds centre, so flipping twice
returns the object to exactly the fields it had before. A selected locked object
paints a dashed frame and one lock badge instead of the resize and rotation
handles, and clicking the badge unlocks it. Locking protects an object from the
move, resize, rotate, bend, erase, cut, delete, and flip paths while still
letting it be selected, copied, duplicated, and restyled or reordered by the
style panel; its cursor does not claim it can be dragged.

The home page shows documents as rows or as grid cards. A grid card leads with a
miniature of the document's beginning. The miniature is not an image and is not
stored: `store.rs`'s `preview_html` derives it from the in-memory HTML when the
library is listed, so editing never renders or saves a thumbnail, and every old
document has one before it is ever opened. It keeps the block tags and inline
marks, drops attributes, links, and images (an image becomes a neutral block, so
a card never carries megabytes of base64), and stops after about one page of
text. The card uses the editor's proportions and is sized with container units,
so ordinary browser text wrapping paints the miniature; a soft fade at the
bottom stands in for the page break Grapho does not have. `home.js` fills a
card's preview only when the card comes near the viewport and keeps card
elements between renders. List rows show no miniature.

Library search sends one debounced request to `/api/documents/search?q=…`
and cancels stale requests. The server scans titles and the full plain text
of the current in-memory documents for a case-insensitive phrase, treating runs
of whitespace as a space. It uses the same HTML text extraction as the listing
and ignores markup and image data. Results carry the usual card summary and
plain-text excerpts split around the matching title or passage. The browser
highlights the match in either view, keeps the selected sort, and refreshes
active results after a rename, duplicate, or delete. Clearing the query returns
to the already loaded listing. Search results carry the library query in their
links. A body match opens at the first occurrence in the current document and
briefly highlights the matching text with the editor's selection geometry.
The highlight is independent of the editing selection. Library returns to the
query and brings the originating result into view.

Each card's ⋯ menu opens the document, renames it, duplicates it, or deletes it.
A duplicate is made by the server, not by replaying the document through the
browser: `POST /api/documents/{id}/duplicate` copies the body and paper
width into a new file with its own id and timestamps, then answers with the same
summary the listing carries, so `home.js` adds a card with no listing reload.
The copy's title is its source's name plus ` (copy)`, numbered when a title is
already taken, and the title limit still applies. The source is never touched.

Deleting sets `deleted_at` through the ordinary atomic document write. The
original id, writing, and timestamps stay in the data folder and move with it.
Deleted documents stay out of the library, search, editor, and mirrors. The
library menu opens Recently deleted, which loads a title and deletion date
for each deleted document on demand. Restoring clears the timestamp and queues
the original document for mirroring again. Grapho keeps deleted documents until
they are restored, and Storage includes their bytes in space used.

While the listing is in flight the home page shows placeholder rows or cards.
`index.html` ships a few so the very first paint is not an empty library;
`home.js` then rebuilds the set to cover the first screen in the current view
(one placeholder per list row, one per grid cell), so a slow listing looks like
a page that is loading rather than one with almost nothing on it. The
placeholders are `aria-hidden` and the listing container carries `aria-busy`;
they stay in the DOM through a failed load so "Try again" has something to show
while it waits, and `renderDocuments` does nothing until the first listing has
arrived, so changing the view or the sort during the wait cannot flash the
empty state. The shimmer in `app.css` is the loading cue; it is turned off when
the reader asks for reduced motion.

The Shortcuts page (`/shortcuts`, `assets/shortcuts.html`) is a plain page with
two sections: the editor's keys and the rest of the app's. It has no script of
its own; `menu.js` and `app.css` do the work. The home, editor, and page menus
link to it, so update it when a key handler changes.

Every page except the password gate loads `assets/quick-open.js`. `Ctrl+O` opens
the Open by title palette near the top of the viewport. Results expand below
the search field and scroll when space runs out. The script reads `/api/documents`
when the palette opens, so there is no background refresh and no request per
keystroke, and it filters titles locally. Enter opens the highlighted document,
Shift+Enter opens it in a new tab and switches there, and Escape or a backdrop
click closes the palette. The new-tab action follows a hidden
`target="_blank"` link rather than calling `window.open`, because browsers may
route a scripted window to a separate window; the browser's own link preference
still decides between a tab and a window. The keyboard hints in the footer fade
away after three seconds without moving the footer, and the next opening brings
them back. The listing can answer 401 on the public version and not-found
pages, so that case becomes a sign-in row instead of an error. The palette
builds its own `<dialog>` on first use and `app.css` owns its look; a new page
loads the script with `defer` unless it is the password gate.

## Editor architecture

New Document opens a draft with its own URL. The first save creates the file
only once the title differs from the default or the body has content. A retry
uses the same id, and a successful save switches the draft to its document URL.

The editor does not use `contenteditable`. `assets/doc/input.js` owns the block
model and the selection, `layout.js` turns blocks into positioned lines with
pretext, and `view.js` paints those lines plus the caret and selection.
`model.js` converts the block model to and from the HTML used by the API.

The paper is blank until the editor has fetched, measured, and laid out the
document, and a large document, a slow connection, or a slow machine can make
that last long enough to read as an empty page. `editor.html` therefore carries
a `.paper-loading` ghost of a title and a page of text lines inside the sheet:
it shows only while the paper has `aria-busy="true"`, and `applyDocument` clears
that attribute in the same task that paints the text, so the ghost never
outlives the document. It stays invisible for 150ms before fading in, so an
ordinary fast open shows nothing; reduced motion keeps the delay and drops the
fade. The shimmer is the same library loading cue, and the title and prose are
hidden while the ghost stands in.

- Every line comes from `prepare`/`layoutNextLineRange` or
  `prepareRichInline`/`layoutNextRichInlineLineRange`. Do not reintroduce browser
  text wrapping inside the document.
- Typography lives twice: the font, size, line-height, and letter-spacing
  constants in `layout.js` are what pretext measures, and the matching
  `.doc-line` classes in `app.css` paint them. The Canvas font stacks include
  the same fallbacks as `--font-reading` and `--font-mono`. Change both sides
  together, or carets and selections drift.
- Images are blocks. `mode: "left" | "right"` floats one over the following lines
  by narrowing them; `mode: "block"` centres it with its own vertical space;
  `mode: "free"` places it at `x` (from the column's left) and `y` (from the top
  of the document's content), stored as `class="free" data-x data-y`. Lines that
  meet an image narrow to its emptier side, clear it when neither side is usable,
  and clear all images that meet a line at once. Code blocks wrap their lines the
  same way. If several wrapped images keep moving each other's anchors, the last
  pass pins them in place, so no line can end up beneath an image.
- The image menu opens from the picture's context menu (a right click, or a long
  press on touch) and selects the image it acts on. A plain click only selects
  the picture, which keeps dragging, resizing, and the arrow keys working.
- Dragging writes the new absolute position directly; holding Shift on the press
  or during the drag locks the move to one axis, chosen from the direction the
  pointer moved further on when Shift went down, and arrow keys move a selected
  image by 4 px (24 with Shift). A Shift press that never moves still extends the
  text selection to the image. A selected image shows four corner handles;
  dragging one keeps the opposite corner fixed, preserves the aspect ratio, and
  stores the rendered width as `data-width` (the natural `width`/`height` stay).
  Holding Alt scales around the image's centre instead. Resizing turns the image
  free, so the text reflows beside it.
- Rotating and flipping are bitmap edits, not stored transforms: the three
  buttons in the image menu rewrite the embedded data URL through
  `assets/doc/image.js` and hand the block its new natural `width`/`height`. A
  turn swaps the block's stored `data-width` for the height it was rendered at,
  so the picture keeps the scale it was resized to; `transformImage` reports
  `turned` so the caller knows when to do that. A flip keeps the natural size
  and the stored `data-width` untouched, so a mirrored picture never resizes.
  Every other reader of the document (view, layout, PDF, HTML export) therefore
  needs no transform of its own, and the menu stays open because one turn is
  rarely the whole gesture. Undo restores the previous data URL.
- `Download image` writes the embedded data URL's own bytes back out as a file,
  never a re-render or re-encode of the picture on the page. The name comes from
  the image's alt text, which starts as the inserted file's name, and falls back
  to the document title; the blob goes through the same download helper as the
  exports. The menu closes like it does for the other whole-image actions.
- A corner radius is the opposite: a bounded `data-radius` on the `<img>`, not
  pixels. Images are square by default (`IMAGE_RADIUS_DEFAULT`), so only a
  different value is stored; the menu field applies it on `input` with coalesced
  undo, and `imageRadius()` clamps it. The view paints it as `border-radius`, the
  PDF export clips the image with a rounded path, and the HTML export writes one
  `img[data-radius="N"]` rule per radius the document uses, since it cannot put
  an inline style on an image.
- The image menu's placement row sets the three modes directly: the left and
  right icons are the old `Wrap left`/`Wrap right` items, and the middle one
  turns the picture into a block image with `data-width` pinned to the width it
  already had, so it returns to the middle without being resized. `Block` stays
  for a block image at its natural width, and a free image keeps the position it
  was dropped at until one of the three is chosen.
- A divider is a block represented by `<hr>` in HTML and `---` on disk. `layout.js` gives it an
  18 px band with space above and below and `dividerLineY` says where the rule
  goes, so `view.js` and `pdf.js` paint the same line. It has no text: like a
  picture, a click selects it, Backspace or Delete removes it, typing over it
  replaces it with a paragraph, Enter opens a paragraph after it, and the arrow
  keys step over it. A selection that reaches one paints its band. The `--- `
  shortcut creates one, the HTML export styles the `hr`, and in Markdown mode it
  is the source line `---` (see the dialect below).
- A table is a block with `rows`, each row an array of cells, each cell an array
  of inline runs; the first row is always the header. Cells are one paragraph of
  inline content, so a hard break is a `"\n"` run exactly as elsewhere. The
  editor's one-offset-per-block selection needs a flat space, so `model.js`
  joins cells with a tab inside a row and a newline between rows: those
  separators exist only in the flat text, and every edit maps its offset range
  back to the cells it touches. `layout.js` sizes columns from their content,
  wraps each cell with pretext, fills the paper, and records a `table` facet with
  the column and row geometry so `view.js` and `pdf.js` can paint the same
  one-pixel grid and header wash. Enter is a hard break in a cell, Tab walks the
  cells (a new row is appended after the last one), Shift+Tab walks back (and
  stops at the first cell), Up/Down stay in the same column, and Backspace at a
  cell start or Delete at its end does nothing because cells never merge. The
  toolbar's Table button inserts a 3x2 grid at a plain caret and becomes a small
  menu inside one for rows and columns; the browser menu is rebuilt from the
  caret's table each time it opens, and Markdown mode disables it. Hovering or
  clicking a cell also raises one floating options button at that cell's top
  right (`view.js` keeps a single `doc-table-tool` and `editor.js` moves it),
  whose menu has Add column right, Add row below, Delete column, and Delete row
  for that cell; `Ctrl+Alt+Right` and `Ctrl+Alt+Down` do the two add actions at
  the caret. A selection
  that spans blocks and reaches a table deletes the table whole.
- Paragraph alignment is a block property stored as `data-align` on the block tag
  (or list item). Layout shifts each painted line for centre/right alignment and
  stretches spaces on justified lines except the last line of a segment. Older
  documents can still carry the bounded `data-indent` block property (24 px per
  step); it is parsed, laid out, exported, and sanitized as before, but the
  editor no longer creates one, and `Shift+Tab` only takes a step off it on an
  ordinary paragraph line that has no text indentation to remove (a legacy
  indent on a list item is left alone). Lists keep `depth` for nesting.
  `Tab` types four spaces at the caret, nests a list item, and inserts a tab in
  a code block. A selection gets one tab stop at the start of every line it
  touches, the way a code editor indents a block of text: four spaces in a
  paragraph (one per hard-break line), a tab in a code block, and a nesting
  level for a list item. `Shift+Tab` removes one tab stop from every selected
  line, takes back a tab typed immediately before the caret, or outdents a
  list; it never deletes the selected text. A selection that ends exactly at
  the start of a line leaves that line alone. The Align popover sets only
  alignment. Code blocks and images are outside paragraph alignment.
- Enter inside a heading ends the heading: the text before the break keeps its
  heading style, and the line the caret lands on is an ordinary paragraph, so
  writing a title continues in Normal text instead of another heading. Enter at
  the very start of a heading does not break it: it opens an ordinary empty line
  above, so the heading can be moved down whole. `Shift+Enter` is still a hard
  break inside the heading. This is rich-text behavior only; Markdown source
  lines are plain blocks and keep their markers.
- A block's vertical position never depends on its own text. Paragraphs are one
  body line apart, and a blank paragraph keeps the gap above it and drops only
  the gap it would leave below, so it is exactly one line tall. The caret Enter
  moves onto a new line must be where the first typed character paints, and it
  must not move when that character arrives: do not skip the gap above a blank
  line in `layoutPass`, or the line drops a whole paragraph gap as typing starts.
  Each Enter therefore adds exactly one body line of space.
- Markdown line shortcuts work in the rendered editor: typing `- ` at the start
  of a block starts a bullet item, `# `, `## `, or `### ` starts Heading 1 to 3,
  and `--- ` turns the block into a divider and opens a paragraph below it. The
  space that completes the marker triggers the rule and both it and the marker
  are consumed, so the caret continues in the new style and text after it stays
  in the converted block (a divider takes the whole line, so that text continues
  in the paragraph beneath it). The rules run on typed input only and only at the
  very start of a line: a marker elsewhere, a code block, pasted text, and
  Markdown source keep the literal characters.
- The library metadata index stores each document's `paper_width` in pixels.
  The editor applies it before the first layout. Dragging either border
  resizes both edges around the centre; the workspace bounds the drag and leaves
  a small gap at the edge of the screen. Widths near the 900 px default snap back
  to it with a short magnetic hold and an accent grip line; the snap drops the
  stored preference so the page follows the stylesheet again. Touch-only screens
  hide the grips.
- Edits go through `DocEditor.commit()`, which snapshots undo state, re-lays out,
  and repaints. Do not mutate `blocks` in place.
- A soft wrap shares one offset between the end of a line and the start of the
  next. `lineHint` records which side a click or a vertical move chose; commits
  clear it, so typing a space at the wrap keeps the caret on the line above.
- A code line carries a synthetic fragment and its own offset range, so the same
  caret, click, and selection code works in `<pre>` blocks. Trailing spaces at a
  line end are painted for the caret but left out of alignment, as the browser
  hangs them. Rich text uses `<br>` for hard breaks. Code blocks keep literal
  newlines, with the first one wrapped in a `<span>` when it begins the block
  so HTML parsers preserve it through saving, loading, and pasting.
- The hidden `<textarea>` only captures keystrokes, IME, and clipboard events; its
  value is cleared after every event.
- A modal dialog that closes has to leave the editor able to take typing again.
  Chrome restores focus when a dialog closes without restoring the editing state,
  and can drop focus on the page body instead, so keys arrive and nothing is
  written until the page is reloaded. `DocEditor.focusEditor` nudge-blurs an
  already-active textarea for that reason, and both dialogs' `close` events call
  `restoreEditorFocus`, which takes focus back one task later from the page body
  or from that textarea, and from nowhere else. `test/app-check.mjs` checks
  typing after each way out of both dialogs with real key events, because
  `Input.insertText` bypasses the browser path that breaks.
- Copy writes the selection's plain text plus the selected blocks as semantic
  HTML; cut writes the same and then deletes. Paste prefers the HTML flavor and
  reduces it in `assets/doc/clipboard.js` to what the editor can represent:
  headings, paragraphs, lists, quotes, code blocks, tables, inline marks, links,
  and embedded bitmap images. Inline styles other editors use for bold, italic,
  underline, strike-through, and alignment become the same semantic marks and
  bounded `data-align`; scripts, styles, forms, media, remote images, unknown
  attributes, and unsafe URL schemes are dropped before parsing, and paste
  never fetches anything. A `<br>` that sits between block elements is treated
  as another editor's paragraph separator, not as a hard break inside a line.
  A pasted plain paragraph joins the line at the caret run by run, while a
  heading, list, quote, or code block is inserted as its own block and splits
  the line there. A code block takes the pasted text as plain lines, and
  Markdown mode pastes and copies plain text only.
- Page Up and Page Down move the caret one screen and scroll the page by the same
  distance, so the caret keeps its place and the next keystroke stays there. When
  the jump would pass the document, the caret goes to its very first or very last
  character and the paper scrolls to its edge, matching what a native text field
  does. `Ctrl+Home`/`Ctrl+End` always go to those edges, and Shift extends. The
  keys are handled by the editor because the focused textarea would otherwise
  scroll the page and leave the caret behind. The jump is measured from
  `window.innerHeight` minus the caret margin in `view.js`.
- The caret slides to a new position over 80 ms when a cursor gesture places it
  (keys, clicks, drags): `app.css` transitions `left` and `top`, and
  `view.js`'s `setCaret` pins `transition-property: none` for moves that must
  land immediately. Typing, undo/redo, relayout, and the viewport jumps above
  reach `sync()` without `animateCaret`, so they snap; the next gesture restores
  the slide. `prefers-reduced-motion` removes it. A selection hides the caret,
  so collapsing one shows it at the new spot without a slide.
- Double-click selects the word under the pointer. A third click in the same
  gesture selects the writer's line instead, the way a native text field does:
  the text between hard breaks (the whole block when it has none), including the
  hard break after it, so typing over the selection replaces the line instead of
  leaving an empty one. The line is selected whole even when it wraps on the
  paper. A fourth quick click selects the whole document, the same as `Ctrl+A`;
  a picture has no line, so the third click leaves its selection alone.
- Focus mode hides the editor's bar and asks the browser for fullscreen, from
  the document menu (or `Ctrl+Shift+F`). The header stays in the DOM because its
  menu button is the way out: CSS takes it out of the flow, hides the start and
  the toolbar, and lets the paper fill the viewport. Leaving fullscreen leaves
  focus mode, and Escape leaves both.
- Markdown mode, the next item in the document menu (or `Ctrl+Shift+M`), turns
  the paper into editable Markdown source without adding a second editing
  surface. It is a view over the stored document: while it is on the editor
  holds one paragraph block per source line (blocks carry `source: true`, one
  unmarked run, painted by the source style in `layout.js` and
  `.doc-line.is-source`), with image blocks unchanged between the lines.
  Entering converts rich blocks to source. Leaving, saving, and exporting parse
  edited source with `assets/doc/markdown.js`. The editor sends sanitized HTML
  through the JSON API, and the server writes portable Markdown to disk.
  The editing dialect is line-per-block: one line is one
  paragraph, a blank line is an empty paragraph (so intentional line breaks
  survive leaving and re-entering the mode), `#`..`###`, `>`, list markers,
  `---` (a divider) and fences are understood, and inline marks, links,
  underline and hard breaks are inline Markdown. Content Markdown cannot express (alignment, legacy indent,
  empty paragraphs) rides a documented serialized-HTML escape hatch; images stay
  real image blocks and are never written into the source as base64 or urls, and
  only the accepted HTML shapes are parsed, so a stored document still cannot
  reach the network. A table is the one rich block made of several source lines:
  Markdown mode shows the header row, `| --- | --- |`, and one line per body row,
  and consecutive pipe rows are read back as one table. A table whose cells the
  pipe form cannot carry exactly (a cell with leading/trailing spaces, a code
  span holding a hard break) falls back to one serialized-HTML line instead, so
  the conversion stays lossless. The file on disk is always a portable GFM pipe
  table written by `src/markdown.rs`. Both modes offer Heading 1 to 3,
  and nothing above three:
  the sanitizer turns an older document's `h4` into an `h3`. Toolbar actions in
  the mode edit the source text directly
  through `assets/doc/markdown-edit.js`; `DocEditor.setSourceMode` gates the
  rich commands off so they can never rewrite a source line as a styled block.
  The mode is per-visit (off after a reload) and is never stored with the
  document. The mode keeps the rich blocks and undo and redo stacks in a
  snapshot. An unchanged round trip restores them exactly. Markdown edits have
  their own undo steps while in source mode and become a single rich-text undo
  step on exit when the parsed document changed.
- The link dialog (`Ctrl+K`) opens at a caret or with text selected. At a bare
  caret it inserts the chosen document title, heading, or typed web address as
  the link label. Selected text and existing link labels keep their wording.
  The list shows recent documents, filters by title as the writer types,
  and links the chosen page as a root-relative
  `/doc/<id>`. Clicking a document row or pressing Enter links the page. Its
  right arrow (or Right on the selected result) loads that document on demand
  and lists its headings in order, using the same anchors as the editor.
  Choosing a heading adds its fragment to the link. Left or Escape returns to
  the document results and restores the search position. The listing is read once
  when the dialog opens, like `Ctrl+O`, and filtered locally, so typing sends no
  request; the current document is left out. A root-relative target keeps
  working on any host or port the library is served from, the store's sanitizer
  passes it, and Markdown mode carries it.
- Clicking or tapping a rich-text link opens its destination, Open, and Edit
  controls. The toolbar link button also offers them at a linked caret.
  The popover reads a Grapho page's title on demand from its protected
  `/api/documents/{id}/title` route. Open follows a Grapho page in the same
  tab after flushing pending edits. Back restores the reading position after
  layout using the source history entry. External web links and Ctrl+click
  open in a new tab.
- Heading anchors are derived, never stored: `model.js`'s `headingAnchors` slugs
  each heading's text (accents folded, lowercase, punctuation and whitespace runs
  to one hyphen, capped at 80 characters), gives repeats "-2", "-3" suffixes in
  document order, and calls a heading with no letters "section". Right-clicking
  a heading or using the keyboard's context menu from a heading offers
  "Copy link to heading". If the word has spelling suggestions, the copy action
  appears alongside them. It copies the absolute `/doc/<id>#<anchor>` URL.
  On a plain-http origin, where the Clipboard API is unavailable, the old
  selection-and-copy path is the fallback.
  Opening such a link scrolls the heading below the sticky header and puts the
  caret in it, and a `hashchange` repeats the jump smoothly. The link dialog
  accepts and stores root-relative targets with a fragment. Anchors are absent
  from Markdown mode (its blocks are source lines, not headings), and neither the
  exported HTML nor the PDF carries them yet: that is the hook a TOC and export
  anchors would use.
- Spellcheck checks rich-text prose in US English. The document menu and
  Ctrl+Alt+S toggle it for the browser. The title uses native textarea
  spellcheck. The rich-text checker runs in a same-origin worker and loads the
  embedded dictionary only after there is text to check. After a pause in
  typing, it checks new or changed blocks and drops results for replaced blocks.
  The view paints spelling marks
  from the selection geometry. Right-click, tap, or a keyboard context menu
  at a misspelled word opens suggestions. A standalone Right Alt tap opens
  the context menu at the caret on release, so AltGr chords still type normally.
  Corrections preserve inline formatting and use ordinary undo.
  Add to dictionary saves a word in `spelling-words.json` in the data
  folder through the protected `/api/spelling/words` endpoint, in the list for
  the document's Space (General when it has none). The editor passes the
  document's Space and loads that list when starting spellcheck, so a word is
  accepted across the Space's documents and browsers and nowhere else. Code,
  URLs, and Markdown source are skipped. Assets under
  `assets/spellcheck/` include the original licenses
  for Typo.js (BSD-3-Clause) and the SCOWL en_US dictionary (2020.12.07).
- Known gaps: screen readers get the painted text but not a
  text-editing surface, printing the editor prints the painted page, image and
  paper resizing need a pointer, turning an animated GIF keeps only its first
  frame, and HTML or Markdown exports put free-positioned images back into the
  text flow. Markdown mode is a view, not a Markdown file: its lines are one
  paragraph each (a blank line is an empty paragraph, not Markdown's paragraph
  grouping), and alignment, indentation, underline, hard breaks and empty
  paragraphs show up in the source as small HTML snippets when they carry
  attributes Markdown cannot express.
  Its link dialog creates http, https, mailto, and root-relative Grapho page
  links; other relative and fragment links already stored in a document
  round-trip unchanged. An inline toolbar toggle does nothing (rather than
  nesting markers) when the caret sits inside an existing emphasis or code span.
  Tables hold inline text only: no merged cells, pictures, nested tables, or
  column widths to drag, and the first row is always the header because that is
  what a GFM pipe table has. The grid is bounded at 12 columns and 500 rows
  (`TABLE_COLUMNS_LIMIT`/`TABLE_ROWS_LIMIT` in `model.js`); a wider or taller
  pasted grid is cropped to that shape when it enters the editor. Spellcheck
  skips table cells.
- PDF export (`assets/doc/pdf.js`) lays the document out again at an A4 content
  width, so its line breaks can differ from the paper on screen. It writes the
  file itself and uses the standard PDF fonts (Times and Courier), so do not add
  a PDF library or embed fonts. Fragment widths come from the layout and become
  PDF horizontal scaling, which keeps lines aligned without Literata. Only
  WinAnsi characters survive; anything else becomes `?`.

## Invariants

These should not be casually changed:

- The store sanitizes both incoming API HTML and HTML rendered from disk.
  The allowlist in `store.rs` is the trust boundary.
- The API carries images as bitmap data URLs. The store writes their bytes
  to local attachments and uses relative paths in Markdown. Opening a document
  resolves only its own attachments.
- Markdown mode is an editing view. Saving and exporting go through
  `documentBlocks()`, which parses the source back
  before the payload is built; source lines never contain images, and the
  source parser only accepts the documented HTML escape shapes (no `img`, no
  remote URLs), so a document still cannot make the browser fetch anything. The
  mode is per-visit and is never written into a document.
- Formatting uses semantic tags in the API and Markdown on disk. Bounded
  `data-align` and `data-indent` use safe HTML in Markdown. The index carries
  the bounded image attributes. The sanitizer validates both, and CSP forbids
  inline styles.
- Tables are a block of inline cells, and the store's allowlist is the only
  trust boundary for them: `table`, `thead`, `tbody`, `tr`, `th`, `td` carry no
  attributes, a cell holds only the inline tags the editor writes, and the first
  row is the header. `src/markdown.rs` writes a GFM pipe table when the cells can
  be written as inline Markdown and keeps the canonical serialized HTML as a raw
  block otherwise; reading either form produces the same canonical HTML. In
  Markdown mode a table is several consecutive pipe lines (header, delimiter,
  then body rows) that parse back into one rich block; a table the pipe form
  cannot carry exactly keeps the one-line HTML escape shape. Rows end at the
  first line that is not a pipe row, so keep any new block syntax from starting
  with a pipe-and-outer-pipe row unless it really is a table.
- `parseDocument` and `serializeDocument` round-trip the API HTML.
  `src/markdown.rs` round-trips that content through the data folder.
- Clipboard HTML is untrusted input. Copy writes semantic HTML; paste reduces it
  in `assets/doc/clipboard.js` to the tags and bounded attributes the editor can
  write, plus the inline styles other editors use for bold, italic, underline,
  strike-through, and alignment, which become the same semantic model. Scripts,
  styles, forms, media, remote images, unsafe URL schemes, and unknown attributes
  are dropped before parsing. Paste must never touch the network, and every
  pasted document still has to pass the store sanitizer unchanged.
- The CSP, frame denial, no-referrer policy, and same-origin mutation check are
  part of the app. Do not loosen them for convenience. The version page is the
  only response allowed `connect-src https://api.github.com`, for its update
  check; nothing else may reach an outside origin.
- The server binds to loopback by default and has no TLS. Password login is
  optional; keep the startup warnings honest about what is and is not protected.
- The password exists only as an Argon2id hash from `GRAPHO_PASSWORD_HASH` or
  `GRAPHO_PASSWORD_HASH_FILE`. Never accept, store, or log a plaintext password,
  and never write the hash into the data directory.
- Session tokens are 32 random bytes, live in memory, and travel only in the
  `HttpOnly`, `SameSite=Strict` cookie. Never put one in a URL, in `localStorage`,
  or in the document store, and never make the cookie readable from JavaScript.
- Every browser route that reads or changes a document is registered on the
  protected router in `api.rs`. The peer router has its own Space credential.
  The public routes are `/login`, `/api/session`,
  `/api/health`, `/version`, `/oauth/google/callback`, and `/assets/*`; a new
  public route needs a reason. The Google callback is public because a
  `SameSite=Strict` cookie is not sent on a redirect from accounts.google.com;
  its single-use `state` value is the credential.
- Argon2 runs on a blocking thread behind a single permit, failed logins are
  throttled per client address, and authenticated responses are `no-store` with
  `Vary: Cookie`. Keep all three when touching the login code. The pause is
  checked, the password verified, and the failure recorded under that one permit,
  so a burst of concurrent attempts cannot outrun the window; an earlier check may
  answer a paused client sooner, but must never let anything be verified. The
  address is the connection's peer, never `X-Forwarded-For`, which a client can
  write with a new value on every guess; the router is therefore served with
  connect info. Pauses are per address so one client cannot lock out the owner,
  which means a distributed attacker, or one presenting many IPv6 addresses, is
  bounded per address rather than overall: that is why the 12-character minimum
  stays. The address table is capped, so a
  server reachable from many addresses cannot grow it without bound. Sessions and
  the failure counter are in memory on purpose: a restart signs everyone out and
  clears a login pause.
- Login redirects carry the destination in `next` as one encoded query value. The
  browser only follows it when it is a path on this server (`/login.js`
  `nextPath()`); do not turn it into an open redirect.
- Writes go through the temporary-file-and-replace path in `store.rs`. Do not
  introduce a database or write directly to a live document file.
- Space folder checks are on-demand only: the library listing calls
  `Store::refresh_watched_spaces`, which reads each watched folder at most once
  per `WATCH_INTERVAL`; a manual reload may run any time. There is no timer,
  watcher, or background task, and a filename the index knows is never re-added.
- Extension switches are server state, not browser state: enabled extensions
  live in `extensions.json` in the data folder and change only through
  `/api/extensions`. Never keep them in `localStorage` or in a session. The
  store's write lock keeps two clients changing different extensions from
  losing each other's switch.
- The data folder is chosen by the rules in `settings.rs`: `GRAPHO_DATA_DIR`
  first, then the folder saved on the Storage page, then `./data` when it holds
  documents, then the per-user default. The Storage page must not overrule the
  environment.
- Changing the main folder copies the documents stored there before the switch
  and leaves the previous folder's files in place. A target can be empty or hold
  the store's own copies, which makes choosing the previous folder again work.
- `/storage` and its API routes stay on the protected router because they reveal
  filesystem paths and change where documents are written. The settings file is
  written outside the data directory it describes.
- Free space is best effort (`disk.rs`). When the platform or the folder cannot
  answer, hide the numbers instead of guessing or failing the page.
- Backup copies go through the worker in `backup.rs`, never through a request
  handler. A save must be acknowledged after the primary folder's write, no
  matter how slow a connector is.
- Removing a backup connector never deletes the copies already in its folder. A
  failed copy is shown on the Storage page and retried on the next save, never by
  a timer or polling loop.
- A backup folder must not overlap the data folder, be a connector already, or
  hold documents from another library; the same "refuse, do not merge" rule as
  moving the data folder applies.
- The settings file holds `data_dir` and `backups`. Every write is a
  read-modify-write under the app state's settings lock so two rare actions
  cannot lose each other, and the folder is written outside the data directory.
- SSH backups run the system `sftp` client; do not link an SSH crate. No
  password, private key, or passphrase is ever accepted or stored, and the client
  must stay non-interactive (`BatchMode=yes`) with host keys accepted on first
  use and refused when they change (`StrictHostKeyChecking=accept-new`).
- The sftp script is built only from validated fields. Remote paths reject quotes
  and newlines, host and user are restricted to plain name characters, and local
  files are bare names read from a staging folder, never quoted
  paths with spaces.
- An SSH connector is remembered only after the remote listing and the seed both
  succeed; a failed add leaves no connector and no inherited key material behind.
- Google Drive uses the OAuth client the user creates in their own Cloud project,
  and only the `drive.file` scope. Never request full Drive access, and never ship
  a client id as if it belonged to the installation.
- The OAuth client secret and refresh token live only in `secrets.json` beside the
  settings file (owner-only where the platform allows), never in `config.json`,
  never in the data folder, and never in a document. Removing the connector
  deletes them.
- The OAuth start route requires a loopback `Host` (Google only redirects to a
  loopback IP literal), and the callback is public, single-use, and bounded to ten
  minutes by its `state` value. Do not add a second public route for this flow.
- Drive calls run on a blocking thread off the request path and report their
  failure; a failed copy is retried by the next save, never by a timer or a
  polling loop, and the browser never talks to Google for a backup.

## Releases

A pushed `v<version>` tag runs `.github/workflows/release.yml`. The tag must
match `Cargo.toml`. The workflow builds Linux, macOS, and Windows binaries,
adds `.deb`/`.rpm` packages, and writes `SHA256SUMS.txt`. After publishing it
also refreshes the apt repository and the container image through the reusable
workflows in `.github/workflows/`.

The `cross` job adds armv7 Linux, riscv64 Linux, and x86_64 FreeBSD builds using
a pinned build of cross-rs. Those cross-compiled binaries are not executed in CI.
FreeBSD uses Rust 1.89 because its cross image is Ubuntu 20.04 with glibc 2.31,
which cannot run build scripts from newer toolchains.

riscv64 needs `-C target-feature=+crt-static`: `riscv64gc-unknown-linux-musl` is
the only musl target whose prebuilt standard library is built for dynamic linking
(`rustc --print cfg` reports no `crt-static` feature for it), so without the flag
its binary fails the static check the other musl builds pass. `release.yml` sets
`CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_RUSTFLAGS` for that one matrix entry;
a build of it was run under qemu-riscv64 to confirm it starts and serves
`/api/health`.

Signing uses repository secrets:

- `GPG_PRIVATE_KEY`: ASCII-armored private signing key.
- `GPG_PASSPHRASE`: its passphrase, if it has one.

The workflow signs every archive, package, and `SHA256SUMS.txt` with armored
detached `.asc` signatures and uploads `release-signing-key.asc`. It fails
before publishing when `GPG_PRIVATE_KEY` is missing. Keep the private key out of
the repository and logs.

### Distribution

Installers come from the same tagged release, so the asset names, archive
layout, and checksums in `packaging/` must match `release.yml`. Every channel
needs anonymous HTTPS downloads: nothing can be published while the repository
is private.

- `packaging/homebrew/Formula/grapho.rb` is the tap formula. Copy it to
  `Formula/grapho.rb` in `igor-couto/homebrew-grapho` and replace the three
  `sha256` placeholders with the `grapho` lines from that tag's
  `SHA256SUMS.txt`.
- `packaging/scoop/bucket/grapho.json` is the Scoop manifest. Copy it to
  `bucket/grapho.json` in `igor-couto/scoop-grapho` and update the two `hash`
  values and `extract_dir` names. `extract_dir` must match the top-level folder
  inside the Windows zip, which is `grapho-<version>-windows-<arch>`.
- `packaging/winget/manifests/i/IgorCouto/Grapho/<version>/` holds the three
  manifests submitted to `microsoft/winget-pkgs`; the directory path must match
  the package identifier. `winget validate --manifest <dir>` checks them
  locally. Installer hashes are uppercase hex, and each architecture needs its
  own `NestedInstallerFiles` path because the zip folder name contains the
  version.
- `packaging/chocolatey/` holds the nuspec and `tools/chocolateyinstall.ps1`;
  `choco pack grapho.nuspec` builds `grapho.<version>.nupkg`. Nothing is bundled:
  the script downloads the release zip, verifies its SHA256, and shims the
  binary inside the zip's top-level folder. Pushing to community.chocolatey.org
  needs a verified account and an API key, and the package goes through human
  moderation. The `iconUrl` must be a CDN URL, not raw.githubusercontent.com
  (a moderation requirement); pin jsDelivr to the release tag, e.g.
  `https://cdn.jsdelivr.net/gh/igor-couto/grapho@v<version>/assets/favicon.svg`.
- `.github/workflows/apt.yml` builds the apt repository from a release's `.deb`
  files and deploys it to GitHub Pages, which must be enabled with "GitHub
  Actions" as the source. `release.yml` calls it after publishing, and
  `workflow_dispatch` backfills a tag. It signs `InRelease` with the same
  `GPG_PRIVATE_KEY` as the release, indexes with `dpkg-scanpackages` and
  `apt-ftparchive`, and serves `packaging/apt/index.html` as the landing page.
  The published source is `https://igor-couto.github.io/grapho stable main`.
- `packaging/aur/` holds the AUR recipe for the prebuilt binaries, published as
  `grapho-bin`; pacman installs the package that `makepkg` builds from it, and
  the AUR hosts no binaries itself. `PKGBUILD` and `.SRCINFO` must stay in step:
  after any change, regenerate `.SRCINFO` with `makepkg --printsrcinfo`. Both
  `sha256sums_*` entries must match that release's Linux tarballs, and the
  `package()` paths depend on the tarball's `grapho-<version>-linux-<arch>`
  folder name.
- `.github/workflows/image.yml` publishes `ghcr.io/igor-couto/grapho` with
  `linux/amd64`, `linux/arm64`, and `linux/arm/v7` manifests merged into one tag
  per release, plus `latest` for tags without a prerelease suffix. Each image is
  assembled from the release's static binary using
  `packaging/docker/Dockerfile`, so there is no compilation and no emulation.
  The GHCR package is private after the first push and has to be made public
  once in its package settings.

The Windows builds link the C runtime statically (`RUSTFLAGS:
-C target-feature=+crt-static` in `release.yml`), so the binary imports only
DLLs that Windows itself ships and no VC++ redistributable is needed. CI
compiles Windows with the same flag, so a broken static link fails on a pull
request instead of on a release tag. To check a release, list the binary's
imports: `VCRUNTIME140.dll` must not appear. The 0.1.0 Windows binaries predate
this and did need the redistributable.

## Checks

Run these before calling a change done:

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

`docker build -t grapho .` builds a static musl binary on scratch. UID 65534
needs writable `/data`, `/config` and `/tmp`. The Compose volumes have fixed
names. A project name alone does not isolate a test from real documents.

`node --check assets/home.js`, `node --check assets/editor.js`,
`node --check assets/login.js`, `node --check assets/menu.js`,
`node --check assets/quick-open.js`, `node --check assets/storage.js`, and
`node --check assets/theme.js` are useful syntax checks when Node is available;
Node is not a runtime dependency.

The editor's caret, selection, and writing behavior is checked in a real
browser. These tests need Node 22+ and a local Chrome or Chromium, but no npm
packages:

```bash
node --test test/editing-regressions.mjs "test/*.test.mjs"  # writing, selection, Unicode, undo and redo
node test/run.mjs          # editor geometry, typing, Markdown source, undo, PDF
node test/app-check.mjs    # real server: sanitizer, save, mouse, reload
node test/app-check.mjs --dialogue # protected editor, phone gestures, recovery, imports and game ZIP
node test/app-check.mjs --history  # protected synthetic library, all editors and themes
node test/app-check.mjs --portable # two synthetic servers, browser round trip and conflicts
node test/app-check.mjs --sync # archive round trip, pairing, phone edits and conflict review
node test/sync-spaces.mjs # 45-document project, dictionary-only pairing, two pairs and folder recovery
node test/sync-desktop-offline.mjs # stop desktop, edit on peer, restart, verify automatic sync and Dialogue ZIP
node test/sync-divergence.mjs # offline branches, all conflict choices, restore and history convergence
node test/sync-network.mjs # two protected servers, failure injection, bytes and save latency
node test/sync-docker.mjs  # build, pair, replace both containers and sync an offline edit
cargo test --release repeated_image_edits -- --nocapture  # local save cost and disk growth
```

`test/app-check.mjs` uses the debug binary; run `cargo build` first. Both
scripts find Chrome themselves and accept `CHROME_PATH` (and `GRAPHO_BIN`) when
needed. `node test/run.mjs --screenshot` writes `test/artifacts/editor.png`,
which is ignored.

For UI changes, start the app and check the real browser flow at least once:

1. Create a document, type, wait for "Saved", reload, and confirm the content.
2. Go back to the library and confirm search, rename, and delete still work.
3. Export HTML and PDF and check that the title and body are present.
4. Try a narrow mobile viewport and confirm there is no horizontal overflow.
5. Watch the console for errors or CSP violations.
6. With `GRAPHO_PASSWORD_HASH` set, sign in, check the wrong-password message,
   confirm the editor and library work, and sign out from the library menu.

On a Windows GNU toolchain, make sure MinGW's `bin` directory (with `dlltool.exe`
and `ld.exe`) is on `PATH`. With the MSVC toolchain, install the Visual Studio C++
build tools.

The default server address is `127.0.0.1:25265`. The port spells `BLANK` on a
phone keypad and is unassigned, so it should not collide with common dev servers.
Do not start a second server on that port while one is running.

Set `GRAPHO_DIALOGUE_DIR` to a folder containing two or more playable JSON files
and an optional game profile to include that project in the Dialogue browser
round trip. Only disposable test servers receive these imports.

The desktop-offline test uses two protected loopback servers and temporary
folders. It runs with built-in fixtures by default. To rehearse with game data,
set `GRAPHO_DIALOGUE_DIR` to a folder of playable JSON files and optionally
`GRAPHO_DIALOGUE_PROFILE` if the profile is outside that folder. Inputs are
read only and the ZIP is checked in memory. The 30 named saves run back to
back without advancing the clock. Set `GRAPHO_BIN` to test an installed build.

## Housekeeping

- Do not modify or delete user documents in `data/`; it is gitignored and not a
  fixture directory. Remove any test documents you create.
- Do not commit, amend, or push unless the user asks.
- Avoid giant refactors and unrelated formatting changes. Keep the diff focused.
- If a change makes the app heavier or adds UI, explain why it is worth it.
