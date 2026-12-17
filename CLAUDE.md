# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

Kolibri: a fast, minimal desktop HTTP client in Rust (eframe/egui 0.37, immediate mode, wgpu renderer (Metal on macOS: smoother 120 Hz frame pacing than glow/OpenGL); ureq 3 for HTTP).
Product rules that shape the code:
- No accounts, cloud, AI or workspaces.
- **No variables.** Every URL, header, param and body is sent exactly as typed (`{{token}}` goes out literally). The only URL change ever made is percent-encoding bytes that are illegal in a URL (`http::escape_illegal`).
- User-facing wording: Kolibri has **folders**, never "collections". "Collection" only appears when referring to Postman files (import/export).

## Commands

```sh
cargo run --release                 # run
cargo build                         # quick compile check
cargo test                          # all unit tests
cargo test <filter>                 # e.g. `cargo test viewer`, `cargo test curl`, `cargo test postman`
cargo clippy --all-targets --features qa
sh scripts/bundle-macos.sh          # builds target/release/Kolibri.app (release build + icon)
```

- After a change the user wants to try, rebuild the bundle. The user runs `Kolibri.app` and must quit the old instance (⌘Q) to see changes.
- Visual QA tour (slow, several minutes; renders every major screen in both themes and writes PNGs, then quits):
  `KOLIBRI_DATA=/tmp/kolibri-qa.json KOLIBRI_SHOTS=/tmp/kolibri-shots cargo run --features qa`
  Steps are defined in `src/qa.rs`. It uses demo data and a local mock API and never touches the user's data file.
- Regenerate icons from `assets/new-logo.png` (needs Pillow):
  `python3 scripts/make-icons.py assets/new-logo.png assets && iconutil -c icns assets/kolibri.iconset -o assets/kolibri.icns && rm -r assets/kolibri.iconset`

## Working conventions

- **Do not run `cargo fmt`.** The code is not rustfmt-formatted (there is no rustfmt.toml), so it would rewrite many unrelated files. Match the surrounding style by hand.
- **Keep testing proportional.** For a small, contained feature, run only the targeted test (`cargo test <filter>`) or a compile check. Don't run the full suite or the QA tour unless the change touches shared code or the user asks.
- The user commits and pushes themselves. Don't commit unless asked.

## Architecture

All state lives in `App` (`src/app.rs`, the largest file). Each frame, `App::draw` runs these in order:
1. `qa::tick` (only with the `qa` feature)
2. `store.fix_tabs()`
3. `poll_inflight()`
4. `shortcuts()`
5. the sidebar panel, then the central panel (tab bar, request editor, response area)
6. modals
7. clipboard output and the toast

Sidebar order matters for shortcuts: the sidebar is drawn before the main area, so it gets the first chance to consume a key. For example, ⌘F goes to the sidebar search only when no response body is shown (`response_body_shown()`), otherwise to find-in-response.

- **Mutation goes through `Action`.** UI code collects `Action`s (the sidebar tree returns them in `TreeOut`) and applies them after drawing with `App::apply`. This avoids borrowing `self.store` mutably while iterating it. Saving is debounced: `touch()` marks the store dirty, and `draw` saves after 400ms.
- **Data model (`src/model.rs`).** `Store` holds:
  - `folders`: a nested tree; `Folder.folders` are subfolders, shown above the folder's requests.
  - `drafts`: requests that aren't in any folder.
  - `tabs`: open request ids.
  - `selected`: the active tab.
  - `light_mode`
  Folders are addressed by id for actions and by index path (`Vec<usize>`) internally (`folder_path`, `folder_at`, `walk`). It is persisted as one JSON file (`collections.json` in the OS config dir, or `KOLIBRI_DATA`). Every struct is `#[serde(default)]` for backward compatibility, and `normalize()` repairs loaded data. Keep the file name: renaming it would lose users' data.
- **Sending (`src/http.rs`).** `prepare(&Request) -> Prepared` is the single source of truth for what goes on the wire:
  - scheme defaulting and fragment dropping
  - enabled headers only
  - the default Content-Type
  Requests run on background threads, with results polled through channels (`inflight`). `src/loadtest.rs` reuses `Prepared` for N parallel workers. `HttpResponse.display` is the pretty-printed, truncated text shown to the user; `raw` is the exact bytes (used by "Save body").
- **cURL (`src/curl.rs`).**
  - `parse` imports a pasted curl command, without expanding anything. A Paste event in the URL bar is intercepted before the TextEdit sees it.
  - `to_curl` exports from `http::prepare`, so the copied command matches what Send sends.
  - The two are tested to round-trip.
- **Postman (`src/postman.rs`).** `import` reads v2.0/v2.1 collections into one top-level folder. Variables are substituted once at import, and inherited auth becomes plain headers or params. `export` writes a folder as v2.1, and is tested to round-trip through `import`.
- **Response viewer (`src/viewer.rs`).** Pure, unit-tested helpers. `app::body_view` caches the laid-out galley in `BodyView`/`BodyLayout` and only rebuilds it when the width, theme, folds, query or current match changes.
  - JSON fold regions from the pretty-printed lines (`folds`).
  - The visible text with collapsed placeholders, plus offset mapping (`visible`, `Visible::map`).
  - Find (`find`, `reveal_line`).
  - Splitting LayoutJob sections to restyle ranges (`overlay`).
  - Save-as file names (`file_name`).
- **History (`src/history.rs`).** `App::send` records a snapshot of the request and its `to_curl` command; `poll_inflight` sets the outcome, and marks sends no longer in flight as cancelled. It is session-only (not saved) and capped at 200 entries. The bottom bar/panel is drawn by `App::history_panel` before the sidebar, so it spans the full window width.
- **Design system.**
  - `src/theme.rs` is the only place for colors, fonts, spacing, sizes and radii. Screens use semantic names (`p.text_muted`, `space::MD`, `size::CONTROL`, `font::body()`).
  - `src/kit.rs` has the reusable widgets and all icons. Icons are vector paths in `paint_icon` on a 16×16 grid; add new ones to the `Icon` enum there.
  - `src/highlight.rs` builds the JSON-highlighted `LayoutJob`.
  - Themes: `theme::SCHEMES` lists (background, text, accent) for light and dark; `derive` builds full palettes from them. The active scheme is a global (`theme::scheme()`), so `palette_for` stays `&'static`; `set_scheme` rebuilds the egui styles. It is saved by name in `Store.color_scheme`.

## egui notes

eframe/egui 0.37 deprecations seen in this code base: use `Id::unique` (not `Id::new`), `ui.scope_id()` (not `ui.id()`), and `TextEdit::align(Align2)` (not `vertical_align`).

To place a widget at an exact rect without moving the layout cursor, use `ui.new_child(UiBuilder::new().max_rect(r))`. A bare `ui.put` inside a horizontal row moves the cursor back.

App-level tests drive frames with `ctx.run_ui(RawInput { events, .. })` via the `frame()` helper in `app.rs` tests. Call `textures_delta.clear()` on the output, or it panics on drop.
