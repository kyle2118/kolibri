# Kolibri

A fast, minimal desktop HTTP client. No accounts, no login, no cloud, no AI,
no workspaces, and **no variables**: every URL, header, param and body is sent
exactly as you typed it (`{{token}}` goes out as the literal text `{{token}}`).

## Features

- **Sidebar** with folders and requests
  - Drag folders to reorder them; drag requests to reorder or move them to another folder
  - Double-click (or right-click → Rename, or F2) to rename a folder or request
  - Hover a folder and click **+** to add a request; right-click for Duplicate / Delete
  - Right-click a folder → **Export folder** saves it (with subfolders) as a Postman
    Collection v2.1 file, which Kolibri, Postman, Insomnia and Bruno can import
- **Request editor**: method, URL, Send (Enter in the URL bar or Ctrl/Cmd+Enter),
  Params / Headers / Body tabs. Params and the URL query stay in sync.
- **cURL import**: paste a `curl ...` command into the URL bar to fill in method, URL,
  params, headers and body (values kept exactly as written; nothing is expanded).
  The **cURL** chip at the right end of the URL bar explains this on hover and selects the
  URL when clicked, so the paste replaces it. A confirmation shows what was filled in.
- **Copy as cURL**: right-click a request, click the terminal icon above Send, or press
  Ctrl/Cmd+Shift+C. The command matches what Send sends (enabled headers only, final URL).
- **Beautify** formats a JSON body (Ctrl/Cmd+B) with 4-space indents; Tab in the body editor inserts 4 spaces too. Key order and numbers are preserved exactly.
- **Response**: a big color-coded status code with time and size, and a sparkline of the
  request's last 20 response times (hover for each send and min/avg/max); while a request is sending,
  the Kolibri hummingbird darts back and forth. Then: highlighted body (JSON pretty-printed), headers, Copy.
  - Find in the body (Ctrl/Cmd+F; Enter / Shift+Enter for next / previous match). When a
    response is shown, Ctrl/Cmd+Shift+F searches requests instead.
  - Fold JSON objects and arrays with the arrows in the gutter, or Collapse all / Expand all.
  - Save the body to a file, byte for byte as received.
- **History** (bar at the bottom, or Ctrl/Cmd+Y): every request sent this session, newest
  first, with status, time, size and age. Filter by method, URL or status. Click an entry
  to see its cURL command, copy it, open the request as it was sent in a new tab, or go to
  the original request. History is kept in memory only and clears when Kolibri quits.
- **Themes** (sliders button above Send): pick one of 9 themes, each with a light and a
  dark version.
- **Load test**: send the current request N times, or for N seconds, with C parallel
  workers. Shows requests/sec, min/avg/p50/p90/p95/p99/max latency, status code counts and errors.

## Data

Everything is saved automatically to one JSON file:

| OS      | Path |
|---------|------|
| macOS   | `~/Library/Application Support/kolibri/collections.json` |
| Linux   | `~/.config/kolibri/collections.json` |
| Windows | `%APPDATA%\kolibri\collections.json` |

Set `KOLIBRI_DATA=/path/to/file.json` to use another file.

## Build

Requires Rust (stable).

```sh
cargo run --release          # run
cargo build --release        # binary at target/release/kolibri
cargo test                   # unit tests
```

On macOS, `scripts/bundle-macos.sh` builds `target/release/Kolibri.app` with the app
icon, which you can drag to `/Applications`.

Built with [egui/eframe](https://github.com/emilk/egui) (Metal, Vulkan or DirectX via wgpu) and
[ureq](https://github.com/algesten/ureq) (blocking HTTP on background threads,
rustls with the OS certificate store).

## Code layout

- `src/main.rs` window setup
- `src/theme.rs` design system: dark and light palettes, typography, spacing, sizes,
  radii, and the global egui style built from them
- `src/kit.rs` reusable components: vector icons, buttons, segmented tabs, badges,
  checkboxes, menu items, cards, callouts, empty states
- `src/app.rs` screens: sidebar, drag and drop, request editor, response, load test, dialogs
- `src/model.rs` data model, JSON persistence, URL/params syncing
- `src/curl.rs` parsing pasted curl commands
- `src/http.rs` building and sending requests, JSON beautify
- `src/loadtest.rs` load test workers and stats
- `src/highlight.rs` small JSON syntax highlighter
- `src/history.rs` send history (session only)
- `src/qa.rs` visual QA tour (development only, see below)
- `assets/` app icon: `new-logo.png` (transparent bird artwork). Generated from it by
  `scripts/make-icons.py`: `kolibri.icns` (macOS bundle: the bird on a light rounded square),
  `icon-512.png` (same icon, embedded for the window/Dock), `icon-64.png` (sidebar logo, bird only)
- `assets/fonts/` Inter and JetBrains Mono (Latin, Latin Extended, Cyrillic), both under the
  SIL Open Font License (`Inter-OFL.txt`, `JetBrainsMono-OFL.txt`)
- `scripts/bundle-macos.sh` builds the macOS `.app` bundle

## Design

Colors, fonts and sizes live only in `src/theme.rs`; screens use semantic names
(`bg_surface`, `text_muted`, `accent`, `space::MD`, `size::CONTROL`, ...) and the
components in `src/kit.rs`. Kolibri starts in dark mode; the sun/moon button above
Send switches themes, and the choice is saved with your folders and requests.
Themes (`theme::SCHEMES`) are a background, text and accent color per mode; the
rest of the palette is derived from them, and status/method colors stay the same.

## Visual QA

A scripted screenshot tour checks every major screen in both themes and at several
window sizes. It runs against a local mock API with demo data and never touches your
saved requests:

```sh
KOLIBRI_DATA=/tmp/kolibri-qa.json KOLIBRI_SHOTS=/tmp/kolibri-shots cargo run --features qa
```

PNG screenshots are written to the `KOLIBRI_SHOTS` folder, then the app quits.
