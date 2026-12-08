use crate::curl;
use crate::highlight::json_job;
use crate::history::{self, History, Outcome};
use crate::http::{self, HttpResult};
use crate::kit::{self, seg, Icon};
use crate::loadtest;
use crate::model::{self, BodyKind, Folder, KeyValue, Method, Request, SearchHits, Store};
use crate::postman;
use crate::viewer;
use crate::theme::{self, font, mix, radius, size, space, Palette};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Galley, Id, Key,
    KeyboardShortcut, Label, Layout, Margin, Modifiers, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui,
};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "qa")]
#[path = "qa.rs"]
mod qa;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Folder(u64),
    Request(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReqTab {
    Params,
    Headers,
    Body,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RespTab {
    Body,
    Headers,
    LoadTest,
}

#[derive(Clone, Copy, Debug)]
enum DropTarget {
    /// Insert the dragged folder into `parent` (`None` = top level) before `index`.
    FolderAt { parent: Option<u64>, index: usize },
    /// Insert the dragged request into folder `folder` before `index`.
    RequestAt { folder: u64, index: usize },
    /// Append the dragged request, or nest the dragged folder, in folder `.0`.
    IntoFolder(u64),
}

/// A visible sidebar row, for drag-and-drop hit testing.
#[derive(Clone, Copy)]
enum RowRef {
    Folder {
        id: u64,
        parent: Option<u64>,
        index: usize,
    },
    Request {
        folder: u64,
        index: usize,
    },
}

/// Left padding added per nesting level in the sidebar.
const INDENT: f32 = 14.0;

/// What the sidebar tree collects while drawing.
#[derive(Default)]
struct TreeOut {
    /// Scroll this request's row into view.
    reveal: Option<u64>,
    rows: Vec<(Rect, RowRef)>,
    actions: Vec<Action>,
    commit: bool,
    cancel: bool,
}

struct Rename {
    item: Item,
    text: String,
    focus: bool,
}

struct ResponseView {
    result: HttpResult,
    body: BodyView,
}

impl ResponseView {
    fn new(result: HttpResult) -> Self {
        Self { result, body: BodyView::default() }
    }
}

/// Folding state and layout cache of one response body.
#[derive(Default)]
struct BodyView {
    /// Foldable JSON blocks (computed on first show).
    folds: Option<Vec<viewer::Fold>>,
    /// Opening lines of collapsed blocks.
    collapsed: HashSet<usize>,
    /// Bumped whenever `collapsed` changes.
    fold_gen: u64,
    /// Matches of the find query (query, byte ranges in the body).
    matches: Option<(String, Vec<Range<usize>>)>,
    layout: Option<BodyLayout>,
}

struct BodyLayout {
    width: f32,
    dark: bool,
    scheme: usize,
    fold_gen: u64,
    query: String,
    current: Option<usize>,
    visible: viewer::Visible,
    galley: Arc<Galley>,
}

/// Find-in-response state, shared by all responses.
#[derive(Default)]
struct Find {
    query: String,
    /// Index of the current match.
    current: usize,
    /// Scroll the current match into view (and unfold it) next frame.
    scroll: bool,
}

/// Stop counting matches after this many.
const MAX_MATCHES: usize = 10_000;

#[derive(Clone, Copy)]
enum Mark {
    Placeholder,
    Match,
    Current,
}

enum Action {
    /// Open the request in a tab (or switch to its tab).
    Select(u64),
    /// New request in no folder, in a new tab.
    NewDraft,
    CloseTab(u64),
    /// Move a draft into a folder: (request, folder).
    SaveDraft(u64, u64),
    /// No folders yet: make one and save the draft in it.
    NewFolderAndSave(u64),
    Toggle(u64),
    StartRename(Item),
    NewRequest(u64),
    /// New folder inside the given folder (`None` = top level).
    NewFolder(Option<u64>),
    CollapseAll,
    ImportPostman,
    /// Save a folder as a Postman collection file.
    ExportFolder(u64),
    Duplicate(u64),
    /// Put the request on the clipboard as a curl command.
    CopyCurl(u64),
    /// Open a request as it was sent (history entry `seq`) in a new draft tab.
    OpenFromHistory(u64),
    AskDelete(Item),
}

pub struct App {
    store: Store,
    path: PathBuf,
    dirty: bool,
    last_edit: Instant,
    notice: Option<String>,

    agent: ureq::Agent,
    inflight: HashMap<u64, (Instant, Receiver<HttpResult>)>,
    responses: HashMap<u64, ResponseView>,
    loads: HashMap<u64, loadtest::Run>,
    load_cfg: loadtest::Config,
    load_cache: Option<(Instant, u64, loadtest::Summary)>,

    req_tab: ReqTab,
    resp_tab: RespTab,
    rename: Option<Rename>,
    /// Put the cursor in the URL bar on the next frame (new drafts).
    focus_url: bool,
    /// Put the cursor in the draft name field on the next frame (F2 on a draft).
    focus_draft_name: bool,
    /// Request whose sidebar row should be scrolled into view next frame.
    reveal: Option<u64>,
    /// Sidebar search text (not saved).
    search: String,
    drag: Option<Item>,
    confirm_delete: Option<Item>,
    beautify_err: Option<String>,
    curl_err: Option<String>,
    /// Summary shown after a pasted cURL command filled in the request.
    curl_ok: Option<String>,
    /// Text to put on the clipboard this frame.
    clipboard: Option<String>,
    /// Short message at the bottom of the window ("Copied as cURL") and when it appeared.
    toast: Option<(String, Instant)>,
    find: Find,
    /// Requests sent this session (not saved).
    history: History,
    history_open: bool,
    history_filter: String,
    /// History entry shown expanded (its `seq`).
    history_sel: Option<u64>,
    logo: Option<egui::TextureHandle>,

    #[cfg(feature = "qa")]
    qa: Option<qa::Tour>,
}

/// Minimum width of the Send button.
const SEND_W: f32 = 116.0;

/// Platform-appropriate shortcut label, e.g. "⌘↵" on macOS, "Ctrl+↵" elsewhere.
/// Spaces the Tab key inserts in the body editor (and Beautify indents with).
const TAB: &str = "    ";

/// Turns Tab presses in the multiline editor `id` into 4 spaces, replacing
/// the selection. egui would insert a tab character, which only looks like
/// 4 spaces and is sent as a tab. Shift+Tab (outdent) is left to egui.
fn soft_tab(ui: &Ui, id: Id, text: &mut String) -> bool {
    if !ui.memory(|m| m.has_focus(id)) {
        return false;
    }
    let tabs = ui.input_mut(|i| {
        let before = i.events.len();
        i.events.retain(|e| {
            !matches!(e, egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. }
                if !modifiers.shift && !modifiers.alt && !modifiers.command)
        });
        before - i.events.len()
    });
    if tabs == 0 {
        return false;
    }
    let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
    let n = text.chars().count();
    let end = egui::text::CCursor::new(n);
    let [a, b] = state.cursor.char_range().map_or([end, end], |r| r.sorted_cursors());
    let byte = |c: egui::text::CCursor| {
        text.char_indices().nth(c.index.0).map_or(text.len(), |(i, _)| i)
    };
    let (start, stop) = (byte(a), byte(b));
    let insert = TAB.repeat(tabs);
    text.replace_range(start..stop, &insert);
    let at = egui::text::CCursor::new(a.index.0.min(n) + insert.len());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(at)));
    state.store(ui.ctx(), id);
    true
}

/// Width of the "cURL" hint chip inside the URL bar.
const CURL_CHIP_W: f32 = 62.0;

/// What a pasted curl command filled in, e.g. "POST, 2 headers, 1 param and a JSON body."
fn curl_summary(req: &Request) -> String {
    let count = |v: &[KeyValue]| v.iter().filter(|kv| !kv.key.is_empty()).count();
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut parts: Vec<String> = Vec::new();
    let (h, q) = (count(&req.headers), count(&req.params));
    if q > 0 {
        parts.push(plural(q, "param"));
    }
    if h > 0 {
        parts.push(plural(h, "header"));
    }
    if !req.body.trim().is_empty() {
        parts.push("a body".into());
    }
    let Some(last) = parts.pop() else {
        return format!("Set the method ({}) and URL.", req.method.as_str());
    };
    let list = if parts.is_empty() {
        last
    } else {
        format!("{} and {last}", parts.join(", "))
    };
    format!("Set the method ({}), URL, {list}.", req.method.as_str())
}

fn shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// Short method label for the narrow sidebar column.
fn method_short(m: Method) -> &'static str {
    match m {
        Method::DELETE => "DEL",
        Method::OPTIONS => "OPT",
        other => other.as_str(),
    }
}

fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn fmt_dur(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.2} ms")
    } else if ms < 10_000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-64.png")).ok()?;
    let img = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    Some(ctx.load_texture("kolibri-logo", img, egui::TextureOptions::LINEAR))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        let path = model::data_path();
        let (store, notice) = model::load(&path);
        theme::set_scheme(&cc.egui_ctx, theme::scheme_index(&store.color_scheme));
        cc.egui_ctx.set_theme(if store.light_mode {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        });
        #[allow(unused_mut)]
        let mut app = Self::with_store(store, path, notice);
        app.logo = load_logo(&cc.egui_ctx);
        // Scroll the sidebar to the request that was open last time.
        app.reveal = app.store.selected;
        #[cfg(feature = "qa")]
        {
            app.qa = qa::Tour::from_env(&mut app);
        }
        app
    }

    fn with_store(store: Store, path: PathBuf, notice: Option<String>) -> Self {
        Self {
            store,
            path,
            dirty: false,
            last_edit: Instant::now(),
            notice,
            agent: http::new_agent(4),
            inflight: HashMap::new(),
            responses: HashMap::new(),
            loads: HashMap::new(),
            load_cfg: loadtest::Config::default(),
            load_cache: None,
            req_tab: ReqTab::Params,
            resp_tab: RespTab::Body,
            rename: None,
            focus_url: false,
            focus_draft_name: false,
            reveal: None,
            search: String::new(),
            drag: None,
            confirm_delete: None,
            beautify_err: None,
            curl_err: None,
            curl_ok: None,
            clipboard: None,
            toast: None,
            find: Find::default(),
            history: History::default(),
            history_open: false,
            history_filter: String::new(),
            history_sel: None,
            logo: None,
            #[cfg(feature = "qa")]
            qa: None,
        }
    }

    /// Ask for a Postman collection file and add its folders and requests.
    fn import_postman(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import Postman collection")
            .add_filter("Postman collection", &["json"])
            .pick_file()
        else {
            return;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                self.notice = Some(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        let result = postman::import(&text, &mut self.store);
        self.apply_import(result);
    }

    fn export_folder(&mut self, fid: u64) {
        let Some(folder) = self.store.folder(fid) else { return };
        let safe: String = folder
            .name
            .chars()
            .map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' })
            .collect();
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export folder")
            .add_filter("Postman collection", &["json"])
            .set_file_name(format!("{}.postman_collection.json", safe.trim()))
            .save_file()
        else {
            return;
        };
        let n = folder.count_requests();
        let msg = match std::fs::write(&path, postman::export(folder)) {
            Ok(()) => format!("Exported {n} request{}", if n == 1 { "" } else { "s" }),
            Err(e) => format!("Could not export: {e}"),
        };
        self.toast = Some((msg, Instant::now()));
    }

    fn apply_import(&mut self, result: Result<postman::Imported, String>) {
        match result {
            Ok(imported) => {
                let first = imported.folder.requests.first().map(|r| r.id);
                self.store.folders.push(imported.folder);
                if let Some(id) = first {
                    self.open_tab(id);
                }
                self.notice = match imported.warnings.as_slice() {
                    [] => None,
                    [one] => Some(format!("Imported {} requests. {one}", imported.requests)),
                    [one, rest @ ..] => Some(format!(
                        "Imported {} requests. {one} (+{} more notes)",
                        imported.requests,
                        rest.len()
                    )),
                };
                self.touch();
            }
            Err(e) => self.notice = Some(format!("Postman import failed: {e}")),
        }
    }

    /// Switch between dark and light mode and remember the choice.
    fn set_dark(&mut self, ctx: &egui::Context, dark: bool) {
        self.store.light_mode = !dark;
        ctx.set_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        self.touch();
    }

    /// Switch to theme `i` (index into `theme::SCHEMES`) and remember it.
    fn set_scheme(&mut self, ctx: &egui::Context, i: usize) {
        theme::set_scheme(ctx, i);
        self.store.color_scheme =
            if i == 0 { String::new() } else { theme::SCHEMES[i].0.to_owned() };
        self.touch();
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.last_edit = Instant::now();
    }

    fn save_now(&mut self) {
        match model::save(&self.path, &self.store) {
            Ok(()) => self.dirty = false,
            Err(e) => {
                self.notice = Some(format!("Could not save {}: {e}", self.path.display()));
                self.dirty = false; // don't spin; next edit retries
            }
        }
    }

    // ------------------------------------------------------------------ sending

    fn send(&mut self, ctx: &egui::Context, id: u64) {
        let Some(req) = self.store.find_request(id).cloned() else {
            return;
        };
        self.history.start(&req);
        let (tx, rx) = channel();
        let agent = self.agent.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = http::send(&agent, &req);
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.inflight.insert(id, (Instant::now(), rx));
        if self.resp_tab == RespTab::LoadTest {
            self.resp_tab = RespTab::Body;
        }
    }

    fn poll_inflight(&mut self) {
        let inflight = &self.inflight;
        self.history.cancel_missing(|id| inflight.contains_key(&id));
        let mut done = Vec::new();
        for (id, (_, rx)) in &self.inflight {
            match rx.try_recv() {
                Ok(r) => done.push((*id, Some(r))),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => done.push((*id, None)),
                Err(_) => {}
            }
        }
        for (id, r) in done {
            self.inflight.remove(&id);
            let result = r.unwrap_or_else(|| Err("Request thread stopped unexpectedly".into()));
            self.history.finish(
                id,
                match &result {
                    Ok(r) => Outcome::Done {
                        status: r.status,
                        reason: r.reason.clone(),
                        elapsed: r.elapsed,
                        size: r.size,
                    },
                    Err(e) => Outcome::Failed(e.clone()),
                },
            );
            self.responses.insert(
                id,
                ResponseView::new(result),
            );
        }
    }

    // ------------------------------------------------------------------ actions

    fn apply(&mut self, a: Action) {
        match a {
            Action::Select(id) => self.open_tab(id),
            Action::NewDraft => {
                let id = self.store.new_id();
                self.store.drafts.push(Request {
                    id,
                    name: "Untitled request".into(),
                    ..Default::default()
                });
                self.open_tab(id);
                self.focus_url = true;
            }
            Action::CloseTab(id) => self.close_tab(id),
            Action::NewFolderAndSave(rid) => {
                let fid = self.store.new_id();
                self.store.folders.push(Folder {
                    id: fid,
                    name: "My requests".into(),
                    ..Default::default()
                });
                self.apply(Action::SaveDraft(rid, fid));
            }
            Action::SaveDraft(id, folder) => {
                if self.store.save_draft(id, folder) {
                    self.reveal(id);
                    self.touch();
                }
            }
            Action::Toggle(fid) => {
                if let Some(f) = self.store.folder_mut(fid) {
                    f.expanded ^= true;
                    self.touch();
                }
            }
            Action::CollapseAll => {
                self.store.collapse_all();
                self.touch();
            }
            Action::StartRename(item) => {
                let text = match item {
                    Item::Folder(id) => self.store.folder(id).map(|f| f.name.clone()),
                    Item::Request(id) => self.store.find_request(id).map(|r| r.name.clone()),
                };
                if let Some(text) = text {
                    self.rename = Some(Rename {
                        item,
                        text,
                        focus: true,
                    });
                }
            }
            Action::NewFolder(parent) => {
                let id = self.store.new_id();
                let folder = Folder {
                    id,
                    name: "New folder".into(),
                    ..Default::default()
                };
                match parent.and_then(|pid| self.store.folder_mut(pid)) {
                    Some(p) => {
                        p.expanded = true;
                        p.folders.push(folder);
                    }
                    None => self.store.folders.push(folder),
                }
                self.rename = Some(Rename {
                    item: Item::Folder(id),
                    text: "New folder".into(),
                    focus: true,
                });
                self.touch();
            }
            Action::ImportPostman => self.import_postman(),
            Action::ExportFolder(fid) => self.export_folder(fid),
            Action::NewRequest(fid) => {
                let id = self.store.new_id();
                let Some(f) = self.store.folder_mut(fid) else {
                    return;
                };
                f.expanded = true;
                f.requests.push(Request {
                    id,
                    name: "New request".into(),
                    ..Default::default()
                });
                self.open_tab(id);
                self.rename = Some(Rename {
                    item: Item::Request(id),
                    text: "New request".into(),
                    focus: true,
                });
                self.touch();
            }
            Action::CopyCurl(rid) => {
                let Some(req) = self.store.find_request(rid) else { return };
                let msg = match curl::to_curl(req) {
                    Ok(cmd) => {
                        self.clipboard = Some(cmd);
                        "Copied as cURL".to_owned()
                    }
                    Err(e) => format!("Can't copy as cURL: {e}"),
                };
                self.toast = Some((msg, Instant::now()));
            }
            Action::OpenFromHistory(seq) => {
                let Some(e) = self.history.get(seq) else { return };
                let id = self.store.new_id();
                let mut req = e.request.clone();
                req.id = id;
                self.store.drafts.push(req);
                self.open_tab(id);
                self.touch();
            }
            Action::Duplicate(rid) => {
                let Some((fid, ri)) = self.store.locate_request(rid) else {
                    return;
                };
                let id = self.store.new_id();
                let Some(f) = self.store.folder_mut(fid) else {
                    return;
                };
                let mut copy = f.requests[ri].clone();
                copy.id = id;
                copy.name.push_str(" copy");
                f.requests.insert(ri + 1, copy);
                self.open_tab(id);
                self.touch();
            }
            Action::AskDelete(item) => self.confirm_delete = Some(item),
        }
    }

    fn commit_rename(&mut self) {
        let Some(r) = self.rename.take() else { return };
        let name = r.text.trim().to_owned();
        if name.is_empty() {
            return;
        }
        match r.item {
            Item::Folder(id) => {
                if let Some(f) = self.store.folder_mut(id) {
                    f.name = name;
                }
            }
            Item::Request(id) => {
                if let Some(req) = self.store.find_request_mut(id) {
                    req.name = name;
                }
            }
        }
        self.touch();
    }

    fn delete(&mut self, item: Item) {
        match item {
            Item::Folder(id) => {
                if let Some((_, _, f)) = self.store.take_folder(id) {
                    for rid in f.request_ids() {
                        self.forget_request(rid);
                    }
                }
            }
            Item::Request(id) => {
                if let Some((fid, ri)) = self.store.locate_request(id) {
                    if let Some(f) = self.store.folder_mut(fid) {
                        f.requests.remove(ri);
                    }
                } else {
                    self.store.drafts.retain(|r| r.id != id);
                }
                self.forget_request(id);
            }
        }
        self.touch();
    }

    /// Show request `id` in a tab, opening one right after the active tab if needed.
    fn open_tab(&mut self, id: u64) {
        if !self.store.tabs.contains(&id) {
            let at = self
                .store
                .selected
                .and_then(|s| self.store.tabs.iter().position(|t| *t == s))
                .map_or(self.store.tabs.len(), |i| i + 1);
            self.store.tabs.insert(at, id);
        }
        if self.store.selected != Some(id) {
            self.beautify_err = None;
            self.curl_err = None;
            self.curl_ok = None;
        }
        self.store.selected = Some(id);
        self.reveal(id);
        self.touch();
    }

    /// Show request `id` in the sidebar: open its folders and scroll to its row.
    fn reveal(&mut self, id: u64) {
        if self.store.expand_to_request(id) {
            self.touch();
        }
        self.reveal = Some(id);
    }

    /// Close a tab. A draft with content asks first, since closing discards it.
    fn close_tab(&mut self, id: u64) {
        if let Some(d) = self.store.drafts.iter().find(|r| r.id == id) {
            let blank =
                d.url.is_empty() && d.body.is_empty() && d.headers.iter().all(KeyValue::is_blank);
            if blank {
                self.store.drafts.retain(|r| r.id != id);
            } else {
                self.confirm_delete = Some(Item::Request(id));
                return;
            }
        }
        self.forget_request(id);
        self.touch();
    }

    /// Drop the tab and the in-memory state of a request that was closed or deleted.
    /// The selection moves to the neighbouring tab.
    fn forget_request(&mut self, id: u64) {
        if !self.store.is_draft(id) && self.store.locate_request(id).is_some() {
            // Still saved in a folder: only the tab closes.
        } else {
            self.responses.remove(&id);
            self.loads.remove(&id);
            self.inflight.remove(&id);
        }
        if let Some(i) = self.store.tabs.iter().position(|t| *t == id) {
            self.store.tabs.remove(i);
            if self.store.selected == Some(id) {
                let next = self
                    .store
                    .tabs
                    .get(i)
                    .or(self.store.tabs.get(i.wrapping_sub(1)));
                self.store.selected = next.copied();
                if let Some(next) = self.store.selected {
                    self.reveal(next);
                }
            }
        } else if self.store.selected == Some(id) {
            self.store.selected = None;
        }
    }

    fn apply_drop(&mut self, item: Item, target: DropTarget) {
        match (item, target) {
            (Item::Folder(id), DropTarget::FolderAt { parent, mut index }) => {
                // Never into itself or one of its own subfolders.
                if parent.is_some_and(|p| self.store.is_within(p, id)) {
                    return;
                }
                let Some((from_parent, from, folder)) = self.store.take_folder(id) else {
                    return;
                };
                if from_parent == parent && index > from {
                    index -= 1;
                }
                let moved = from_parent != parent || index != from;
                let list = self
                    .store
                    .children_mut(parent)
                    .expect("parent checked above");
                list.insert(index.min(list.len()), folder);
                if moved {
                    self.touch();
                }
            }
            (Item::Folder(id), DropTarget::IntoFolder(dest)) => {
                if self.store.is_within(dest, id) || self.store.parent_of(id) == Some(Some(dest)) {
                    return;
                }
                let Some((_, _, folder)) = self.store.take_folder(id) else {
                    return;
                };
                let d = self
                    .store
                    .folder_mut(dest)
                    .expect("dest is outside the moved folder");
                d.expanded = true;
                d.folders.push(folder);
                self.touch();
            }
            (Item::Request(id), DropTarget::RequestAt { folder, mut index }) => {
                let Some((sf, si)) = self.store.locate_request(id) else {
                    return;
                };
                if sf == folder && (index == si || index == si + 1) {
                    return;
                }
                if self.store.folder(folder).is_none() {
                    return;
                }
                let r = self.store.folder_mut(sf).unwrap().requests.remove(si);
                if sf == folder && index > si {
                    index -= 1;
                }
                let dest = self.store.folder_mut(folder).unwrap();
                dest.expanded = true;
                dest.requests.insert(index.min(dest.requests.len()), r);
                self.touch();
            }
            (Item::Request(id), DropTarget::IntoFolder(folder)) => {
                let Some((sf, si)) = self.store.locate_request(id) else {
                    return;
                };
                if sf == folder || self.store.folder(folder).is_none() {
                    return;
                }
                let r = self.store.folder_mut(sf).unwrap().requests.remove(si);
                let dest = self.store.folder_mut(folder).unwrap();
                dest.expanded = true;
                dest.requests.push(r);
                self.touch();
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ sidebar

    fn sidebar(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let mut out = TreeOut::default();

        // Brand + primary sidebar actions.
        ui.horizontal(|ui| {
            ui.set_height(size::CONTROL);
            ui.spacing_mut().item_spacing.x = space::SM;
            if let Some(logo) = &self.logo {
                ui.add(egui::Image::new((logo.id(), vec2(20.0, 20.0))));
            }
            ui.label(RichText::new("Kolibri").font(font::title()).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::icon_button(ui, Icon::FolderPlus, "New folder").clicked() {
                    out.actions.push(Action::NewFolder(None));
                }
                if kit::icon_button(ui, Icon::Import, "Import Postman collection").clicked() {
                    out.actions.push(Action::ImportPostman);
                }
            });
        });
        ui.add_space(space::MD);
        if self.store.folders.is_empty() {
            self.search.clear();
        } else {
            // Search, with "collapse all" to its right.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                let w = ui.available_width() - size::CONTROL_SM - space::XS;
                ui.allocate_ui(vec2(w, size::CONTROL), |ui| self.search_field(ui));
                if kit::icon_button(ui, Icon::CollapseAll, "Collapse all folders").clicked() {
                    out.actions.push(Action::CollapseAll);
                }
            });
            ui.add_space(space::SM);
        }

        let hits = (!self.search.trim().is_empty()).then(|| self.store.search(&self.search));
        out.reveal = self.reveal.take();

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if hits.as_ref().is_some_and(|h| h.folders.is_empty()) {
                    ui.add_space(space::XL);
                    kit::empty_state(
                        ui,
                        Icon::Search,
                        "No matches",
                        "Nothing matches that name or URL.",
                        &[],
                    );
                } else if self.store.folders.is_empty() {
                    ui.add_space(space::XL);
                    kit::empty_state(
                        ui,
                        Icon::Folder,
                        "No folders",
                        "Create a folder to organize requests.",
                        &[],
                    );
                    ui.add_space(space::MD);
                    ui.vertical_centered(|ui| {
                        if ui
                            .add(kit::Button::secondary("New folder").icon(Icon::FolderPlus))
                            .clicked()
                        {
                            out.actions.push(Action::NewFolder(None));
                        }
                    });
                }
                let mut path = Vec::new();
                for fi in 0..self.store.folders.len() {
                    path.push(fi);
                    self.folder_tree(ui, &mut path, None, hits.as_ref(), &mut out);
                    path.pop();
                }
                ui.add_space(40.0);
            });

        if out.cancel {
            self.rename = None;
        } else if out.commit {
            self.commit_rename();
        }
        for a in out.actions {
            self.apply(a);
        }
        self.handle_drag(ui, &out.rows);
    }

    /// Search box above the tree. ⌘F / Ctrl+F focuses it, Esc clears it.
    /// True when the active request's response body is on screen.
    fn response_body_shown(&self) -> bool {
        let Some(id) = self.store.selected else { return false };
        self.resp_tab == RespTab::Body
            && !self.inflight.contains_key(&id)
            && self
                .responses
                .get(&id)
                .is_some_and(|v| v.result.as_ref().is_ok_and(|r| !r.display.is_empty()))
    }

    fn search_field(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let id = Id::unique("kolibri-sidebar-search");
        // ⌘⇧F always searches requests; ⌘F does unless a response body is
        // shown (then it finds in the response).
        let body_shown = self.response_body_shown();
        let wanted = ui.input_mut(|i| {
            i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::F))
                || (!body_shown
                    && i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F)))
        });
        if wanted {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), size::CONTROL), Sense::hover());
        let focused = ui.memory(|m| m.has_focus(id));
        ui.painter().rect(
            rect,
            CornerRadius::same(radius::MD),
            p.bg_surface,
            Stroke::new(1.0, if focused { p.accent } else { p.border }),
            StrokeKind::Inside,
        );
        kit::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0)),
            Icon::Search,
            p.text_faint,
        );
        let clear_w = if self.search.is_empty() { 0.0 } else { 26.0 };
        let field = Rect::from_min_max(
            pos2(rect.left() + 26.0, rect.top()),
            pos2(rect.right() - 4.0 - clear_w, rect.bottom()),
        );
        let te = ui.put(
            field,
            TextEdit::singleline(&mut self.search)
                .id(id)
                .frame(Frame::NONE)
                .hint_text("Search name or URL")
                .font(font::body())
                .desired_width(f32::INFINITY)
                .min_size(field.size())
                .align(Align2::LEFT_CENTER),
        );
        if !focused {
            te.clone()
                .on_hover_text(format!("Search requests ({})", shortcut("⇧F")));
        }
        if (te.has_focus() || te.lost_focus()) && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.search.clear();
        }
        if !self.search.is_empty() {
            let r = Rect::from_center_size(
                pos2(rect.right() - 4.0 - clear_w / 2.0, rect.center().y),
                vec2(20.0, 20.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r));
            if kit::icon_button_sized(&mut child, Icon::Close, "Clear search", 20.0).clicked() {
                self.search.clear();
            }
        }
    }

    /// Draw the folder at `path` (child indexes from the top level), then,
    /// if it is open, its subfolders and requests. With `hits`, only search
    /// matches (and the folders leading to them) are drawn, all opened.
    fn folder_tree(
        &mut self,
        ui: &mut Ui,
        path: &mut Vec<usize>,
        parent: Option<u64>,
        hits: Option<&SearchHits>,
        out: &mut TreeOut,
    ) {
        let p = theme::palette(ui);
        let index = *path.last().expect("path is never empty");
        let indent = (path.len() - 1) as f32 * INDENT;
        let Some(folder) = self.store.folder_at(path) else {
            return;
        };
        let fid = folder.id;
        if hits.is_some_and(|h| !h.folders.contains(&fid)) {
            return;
        }
        let expanded = folder.expanded || hits.is_some();
        let row = RowRef::Folder {
            id: fid,
            parent,
            index,
        };

        let renaming = matches!(&self.rename, Some(r) if r.item == Item::Folder(fid));
        if renaming {
            let (rect, c, x) = rename_row(ui, self.rename.as_mut().unwrap(), 26.0 + indent);
            out.commit |= c;
            out.cancel |= x;
            out.rows.push((rect, row));
        } else {
            let dragging_this = self.drag == Some(Item::Folder(fid));
            let resp = folder_row(ui, folder, expanded, indent, dragging_this);
            out.rows.push((resp.rect, row));
            if resp.clicked() {
                let (plus, sub) = folder_row_buttons(resp.rect);
                let at = resp.interact_pointer_pos();
                out.actions.push(if at.is_some_and(|p| plus.contains(p)) {
                    Action::NewRequest(fid)
                } else if at.is_some_and(|p| sub.contains(p)) {
                    Action::NewFolder(Some(fid))
                } else {
                    Action::Toggle(fid)
                });
            }
            if resp.double_clicked() {
                out.actions.push(Action::StartRename(Item::Folder(fid)));
            }
            if resp.drag_started() {
                self.drag = Some(Item::Folder(fid));
            }
            resp.context_menu(|ui| {
                if kit::menu_item(ui, Some(Icon::Plus), "New request", false).clicked() {
                    out.actions.push(Action::NewRequest(fid));
                    ui.close();
                }
                if kit::menu_item(ui, Some(Icon::FolderPlus), "New subfolder", false).clicked() {
                    out.actions.push(Action::NewFolder(Some(fid)));
                    ui.close();
                }
                if kit::menu_item(ui, Some(Icon::Pencil), "Rename", false).clicked() {
                    out.actions.push(Action::StartRename(Item::Folder(fid)));
                    ui.close();
                }
                if kit::menu_item(ui, Some(Icon::Export), "Export folder", false).clicked() {
                    out.actions.push(Action::ExportFolder(fid));
                    ui.close();
                }
                kit::menu_separator(ui);
                if kit::menu_item(ui, Some(Icon::Trash), "Delete folder", true).clicked() {
                    out.actions.push(Action::AskDelete(Item::Folder(fid)));
                    ui.close();
                }
            });
        }

        let folder = self.store.folder_at(path).unwrap();
        if !expanded {
            return;
        }
        for i in 0..folder.folders.len() {
            path.push(i);
            self.folder_tree(ui, path, Some(fid), hits, out);
            path.pop();
        }

        let folder = self.store.folder_at(path).unwrap();
        if hits.is_none() && folder.requests.is_empty() && folder.folders.is_empty() {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), size::ROW), Sense::hover());
            ui.painter().text(
                pos2(rect.left() + 34.0 + indent, rect.center().y),
                Align2::LEFT_CENTER,
                "No requests yet",
                font::small(),
                p.text_faint,
            );
        }
        for ri in 0..folder.requests.len() {
            let req = &self.store.folder_at(path).unwrap().requests[ri];
            let rid = req.id;
            if hits.is_some_and(|h| !h.requests.contains(&rid)) {
                continue;
            }
            let row = RowRef::Request {
                folder: fid,
                index: ri,
            };
            let renaming = matches!(&self.rename, Some(r) if r.item == Item::Request(rid));
            if renaming {
                let (rect, c, x) = rename_row(ui, self.rename.as_mut().unwrap(), 30.0 + indent);
                out.commit |= c;
                out.cancel |= x;
                out.rows.push((rect, row));
                continue;
            }
            let selected = self.store.selected == Some(rid);
            let busy = self.inflight.contains_key(&rid)
                || self.loads.get(&rid).is_some_and(|l| l.is_running());
            let resp = request_row(
                ui,
                req,
                indent,
                selected,
                busy,
                self.drag == Some(Item::Request(rid)),
            );
            out.rows.push((resp.rect, row));
            if out.reveal == Some(rid) {
                resp.scroll_to_me(None);
                out.reveal = None;
            }
            #[cfg(feature = "qa")]
            if path.as_slice() == [0] && ri == 0 {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(Id::unique("qa_first_request_row"), resp.rect));
            }
            if resp.clicked() {
                out.actions.push(Action::Select(rid));
            }
            if resp.double_clicked() {
                out.actions.push(Action::StartRename(Item::Request(rid)));
            }
            if resp.drag_started() {
                self.drag = Some(Item::Request(rid));
            }
            resp.context_menu(|ui| {
                if kit::menu_item(ui, Some(Icon::Pencil), "Rename", false).clicked() {
                    out.actions.push(Action::StartRename(Item::Request(rid)));
                    ui.close();
                }
                if kit::menu_item(ui, Some(Icon::Copy), "Duplicate", false).clicked() {
                    out.actions.push(Action::Duplicate(rid));
                    ui.close();
                }
                if kit::menu_item(ui, Some(Icon::Terminal), "Copy as cURL", false).clicked() {
                    out.actions.push(Action::CopyCurl(rid));
                    ui.close();
                }
                kit::menu_separator(ui);
                if kit::menu_item(ui, Some(Icon::Trash), "Delete request", true).clicked() {
                    out.actions.push(Action::AskDelete(Item::Request(rid)));
                    ui.close();
                }
            });
        }
        if path.len() == 1 {
            ui.add_space(space::XS);
        }
    }

    fn handle_drag(&mut self, ui: &mut Ui, rows: &[(Rect, RowRef)]) {
        let Some(item) = self.drag else { return };
        let p = theme::palette(ui);
        let ctx = ui.ctx().clone();
        let (pointer, released, down) = ctx.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.any_released(),
                i.pointer.primary_down(),
            )
        });
        let Some(pos) = pointer else {
            self.drag = None;
            return;
        };
        ctx.set_cursor_icon(CursorIcon::Grabbing);

        let accent = p.accent;
        let painter = ui.painter().clone();
        let line = |y: f32, x0: f32, x1: f32| {
            painter.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(2.0, accent));
            painter.circle_filled(pos2(x0, y), 3.0, accent);
        };
        let x0 = rows.first().map(|r| r.0.left()).unwrap_or(0.0);
        let x1 = rows.first().map(|r| r.0.right()).unwrap_or(0.0);

        let mut target = None;
        let hit = rows
            .iter()
            .find(|(r, _)| pos.y >= r.top() - 1.0 && pos.y <= r.bottom() + 1.0);
        let into = |rect: &Rect| {
            painter.rect(
                *rect,
                CornerRadius::same(radius::MD),
                p.tint(accent),
                Stroke::new(1.0, accent),
                StrokeKind::Inside,
            );
        };
        match item {
            Item::Folder(dragged) => match hit {
                // Not onto itself or anything inside it.
                Some((_, RowRef::Folder { id, .. })) if self.store.is_within(*id, dragged) => {}
                Some((rect, RowRef::Folder { id, parent, index })) => {
                    // Top edge: place before this folder; rest of the row: nest inside it.
                    if pos.y < rect.top() + rect.height() * 0.3 {
                        line(rect.top() - 1.0, rect.left() + 4.0, rect.right() - 4.0);
                        target = Some(DropTarget::FolderAt {
                            parent: *parent,
                            index: *index,
                        });
                    } else {
                        into(rect);
                        target = Some(DropTarget::IntoFolder(*id));
                    }
                }
                Some(_) => {}
                None => {
                    // Below everything: move to the end of the top level.
                    if let Some(last) = rows.last().filter(|(r, _)| pos.y > r.bottom()) {
                        line(last.0.bottom() + 1.0, x0 + 4.0, x1 - 4.0);
                        target = Some(DropTarget::FolderAt {
                            parent: None,
                            index: self.store.folders.len(),
                        });
                    }
                }
            },
            Item::Request(_) => match hit {
                Some((rect, RowRef::Request { folder, index })) => {
                    let before = pos.y < rect.center().y;
                    let y = if before {
                        rect.top() - 1.0
                    } else {
                        rect.bottom() + 1.0
                    };
                    line(y, rect.left() + 28.0, rect.right() - 4.0);
                    target = Some(DropTarget::RequestAt {
                        folder: *folder,
                        index: if before { *index } else { index + 1 },
                    });
                }
                Some((rect, RowRef::Folder { id, .. })) => {
                    into(rect);
                    target = Some(DropTarget::IntoFolder(*id));
                }
                None => {}
            },
        }

        // Floating chip under the cursor.
        let label = match item {
            Item::Folder(id) => self.store.folder(id).map(|f| f.name.clone()),
            Item::Request(id) => self.store.find_request(id).map(|r| r.name.clone()),
        };
        if let Some(label) = label {
            let lp = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                Id::unique("kolibri-drag"),
            ));
            let galley = lp.layout_no_wrap(label, font::label(), p.text);
            let rect = Rect::from_min_size(pos + vec2(14.0, 8.0), galley.size() + vec2(20.0, 12.0));
            lp.add(
                egui::Shadow {
                    offset: [0, 4],
                    blur: 12,
                    spread: 0,
                    color: p.shadow,
                }
                .as_shape(rect, CornerRadius::same(radius::MD)),
            );
            lp.rect(
                rect,
                CornerRadius::same(radius::MD),
                p.bg_elevated,
                Stroke::new(1.0, p.border_strong),
                StrokeKind::Inside,
            );
            lp.galley(rect.min + vec2(10.0, 6.0), galley, p.text);
        }

        if released || !down {
            if let Some(t) = target {
                self.apply_drop(item, t);
            }
            self.drag = None;
        }
    }

    // ------------------------------------------------------------------ main area

    /// Open requests as tabs, plus "+" for a new unsaved request.
    fn tab_bar(&mut self, ui: &mut Ui) -> Option<Action> {
        let p = theme::palette(ui);
        let mut action = None;
        let top = ui.cursor().top();
        ScrollArea::horizontal()
            .id_salt("kolibri-tabs")
            .auto_shrink([false, true])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for &id in &self.store.tabs {
                        let Some(req) = self.store.find_request(id) else {
                            continue;
                        };
                        let active = self.store.selected == Some(id);
                        let draft = self.store.is_draft(id);
                        let busy = self.inflight.contains_key(&id);
                        if let Some(a) = tab(ui, p, req, active, draft, busy) {
                            action = Some(a);
                        }
                    }
                    ui.add_space(space::XS);
                    let tip = format!("New request  {}", shortcut("N"));
                    if kit::icon_button(ui, Icon::Plus, &tip).clicked() {
                        action = Some(Action::NewDraft);
                    }
                });
            });
        // Baseline under the tabs.
        let y = ui.min_rect().bottom().max(top);
        ui.painter()
            .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
        action
    }

    fn main_area(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let ctx = ui.ctx().clone();
        if !self.store.tabs.is_empty() {
            if let Some(a) = self.tab_bar(ui) {
                self.apply(a);
            }
            ui.add_space(space::MD);
        }
        let Some(id) = self
            .store
            .selected
            .filter(|id| self.store.find_request(*id).is_some())
        else {
            self.no_selection(ui);
            return;
        };

        let mut send_now = ctx.input_mut(|i| {
            i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter))
        });
        let beautify_key = ctx
            .input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::B)));
        let mut cancel_send = false;
        let mut changed = false;
        let busy = self.inflight.contains_key(&id);

        // Drafts: where they can be saved (folder id, name, depth). Otherwise the folder path.
        let draft_targets = self.store.is_draft(id).then(|| self.store.folder_list());
        let folder_name = match self.store.locate_request(id) {
            Some((fid, _)) => self.store.folder_trail(fid).join(" / "),
            None => "Unsaved".to_owned(),
        };
        let mut dark = !self.store.light_mode;
        let mut theme_changed = false;
        let mut scheme = None;
        let mut header_action = None;
        let focus_name = std::mem::take(&mut self.focus_draft_name);
        let req = self.store.find_request_mut(id).unwrap();

        // Header: breadcrumb on the left, theme icon on the right (above Send).
        ui.horizontal(|ui| {
            ui.set_height(size::CONTROL);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                scheme = kit::theme_menu(ui);
                let toggle = kit::theme_toggle(ui, &mut dark);
                theme_changed = toggle.changed();
                let tip = format!("Copy as cURL ({})", shortcut("⇧C"));
                if kit::icon_button_sized(ui, Icon::Terminal, &tip, size::CONTROL).clicked() {
                    header_action = Some(Action::CopyCurl(id));
                }
                #[cfg(feature = "qa")]
                ui.ctx()
                    .data_mut(|d| d.insert_temp(Id::unique("qa_theme_toggle"), toggle.rect));
                if let Some(targets) = &draft_targets {
                    ui.add_space(space::SM);
                    let save = ui.add(kit::Button::primary("Save").icon(Icon::Check).small());
                    let save = save.on_hover_text("Save this request into a folder");
                    egui::Popup::menu(&save).width(240.0).show(|ui| {
                        if targets.is_empty()
                            && kit::menu_item(ui, Some(Icon::FolderPlus), "New folder", false)
                                .clicked()
                        {
                            header_action = Some(Action::NewFolderAndSave(id));
                        }
                        for (fid, name, depth) in targets {
                            ui.horizontal(|ui| {
                                ui.add_space(*depth as f32 * INDENT);
                                if kit::menu_item(ui, Some(Icon::Folder), name, false).clicked() {
                                    header_action = Some(Action::SaveDraft(id, *fid));
                                }
                            });
                        }
                    });
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let draft = draft_targets.is_some();
                    kit::icon(
                        ui,
                        if draft { Icon::Pencil } else { Icon::Folder },
                        size::ICON,
                        p.text_faint,
                    );
                    ui.label(
                        RichText::new(&folder_name)
                            .font(font::body())
                            .color(p.text_muted),
                    );
                    kit::icon(ui, Icon::ChevronRight, size::ICON_SM, p.text_faint);
                    if draft {
                        // Drafts aren't in the sidebar, so they're renamed here.
                        let name = ui.add(
                            TextEdit::singleline(&mut req.name)
                                .id(Id::unique("kolibri-draft-name"))
                                .frame(Frame::NONE)
                                .hint_text("Request name")
                                .font(font::title())
                                .align(Align2::LEFT_CENTER)
                                .min_size(vec2(0.0, size::CONTROL))
                                .desired_width(ui.available_width()),
                        );
                        if focus_name {
                            name.request_focus();
                        }
                        changed |= name.changed();
                    } else {
                        ui.add(
                            Label::new(RichText::new(&req.name).font(font::title()).color(p.text))
                                .truncate(),
                        );
                    }
                });
            });
        });
        ui.add_space(space::SM);

        // URL bar: [method ▾ | url .................] [Send ⌘↵]
        let url_id = Id::unique("kolibri-url-bar");
        ui.horizontal(|ui| {
            let h = size::CONTROL_LG;
            let send_w = SEND_W;
            let w = (ui.available_width() - send_w - space::SM).max(220.0);
            let (bar, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            let focused = ui.memory(|m| m.has_focus(url_id));
            ui.painter().rect(
                bar,
                CornerRadius::same(radius::LG),
                p.bg_surface,
                Stroke::new(1.0, if focused { p.accent } else { p.border_strong }),
                StrokeKind::Inside,
            );
            if focused {
                ui.painter().rect_stroke(
                    bar.expand(2.0),
                    CornerRadius::same(radius::LG + 2),
                    Stroke::new(2.0, p.accent.gamma_multiply(0.25)),
                    StrokeKind::Outside,
                );
            }

            // Method picker.
            let mrect = Rect::from_min_size(bar.min, vec2(100.0, h));
            let mresp = ui.interact(mrect, ui.scope_id().with("method_picker"), Sense::click());
            #[cfg(feature = "qa")]
            ui.ctx()
                .data_mut(|d| d.insert_temp(Id::unique("qa_method_picker"), mrect));
            if mresp.hovered() {
                ui.painter().rect_filled(
                    mrect.shrink(3.0),
                    CornerRadius::same(radius::MD),
                    p.bg_hover,
                );
            }
            ui.painter().text(
                pos2(mrect.left() + 14.0, mrect.center().y),
                Align2::LEFT_CENTER,
                req.method.as_str(),
                font::label(),
                p.method(req.method),
            );
            kit::paint_icon(
                ui.painter(),
                Rect::from_center_size(
                    pos2(mrect.right() - 16.0, mrect.center().y),
                    vec2(12.0, 12.0),
                ),
                Icon::ChevronDown,
                p.text_faint,
            );
            ui.painter().vline(
                mrect.right(),
                bar.y_range().shrink(8.0),
                Stroke::new(1.0, p.border_strong),
            );
            let mresp = mresp
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("HTTP method");
            egui::Popup::menu(&mresp).width(160.0).show(|ui| {
                for m in Method::ALL {
                    let (r, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), size::CONTROL),
                        Sense::click(),
                    );
                    if resp.hovered() {
                        ui.painter()
                            .rect_filled(r, CornerRadius::same(radius::MD), p.bg_hover);
                    }
                    ui.painter().text(
                        pos2(r.left() + 10.0, r.center().y),
                        Align2::LEFT_CENTER,
                        m.as_str(),
                        font::label(),
                        p.method(m),
                    );
                    if m == req.method {
                        kit::paint_icon(
                            ui.painter(),
                            Rect::from_center_size(
                                pos2(r.right() - 16.0, r.center().y),
                                vec2(14.0, 14.0),
                            ),
                            Icon::Check,
                            p.text_muted,
                        );
                    }
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && req.method != m {
                        req.method = m;
                        changed = true;
                    }
                }
            });

            // A pasted curl command replaces the whole request. Take the paste
            // event before the single-line editor sees it (it would turn
            // newlines into spaces and break line continuations).
            let mut pasted_curl = None;
            if focused {
                ui.input_mut(|i| {
                    if let Some(pos) = i
                        .events
                        .iter()
                        .position(|e| matches!(e, egui::Event::Paste(t) if curl::is_curl(t)))
                    {
                        if let egui::Event::Paste(t) = i.events.remove(pos) {
                            pasted_curl = Some(t);
                        }
                    }
                });
            }
            if let Some(cmd) = pasted_curl {
                match curl::parse(&cmd) {
                    Ok(imported) => {
                        imported.apply_to(req);
                        self.curl_err = None;
                        self.curl_ok = Some(curl_summary(req));
                        changed = true;
                    }
                    Err(e) => {
                        self.curl_err = Some(format!("cURL import failed: {e}"));
                        self.curl_ok = None;
                    }
                }
            }
            // "cURL" chip at the right end of the bar: tells people they can
            // paste a curl command here. Clicking it focuses the bar and
            // selects the URL so the paste replaces it.
            let chip = Rect::from_min_max(
                pos2(bar.right() - 6.0 - CURL_CHIP_W, bar.top() + 7.0),
                pos2(bar.right() - 6.0, bar.bottom() - 7.0),
            );
            let chip_resp = ui
                .interact(chip, ui.scope_id().with("curl_chip"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(format!(
                    "Import from cURL: copy a curl command (e.g. from browser dev tools \
                     → Copy as cURL) and paste it here with {}. Method, URL, params, \
                     headers and body are filled in.",
                    shortcut("V")
                ));
            let chip_hot = chip_resp.hovered();
            ui.painter().rect(
                chip,
                CornerRadius::same(radius::MD),
                if chip_hot { p.bg_hover } else { p.bg_surface },
                Stroke::new(1.0, if chip_hot { p.border_strong } else { p.border }),
                StrokeKind::Inside,
            );
            let chip_color = if chip_hot { p.text } else { p.text_muted };
            kit::paint_icon(
                ui.painter(),
                Rect::from_center_size(pos2(chip.left() + 13.0, chip.center().y), vec2(13.0, 13.0)),
                Icon::Import,
                chip_color,
            );
            ui.painter().text(
                pos2(chip.left() + 23.0, chip.center().y),
                Align2::LEFT_CENTER,
                "cURL",
                font::small_medium(),
                chip_color,
            );
            if chip_resp.clicked() {
                let mut state =
                    egui::text_edit::TextEditState::load(ui.ctx(), url_id).unwrap_or_default();
                let all = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(req.url.chars().count()),
                );
                state.cursor.set_char_range(Some(all));
                state.store(ui.ctx(), url_id);
                ui.memory_mut(|m| m.request_focus(url_id));
            }

            let trect = Rect::from_min_max(
                pos2(mrect.right() + 1.0, bar.top()),
                pos2(chip.left() - 4.0, bar.bottom()),
            );
            // In a child ui so the row's cursor stays after the whole bar
            // (ui.put would move it back and Send would cover the chip).
            let url = ui.new_child(egui::UiBuilder::new().max_rect(trect)).put(
                trect,
                TextEdit::singleline(&mut req.url)
                    .id(url_id)
                    .frame(Frame::NONE.inner_margin(Margin::symmetric(10, 0)))
                    .hint_text("https://api.example.com/resource   or paste a cURL command")
                    .font(font::mono())
                    .desired_width(f32::INFINITY)
                    .min_size(trect.size())
                    .align(Align2::LEFT_CENTER),
            );
            if std::mem::take(&mut self.focus_url) {
                url.request_focus();
            }
            let url = url.on_hover_text(format!(
                "Type a URL, or paste a cURL command ({}) to import a whole request",
                shortcut("V")
            ));
            if url.changed() {
                model::params_from_url(req);
                self.curl_err = None;
                self.curl_ok = None;
                changed = true;
            }
            if url.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                send_now = true;
            }

            // The action button glows in the accent color: softly at rest,
            // brighter on hover, and breathing while the request is in flight.
            let glow_slot = ui.painter().add(egui::Shape::Noop);
            if busy {
                let b = kit::Button::secondary("Cancel")
                    .icon(Icon::Stop)
                    .height(h)
                    .min_width(ui.available_width().max(send_w));
                let r = ui.add(b);
                if r.clicked() {
                    cancel_send = true;
                }
                let t = ui.input(|i| i.time);
                let breath = 0.5 + 0.5 * (t * std::f64::consts::TAU / 1.4).sin() as f32;
                kit::glow(ui, glow_slot, r.rect, p.accent, 0.15 + 0.6 * breath);
                ui.ctx().request_repaint();
            } else {
                let hint = shortcut("↵");
                let b = kit::Button::primary("Send")
                    .icon(Icon::Send)
                    .shortcut(&hint)
                    .height(h)
                    .min_width(ui.available_width().max(send_w));
                let r = ui.add(b).on_hover_text(format!("Send request ({hint})"));
                if r.clicked() {
                    send_now = true;
                }
                let lit = ui.ctx().animate_bool(r.id.with("glow"), r.hovered());
                let strength = if r.is_pointer_button_down_on() { 0.1 } else { 0.25 + 0.6 * lit };
                kit::glow(ui, glow_slot, r.rect, p.accent, strength);
            }
        });
        if let Some(e) = &self.curl_err {
            ui.add_space(space::SM);
            kit::callout(
                ui,
                p.danger,
                Icon::ErrorCircle,
                "Could not import cURL command",
                e.trim_start_matches("cURL import failed: "),
            );
        } else if let Some(msg) = &self.curl_ok {
            ui.add_space(space::SM);
            kit::callout(ui, p.success, Icon::Check, "Imported from cURL", msg);
        }
        ui.add_space(space::LG);

        // Response at the bottom (resizable), request editor fills the rest.
        let avail_h = ui.available_height();
        let mut start_load = false;
        let mut stop_load = false;
        let times = self.history.times(id, 20);
        egui::Panel::bottom("response_panel")
            .resizable(true)
            .default_size(avail_h * 0.55)
            .min_size(160.0)
            .max_size((avail_h - 150.0).max(160.0))
            .frame(Frame::NONE.inner_margin(Margin {
                top: space::MD as i8,
                bottom: space::MD as i8,
                ..Default::default()
            }))
            .show(ui, |ui| {
                ui.set_min_height(ui.available_height());
                response_area(
                    ui,
                    id,
                    &mut self.resp_tab,
                    &mut self.responses,
                    &self.inflight,
                    &self.loads,
                    &mut self.load_cfg,
                    &mut self.load_cache,
                    &mut start_load,
                    &mut stop_load,
                    &mut cancel_send,
                    &mut self.find,
                    &mut self.toast,
                    &req.url,
                    self.logo.as_ref().map(|t| t.id()),
                    &times,
                );
            });

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let np = req
                .params
                .iter()
                .filter(|p| p.enabled && !p.key.is_empty())
                .count();
            let nh = req
                .headers
                .iter()
                .filter(|p| p.enabled && !p.key.is_empty())
                .count();
            let nb = usize::from(req.body_kind != BodyKind::None && !req.body.is_empty());
            let mut do_beautify = beautify_key;
            ui.horizontal(|ui| {
                kit::segmented(
                    ui,
                    "req_tabs",
                    &mut self.req_tab,
                    &[
                        seg(ReqTab::Params, "Params", np),
                        seg(ReqTab::Headers, "Headers", nh),
                        seg(ReqTab::Body, "Body", nb),
                    ],
                );
                if self.req_tab == ReqTab::Body {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let enabled =
                            req.body_kind != BodyKind::None && !req.body.trim().is_empty();
                        let hint = shortcut("B");
                        let b = kit::Button::ghost("Beautify")
                            .icon(Icon::Braces)
                            .shortcut(&hint)
                            .enabled(enabled);
                        if ui.add(b).on_hover_text("Format the JSON body").clicked() {
                            do_beautify = true;
                        }
                        ui.add_space(space::XS);
                        changed |= kit::segmented(
                            ui,
                            "body_kind",
                            &mut req.body_kind,
                            &[
                                seg(BodyKind::None, "None", 0),
                                seg(BodyKind::Json, "JSON", 0),
                                seg(BodyKind::Text, "Text", 0),
                            ],
                        );
                    });
                }
            });
            ui.add_space(space::MD);
            match self.req_tab {
                ReqTab::Params => {
                    if kv_table(ui, "params", &mut req.params, "Key", "Value") {
                        model::url_from_params(req);
                        changed = true;
                    }
                }
                ReqTab::Headers => {
                    changed |= kv_table(ui, "headers", &mut req.headers, "Header", "Value");
                }
                ReqTab::Body => {
                    if do_beautify && req.body_kind != BodyKind::None && !req.body.trim().is_empty()
                    {
                        match http::beautify_json(&req.body) {
                            Ok(s) => {
                                if s != req.body {
                                    req.body = s;
                                    changed = true;
                                }
                                self.beautify_err = None;
                            }
                            Err(e) => self.beautify_err = Some(e),
                        }
                    }
                    if let Some(e) = &self.beautify_err {
                        kit::callout(ui, p.warning, Icon::Alert, "Could not beautify the body", e);
                        ui.add_space(space::SM);
                    }
                    if req.body_kind == BodyKind::None {
                        ui.add_space(space::XL);
                        kit::empty_state(
                            ui,
                            Icon::Braces,
                            "No body",
                            "This request is sent without a body. Choose JSON or Text to add one.",
                            &[],
                        );
                    } else {
                        let json = req.body_kind == BodyKind::Json;
                        let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                            let mut job =
                                json_job(text.as_str(), font::mono(), ui.visuals().dark_mode, json);
                            job.wrap.max_width = wrap;
                            ui.fonts_mut(|f| f.layout_job(job))
                        };
                        let h = (ui.available_height() - space::MD).max(60.0);
                        kit::card(p).inner_margin(Margin::same(0)).show(ui, |ui| {
                            ScrollArea::vertical()
                                .id_salt("body_scroll")
                                .max_height(h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let body_id = Id::unique("kolibri-body-editor");
                                    if soft_tab(ui, body_id, &mut req.body) {
                                        changed = true;
                                        self.beautify_err = None;
                                    }
                                    let r = ui.add(
                                        TextEdit::multiline(&mut req.body)
                                            .id(body_id)
                                            .code_editor()
                                            .frame(
                                                Frame::NONE
                                                    .inner_margin(Margin::same(space::MD as i8)),
                                            )
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(12)
                                            .min_size(vec2(0.0, h))
                                            .hint_text(if json {
                                                "{\n    \"key\": \"value\"\n}"
                                            } else {
                                                "Request body"
                                            })
                                            .layouter(&mut layouter),
                                    );
                                    if r.changed() {
                                        changed = true;
                                        self.beautify_err = None;
                                    }
                                });
                        });
                    }
                }
            }
        });

        if theme_changed {
            self.set_dark(&ctx, dark);
        }
        if let Some(i) = scheme {
            self.set_scheme(&ctx, i);
        }
        if changed {
            self.touch();
        }
        if let Some(a) = header_action {
            self.apply(a);
        }
        if cancel_send {
            self.inflight.remove(&id);
        }
        if send_now && !busy {
            self.send(&ctx, id);
        }
        if stop_load {
            if let Some(r) = self.loads.get(&id) {
                r.stop();
            }
        }
        if start_load {
            let req = self.store.find_request(id).unwrap();
            match http::prepare(req) {
                Ok(p) => {
                    self.loads.insert(
                        id,
                        loadtest::Run::start(p, self.load_cfg.clone(), ctx.clone()),
                    );
                    self.load_cache = None;
                }
                Err(e) => {
                    self.responses.insert(
                        id,
                        ResponseView::new(Err(e)),
                    );
                    self.resp_tab = RespTab::Body;
                }
            }
        }
    }

    /// Main area when no request is selected.
    fn no_selection(&mut self, ui: &mut Ui) {
        let first_folder = self.store.folders.first().map(|f| f.id);
        let mut action = None;
        // Same header position as on the request screen.
        let mut dark = !self.store.light_mode;
        let mut scheme = None;
        let toggled = ui
            .horizontal(|ui| {
                ui.set_height(size::CONTROL);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    scheme = kit::theme_menu(ui);
                    kit::theme_toggle(ui, &mut dark).changed()
                })
                .inner
            })
            .inner;
        let ctx = ui.ctx().clone();
        if toggled {
            self.set_dark(&ctx, dark);
        }
        if let Some(i) = scheme {
            self.set_scheme(&ctx, i);
        }
        ui.add_space((ui.available_height() * 0.28).max(space::XL));
        let (title, body) = if first_folder.is_some() {
            (
                "No request open",
                "Open a request from the sidebar, or start a new one.",
            )
        } else {
            (
                "Welcome to Kolibri",
                "Start a new request, or create a folder to collect them.",
            )
        };
        kit::empty_state(ui, Icon::Send, title, body, &[]);
        ui.add_space(space::LG);
        ui.vertical_centered(|ui| {
            // Center the button row by measuring it.
            ui.allocate_ui(vec2(260.0, size::CONTROL), |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(kit::Button::primary("New request").icon(Icon::Plus))
                        .on_hover_text(shortcut("N"))
                        .clicked()
                    {
                        action = Some(Action::NewDraft);
                    }
                    if ui
                        .add(kit::Button::secondary("New folder").icon(Icon::FolderPlus))
                        .clicked()
                    {
                        action = Some(Action::NewFolder(None));
                    }
                });
            });
        });
        if let Some(a) = action {
            self.apply(a);
        }
    }

    fn delete_modal(&mut self, ctx: &egui::Context) {
        let Some(item) = self.confirm_delete else {
            return;
        };
        let p = theme::palette_for(ctx.global_style().visuals.dark_mode);
        let (title, detail) = match item {
            Item::Folder(id) => match self.store.folder(id) {
                Some(f) => {
                    let plural = |n: usize, what: &str| {
                        format!("{n} {what}{}", if n == 1 { "" } else { "s" })
                    };
                    let contents: Vec<String> = [
                        (f.count_folders(), "subfolder"),
                        (f.count_requests(), "request"),
                    ]
                    .into_iter()
                    .filter(|(n, _)| *n > 0)
                    .map(|(n, w)| plural(n, w))
                    .collect();
                    (
                        format!("Delete folder “{}”?", f.name),
                        if contents.is_empty() {
                            "The folder is empty. This can't be undone.".to_owned()
                        } else {
                            format!(
                                "This also deletes its {}. This can't be undone.",
                                contents.join(" and ")
                            )
                        },
                    )
                }
                None => {
                    self.confirm_delete = None;
                    return;
                }
            },
            Item::Request(id) => match self.store.find_request(id) {
                Some(r) if self.store.is_draft(id) => (
                    format!("Discard unsaved request “{}”?", r.name),
                    "It isn't saved in any folder. This can't be undone.".to_owned(),
                ),
                Some(r) => (
                    format!("Delete request “{}”?", r.name),
                    "This can't be undone.".to_owned(),
                ),
                None => {
                    self.confirm_delete = None;
                    return;
                }
            },
        };
        let mut decision = None;
        let frame = Frame::new()
            .fill(p.bg_elevated)
            .stroke(Stroke::new(1.0, p.border_strong))
            .corner_radius(CornerRadius::same(radius::XL))
            .inner_margin(Margin::same(space::XL as i8))
            .shadow(egui::Shadow {
                offset: [0, 12],
                blur: 40,
                spread: 0,
                color: p.shadow,
            });
        let resp = egui::Modal::new(Id::unique("confirm_delete"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(if p.dark { 150 } else { 70 }))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.horizontal_top(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                    ui.painter().rect(
                        r,
                        CornerRadius::same(radius::LG),
                        p.tint(p.danger),
                        Stroke::new(1.0, p.tint_border(p.danger)),
                        StrokeKind::Inside,
                    );
                    kit::paint_icon(
                        ui.painter(),
                        Rect::from_center_size(r.center(), vec2(18.0, 18.0)),
                        Icon::Trash,
                        p.danger,
                    );
                    ui.add_space(space::XS);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = space::XS;
                        ui.add(
                            Label::new(RichText::new(&title).font(font::heading()).color(p.text))
                                .wrap(),
                        );
                        ui.add(
                            Label::new(
                                RichText::new(&detail)
                                    .font(font::body())
                                    .color(p.text_muted),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(space::XL);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(kit::Button::danger("Delete").min_width(84.0))
                        .clicked()
                        || ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        decision = Some(true);
                    }
                    if ui
                        .add(kit::Button::secondary("Cancel").min_width(84.0))
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
        if resp.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                self.confirm_delete = None;
                self.delete(item);
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }

    /// Small pill at the bottom center that fades out after a moment.
    /// History along the bottom of the window: a one-line bar showing the
    /// last send, which opens (click or ⌘Y) into the list of everything
    /// sent this session, newest first.
    fn history_panel(&mut self, ui: &mut Ui) {
        const BAR_H: f32 = 30.0;
        let p = theme::palette(ui);
        let frame = Frame::new().fill(p.bg_sidebar);
        if !self.history_open {
            egui::Panel::bottom("history_bar")
                .exact_size(BAR_H)
                .resizable(false)
                .frame(frame)
                .show(ui, |ui| {
                    if self.history_header(ui, BAR_H) {
                        self.history_open = true;
                    }
                });
            return;
        }
        let max_h = (ui.available_height() * 0.6).max(160.0);
        let mut act = None;
        egui::Panel::bottom("history_panel")
            .resizable(true)
            .default_size(260.0)
            .min_size(140.0)
            .max_size(max_h)
            .frame(frame)
            .show(ui, |ui| {
                if self.history_header(ui, BAR_H) {
                    self.history_open = false;
                }
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.min_rect().bottom(),
                    Stroke::new(1.0, p.border),
                );
                act = self.history_list(ui);
            });
        match act {
            Some(HistoryAct::Copy(text)) => {
                self.clipboard = Some(text);
                self.toast = Some(("Copied as cURL".into(), Instant::now()));
            }
            Some(HistoryAct::Open(seq)) => self.apply(Action::OpenFromHistory(seq)),
            Some(HistoryAct::Goto(id)) => self.apply(Action::Select(id)),
            None => {}
        }
    }

    /// The bar: title, count and (closed) the last send; (open) filter and
    /// Clear. True when clicked to open or close.
    fn history_header(&mut self, ui: &mut Ui, h: f32) -> bool {
        let p = theme::palette(ui);
        let open = self.history_open;
        let full = ui.available_rect_before_wrap();
        // Room on the right for the filter field and Clear when open.
        let controls_w = if open { 300.0 } else { 0.0 };
        let rect = Rect::from_min_size(full.min, vec2(full.width() - controls_w, h));
        let resp = ui
            .interact(rect, Id::unique("kolibri-history-bar"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let cy = rect.center().y;
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(rect, 0.0, p.bg_hover);
        }
        let mut x = rect.left() + space::MD;
        kit::paint_icon(
            painter,
            Rect::from_center_size(pos2(x + 6.0, cy), vec2(12.0, 12.0)),
            if open { Icon::ChevronDown } else { Icon::ChevronUp },
            p.text_muted,
        );
        x += 20.0;
        kit::paint_icon(
            painter,
            Rect::from_center_size(pos2(x + 7.0, cy), vec2(14.0, 14.0)),
            Icon::History,
            p.text_muted,
        );
        x += 21.0;
        let title = kit::galley(ui, "History", font::label(), p.text);
        let tw = title.size().x;
        painter.galley(pos2(x, cy - title.size().y / 2.0), title, p.text);
        x += tw + 6.0;
        let n = self.history.entries.len();
        if n > 0 {
            let count = kit::galley(ui, n.to_string(), font::small(), p.text_faint);
            let cw = count.size().x;
            painter.galley(pos2(x, cy - count.size().y / 2.0), count, p.text_faint);
            x += cw;
        }

        let keys = shortcut("Y");
        let kw = kit::keys_width(ui, &keys, font::small());
        let right = rect.right() - space::MD;
        if !open {
            kit::paint_keys(ui, right - kw, cy, &keys, font::small(), p.text_faint);
            // The last send, so you can glance at it without opening.
            if let Some(e) = self.history.entries.last() {
                x += space::LG;
                let (code, color) = outcome_label(p, &e.outcome);
                let max = right - kw - space::LG;
                let cw = kit::galley(ui, code.clone(), font::mono_small(), color).size().x;
                if max - x > 120.0 {
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, &code, font::mono_small(), color, 60.0);
                    x += cw + space::SM;
                    let m = e.method();
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, m.as_str(), font::mono_small(), p.method(m), 60.0);
                    x += kit::galley(ui, m.as_str(), font::mono_small(), p.text).size().x + space::SM;
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, &e.request.url, font::mono_small(), p.text_muted, max - x);
                }
            }
        } else {
            let r = Rect::from_min_max(
                pos2(rect.right() + space::SM, rect.top() + 3.0),
                pos2(full.right() - space::MD, rect.bottom() - 3.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            let clear = kit::Button::ghost("Clear")
                .icon(Icon::Trash)
                .small()
                .enabled(self.history.entries.iter().any(|e| e.outcome != Outcome::Pending));
            if child.add(clear).on_hover_text("Remove all entries").clicked() {
                self.history.clear();
                self.history_sel = None;
            }
            child.add_space(space::XS);
            child.add(
                TextEdit::singleline(&mut self.history_filter)
                    .id(Id::unique("kolibri-history-filter"))
                    .hint_text("Filter: method, URL, status")
                    .font(font::small())
                    .desired_width(child.available_width())
                    .align(Align2::LEFT_CENTER),
            );
        }
        ui.advance_cursor_after_rect(Rect::from_min_size(full.min, vec2(full.width(), h)));
        resp.clicked()
    }

    fn history_list(&mut self, ui: &mut Ui) -> Option<HistoryAct> {
        const ROW_H: f32 = 28.0;
        let p = theme::palette(ui);
        let mut act = None;
        let filter = self.history_filter.clone();
        let shown: Vec<usize> = (0..self.history.entries.len())
            .rev()
            .filter(|&i| self.history.entries[i].matches(&filter))
            .collect();
        if shown.is_empty() {
            ui.add_space(space::LG);
            ui.vertical_centered(|ui| {
                let msg = if self.history.entries.is_empty() {
                    "Requests you send show up here, newest first."
                } else {
                    "No entries match the filter."
                };
                ui.label(RichText::new(msg).font(font::body()).color(p.text_faint));
            });
            return None;
        }
        if self.history.entries.iter().any(|e| e.outcome == Outcome::Pending) {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        } else {
            ui.ctx().request_repaint_after(Duration::from_secs(5));
        }
        ScrollArea::vertical()
            .id_salt("history_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for i in shown {
                    let e = &self.history.entries[i];
                    let (rect, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), ROW_H),
                        Sense::click(),
                    );
                    let open = self.history_sel == Some(e.seq);
                    if open || resp.hovered() {
                        ui.painter().rect_filled(rect, 0.0, if open { p.bg_active } else { p.bg_hover });
                    }
                    let cy = rect.center().y;
                    let mut x = rect.left() + space::MD;
                    let (code, color) = outcome_label(p, &e.outcome);
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, &code, font::mono_small(), color, 44.0);
                    x += 48.0;
                    let m = e.method();
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, m.as_str(), font::mono_small(), p.method(m), 56.0);
                    x += 62.0;
                    // Right columns: time, size, age.
                    let mut rx = rect.right() - space::MD;
                    let small = font::small();
                    kit::paint_text_clipped(ui, pos2(rx, cy), Align2::RIGHT_CENTER, &history::ago(e.at.elapsed()), small.clone(), p.text_faint, 40.0);
                    rx -= 48.0;
                    let (time, size) = match &e.outcome {
                        Outcome::Done { elapsed, size, .. } => (fmt_dur(*elapsed), fmt_size(*size as u64)),
                        Outcome::Pending => (fmt_dur(e.at.elapsed()), String::new()),
                        _ => (String::new(), String::new()),
                    };
                    if rect.width() > 520.0 {
                        kit::paint_text_clipped(ui, pos2(rx, cy), Align2::RIGHT_CENTER, &size, small.clone(), p.text_muted, 70.0);
                        rx -= 78.0;
                    }
                    kit::paint_text_clipped(ui, pos2(rx, cy), Align2::RIGHT_CENTER, &time, small, p.text_muted, 70.0);
                    rx -= 78.0;
                    kit::paint_text_clipped(ui, pos2(x, cy), Align2::LEFT_CENTER, &e.request.url, font::mono_small(), p.text, rx - x);
                    if resp.clicked() {
                        self.history_sel = if open { None } else { Some(e.seq) };
                    }
                    if open {
                        let saved = self.store.find_request(e.request_id).is_some();
                        Frame::new()
                            .inner_margin(Margin { left: 12, right: 12, top: 6, bottom: 12 })
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = space::SM;
                                if let Some(a) = history_details(ui, p, e, saved) {
                                    act = Some(a);
                                }
                            });
                    }
                    kit::divider(ui);
                }
            });
        act
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        const SHOW: f32 = 1.6;
        const FADE: f32 = 0.3;
        let Some((msg, at)) = &self.toast else { return };
        let age = at.elapsed().as_secs_f32();
        if age > SHOW + FADE {
            self.toast = None;
            return;
        }
        let alpha = (1.0 - (age - SHOW) / FADE).clamp(0.0, 1.0);
        let p = theme::palette_for(ctx.global_style().visuals.dark_mode);
        let failed = msg.starts_with("Can't") || msg.starts_with("Could not");
        egui::Area::new(Id::unique("kolibri-toast"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                Frame::new()
                    .fill(p.bg_elevated)
                    .stroke(Stroke::new(1.0, p.border_strong))
                    .corner_radius(CornerRadius::same(radius::LG))
                    .shadow(egui::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: p.shadow,
                    })
                    .inner_margin(Margin::symmetric(space::MD as i8, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (icon, color) = if failed {
                                (Icon::Alert, p.warning)
                            } else {
                                (Icon::Check, p.success)
                            };
                            kit::icon(ui, icon, size::ICON, color);
                            ui.label(RichText::new(msg).font(font::label()).color(p.text));
                        });
                    });
            });
        ctx.request_repaint();
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.rename.is_some() || self.confirm_delete.is_some() {
            return;
        }
        // Tabs work even while typing.
        let cmd = |k| KeyboardShortcut::new(Modifiers::COMMAND, k);
        let copy_curl = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::C);
        let (new, close, copy, hist) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&cmd(Key::N)),
                i.consume_shortcut(&cmd(Key::W)),
                i.consume_shortcut(&copy_curl),
                i.consume_shortcut(&cmd(Key::Y)),
            )
        });
        if hist {
            self.history_open = !self.history_open;
        }
        if let Some(id) = self.store.selected.filter(|_| copy) {
            self.apply(Action::CopyCurl(id));
        }
        if new {
            self.apply(Action::NewDraft);
        }
        if close {
            if let Some(id) = self.store.selected {
                self.apply(Action::CloseTab(id));
            }
        }
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (f2, del) = ctx.input(|i| (i.key_pressed(Key::F2), i.key_pressed(Key::Delete)));
        if let Some(id) = self.store.selected {
            if f2 && self.store.is_draft(id) {
                self.focus_draft_name = true;
            } else if f2 {
                self.apply(Action::StartRename(Item::Request(id)));
            }
            if del {
                self.apply(Action::AskDelete(Item::Request(id)));
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    #[cfg(feature = "qa")]
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        qa::raw_input(self, raw);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.dirty {
            self.save_now();
        }
    }
}

impl App {
    /// One frame of the whole window.
    fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        #[cfg(feature = "qa")]
        qa::tick(self, &ctx);
        let want = if self.store.light_mode {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        };
        if ctx.theme() != want {
            ctx.set_theme(want);
        }
        let p = theme::palette(ui);
        self.store.fix_tabs();
        self.poll_inflight();
        self.shortcuts(&ctx);

        if let Some(n) = self.notice.clone() {
            egui::Panel::top("notice")
                .show_separator_line(false)
                .frame(
                    Frame::new()
                        .fill(p.tint(p.warning))
                        .stroke(Stroke::new(1.0, p.tint_border(p.warning)))
                        .inner_margin(Margin::symmetric(space::LG as i8, 6)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        kit::icon(ui, Icon::Alert, size::ICON, p.warning);
                        ui.add(
                            Label::new(RichText::new(n).font(font::body()).color(p.text))
                                .truncate(),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(kit::Button::ghost("Dismiss").small()).clicked() {
                                self.notice = None;
                            }
                        });
                    });
                });
        }

        self.history_panel(ui);

        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(size::SIDEBAR_DEFAULT)
            .size_range(size::SIDEBAR_MIN..=size::SIDEBAR_MAX)
            .frame(Frame::new().fill(p.bg_sidebar).inner_margin(Margin {
                left: 10,
                right: 10,
                top: 12,
                bottom: 0,
            }))
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg_app).inner_margin(Margin {
                left: 20,
                right: 20,
                top: 14,
                bottom: 0,
            }))
            .show(ui, |ui| self.main_area(ui));

        self.delete_modal(&ctx);
        if let Some(text) = self.clipboard.take() {
            ctx.copy_text(text);
        }
        self.draw_toast(&ctx);

        if self.dirty {
            if self.last_edit.elapsed() >= Duration::from_millis(400) {
                self.save_now();
            } else {
                ctx.request_repaint_after(Duration::from_millis(450));
            }
        }
    }
}

/// What a click in the history panel asks for.
enum HistoryAct {
    Copy(String),
    Open(u64),
    Goto(u64),
}

/// Short status for a history row ("200", "ERR", …) and its color.
fn outcome_label(p: &Palette, o: &Outcome) -> (String, Color32) {
    match o {
        Outcome::Done { status, .. } => (status.to_string(), p.status(*status)),
        Outcome::Pending => ("···".into(), p.accent),
        Outcome::Failed(_) => ("ERR".into(), p.danger),
        Outcome::Cancelled => ("—".into(), p.text_faint),
    }
}

/// An opened history entry: what it was, the error if any, its cURL
/// command, and buttons to copy it, reopen it, or go to its request.
fn history_details(ui: &mut Ui, p: &Palette, e: &history::Entry, saved: bool) -> Option<HistoryAct> {
    let mut act = None;
    ui.horizontal(|ui| {
        ui.set_height(size::CONTROL_SM);
        let name = if e.request.name.is_empty() { "Untitled" } else { &e.request.name };
        let what = match &e.outcome {
            Outcome::Done { status, reason, .. } if !reason.is_empty() => format!("{status} {reason}"),
            Outcome::Done { status, .. } => status.to_string(),
            Outcome::Pending => "Sending…".into(),
            Outcome::Failed(_) => "Failed".into(),
            Outcome::Cancelled => "Cancelled".into(),
        };
        ui.add(Label::new(RichText::new(name).font(font::label()).color(p.text)).truncate());
        ui.label(RichText::new(what).font(font::small()).color(p.text_muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if saved {
                let b = kit::Button::ghost("Go to request").icon(Icon::ChevronRight).small();
                if ui.add(b).on_hover_text("Open the request this was sent from").clicked() {
                    act = Some(HistoryAct::Goto(e.request_id));
                }
            }
            let b = kit::Button::ghost("Open copy").icon(Icon::Plus).small();
            if ui.add(b).on_hover_text("Open the request as it was sent, in a new tab").clicked() {
                act = Some(HistoryAct::Open(e.seq));
            }
            if let Ok(cmd) = &e.curl {
                let b = kit::Button::secondary("Copy cURL").icon(Icon::Copy).small();
                if ui.add(b).clicked() {
                    act = Some(HistoryAct::Copy(cmd.clone()));
                }
            }
        });
    });
    if let Outcome::Failed(msg) = &e.outcome {
        ui.add(Label::new(RichText::new(msg).font(font::small()).color(p.danger)).wrap());
    }
    kit::card(p).inner_margin(Margin::same(space::MD as i8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let (text, color) = match &e.curl {
            Ok(cmd) => (cmd.as_str(), p.text),
            Err(err) => (err.as_str(), p.text_muted),
        };
        ui.add(Label::new(RichText::new(text).font(font::mono_small()).color(color)).selectable(true).wrap());
    });
    act
}

// ---------------------------------------------------------------------- widgets

fn row_bg(ui: &Ui, rect: Rect, p: &Palette, selected: bool, hovered: bool) {
    let cr = CornerRadius::same(radius::MD);
    if selected {
        ui.painter().rect_filled(rect, cr, p.bg_active);
    } else if hovered {
        ui.painter().rect_filled(rect, cr, p.bg_hover);
    }
}

/// Hover buttons on a folder row: (new request "+", new subfolder).
fn folder_row_buttons(rect: Rect) -> (Rect, Rect) {
    let plus = Rect::from_min_max(pos2(rect.right() - 28.0, rect.top()), rect.max);
    let sub = Rect::from_min_max(
        pos2(rect.right() - 54.0, rect.top()),
        pos2(rect.right() - 28.0, rect.bottom()),
    );
    (plus, sub)
}

fn folder_row(
    ui: &mut Ui,
    folder: &Folder,
    expanded: bool,
    indent: f32,
    dragging: bool,
) -> egui::Response {
    let p = theme::palette(ui);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), size::ROW),
        Sense::click_and_drag(),
    );
    let hovered = resp.hovered() && !dragging;
    row_bg(ui, rect, p, false, hovered);
    let painter = ui.painter();
    let cy = rect.center().y;
    let left = rect.left() + indent;
    let chevron = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    kit::paint_icon(
        painter,
        Rect::from_center_size(pos2(left + 11.0, cy), vec2(11.0, 11.0)),
        chevron,
        p.text_faint,
    );
    kit::paint_icon(
        painter,
        Rect::from_center_size(pos2(left + 28.0, cy), vec2(14.0, 14.0)),
        Icon::Folder,
        p.text_muted,
    );

    let color = if dragging { p.text_faint } else { p.text };
    let right_reserved = if hovered { 58.0 } else { 34.0 };
    kit::paint_text_clipped(
        ui,
        pos2(left + 42.0, cy),
        Align2::LEFT_CENTER,
        &folder.name,
        font::label(),
        color,
        rect.right() - left - 42.0 - right_reserved,
    );

    let mut tip = None;
    if hovered {
        let (plus, sub) = folder_row_buttons(rect);
        let hover = resp.hover_pos();
        for (zone, icon, size, text) in [
            (plus, Icon::Plus, 13.0, "New request"),
            (sub, Icon::FolderPlus, 14.0, "New subfolder"),
        ] {
            let r = Rect::from_center_size(zone.center(), vec2(22.0, 22.0));
            let on = hover.is_some_and(|h| zone.contains(h));
            if on {
                ui.painter()
                    .rect_filled(r, CornerRadius::same(radius::SM), p.bg_active);
                tip = Some(text);
            }
            kit::paint_icon(
                ui.painter(),
                Rect::from_center_size(r.center(), vec2(size, size)),
                icon,
                if on { p.text } else { p.text_muted },
            );
        }
    } else {
        ui.painter().text(
            pos2(rect.right() - 10.0, cy),
            Align2::RIGHT_CENTER,
            folder.count_requests().to_string(),
            font::small(),
            p.text_faint,
        );
    }
    let resp = match tip {
        Some(t) => resp.on_hover_text_at_pointer(t),
        None => resp,
    };
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn request_row(
    ui: &mut Ui,
    req: &Request,
    indent: f32,
    selected: bool,
    busy: bool,
    dragging: bool,
) -> egui::Response {
    let p = theme::palette(ui);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), size::ROW),
        Sense::click_and_drag(),
    );
    row_bg(ui, rect, p, selected, resp.hovered() && !dragging);
    let cy = rect.center().y;
    let mc = if dragging {
        p.text_faint
    } else {
        p.method(req.method)
    };
    ui.painter().text(
        pos2(rect.left() + indent + 28.0, cy),
        Align2::LEFT_CENTER,
        method_short(req.method),
        font::mono_small(),
        mc,
    );
    let tc = if dragging {
        p.text_faint
    } else if selected {
        p.text
    } else {
        mix(p.text, p.text_muted, 0.45)
    };
    let x = rect.left() + indent + 68.0;
    let right = if busy { 22.0 } else { 8.0 };
    let name = if req.name.is_empty() {
        "Untitled"
    } else {
        &req.name
    };
    kit::paint_text_clipped(
        ui,
        pos2(x, cy),
        Align2::LEFT_CENTER,
        name,
        font::body(),
        tc,
        rect.right() - right - x,
    );
    if busy {
        ui.painter()
            .circle_filled(pos2(rect.right() - 11.0, cy), 3.5, p.accent);
    }
    resp
}

/// One editor tab: method, name, and a close button (a dot for unsaved
/// requests until hovered). Click selects, middle-click or × closes.
fn tab(
    ui: &mut Ui,
    p: &Palette,
    req: &Request,
    active: bool,
    draft: bool,
    busy: bool,
) -> Option<Action> {
    const H: f32 = 32.0;
    /// Every tab is this wide; the name gets whatever the method leaves
    /// (about 13 characters next to GET).
    const W: f32 = 168.0;
    const PAD: f32 = 10.0;
    const GAP: f32 = 6.0;
    const CLOSE_W: f32 = 18.0;
    const FADE_W: f32 = 22.0;
    const TIP_AFTER: f64 = 2.0;
    let name = if req.name.is_empty() {
        "Untitled"
    } else {
        &req.name
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(W, H), Sense::click());
    let hovered = resp.hovered();
    let cr = CornerRadius {
        nw: radius::MD,
        ne: radius::MD,
        sw: 0,
        se: 0,
    };
    if active {
        ui.painter().rect(
            rect,
            cr,
            p.bg_surface,
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        // Accent along the top, and no line between the tab and the editor.
        ui.painter().hline(
            rect.x_range().shrink(1.0),
            rect.top() + 1.0,
            Stroke::new(2.0, p.accent),
        );
        ui.painter().hline(
            rect.x_range().shrink(1.0),
            rect.bottom(),
            Stroke::new(2.0, p.bg_surface),
        );
    } else if hovered {
        ui.painter().rect_filled(rect, cr, p.bg_hover);
    }
    let cy = rect.center().y;
    let x = rect.left() + PAD;
    let method = ui.painter().text(
        pos2(x, cy),
        Align2::LEFT_CENTER,
        method_short(req.method),
        font::mono_small(),
        p.method(req.method),
    );
    let close = Rect::from_center_size(
        pos2(rect.right() - PAD + 4.0 - CLOSE_W / 2.0, cy),
        vec2(CLOSE_W, CLOSE_W),
    );
    // Name: clipped to its slot; a long one fades out instead of "…".
    let tc = if active { p.text } else { p.text_muted };
    let slot = Rect::from_x_y_ranges(method.right() + GAP..=close.left() - 2.0, rect.y_range());
    let g = kit::galley(ui, name, font::body(), tc);
    let long = g.size().x > slot.width();
    ui.painter()
        .with_clip_rect(slot.intersect(ui.clip_rect()))
        .galley(pos2(slot.left(), cy - g.size().y / 2.0), g, tc);
    if long {
        let bg = if active {
            p.bg_surface
        } else if hovered {
            p.bg_hover
        } else {
            p.bg_app
        };
        let fade = Rect::from_x_y_ranges(slot.right() - FADE_W..=slot.right(), rect.top() + 3.0..=rect.bottom() - 3.0);
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(fade.left_top(), Color32::TRANSPARENT);
        mesh.colored_vertex(fade.right_top(), bg);
        mesh.colored_vertex(fade.right_bottom(), bg);
        mesh.colored_vertex(fade.left_bottom(), Color32::TRANSPARENT);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        ui.painter().add(mesh);
    }
    let on_close = resp.hover_pos().is_some_and(|h| close.contains(h));
    if hovered || (active && !draft && !busy) {
        if on_close {
            ui.painter()
                .rect_filled(close, CornerRadius::same(radius::SM), p.bg_active);
        }
        kit::paint_icon(
            ui.painter(),
            Rect::from_center_size(close.center(), vec2(10.0, 10.0)),
            Icon::Close,
            if on_close { p.text } else { p.text_faint },
        );
    } else if busy || draft {
        // Sending: accent dot. Unsaved: muted dot.
        let c = if busy { p.accent } else { p.text_muted };
        ui.painter().circle_filled(close.center(), 3.5, c);
    }
    // Full name after hovering for a while (not the usual short delay).
    let since_id = resp.id.with("hover_since");
    let now = ui.input(|i| i.time);
    let resp = if hovered && !on_close {
        let since = ui.data_mut(|d| *d.get_temp_mut_or(since_id, now));
        if now - since >= TIP_AFTER {
            let tip = if draft {
                format!("{name}\nNot saved in a folder yet")
            } else {
                name.to_owned()
            };
            resp.on_hover_text(tip)
        } else {
            ui.ctx().request_repaint_after(Duration::from_secs_f64(TIP_AFTER - (now - since)));
            resp
        }
    } else {
        ui.data_mut(|d| d.remove::<f64>(since_id));
        resp
    };
    if resp.middle_clicked() || (resp.clicked() && on_close) {
        Some(Action::CloseTab(req.id))
    } else if resp.clicked() {
        Some(Action::Select(req.id))
    } else {
        None
    }
}

/// Returns (rect, commit, cancel).
fn rename_row(ui: &mut Ui, r: &mut Rename, indent: f32) -> (Rect, bool, bool) {
    let p = theme::palette(ui);
    let mut commit = false;
    let mut cancel = false;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), size::ROW), Sense::hover());
    let field = Rect::from_min_max(
        pos2(rect.left() + indent, rect.top() + 2.0),
        pos2(rect.right() - 2.0, rect.bottom() - 2.0),
    );
    let te = ui.put(
        field,
        TextEdit::singleline(&mut r.text)
            .frame(
                Frame::new()
                    .fill(p.bg_surface)
                    .stroke(Stroke::new(1.0, p.accent))
                    .corner_radius(CornerRadius::same(radius::MD))
                    .inner_margin(Margin::symmetric(8, 0)),
            )
            .font(font::body())
            .desired_width(f32::INFINITY)
            .min_size(field.size())
            .align(Align2::LEFT_CENTER),
    );
    if r.focus {
        te.request_focus();
        if let Some(mut st) = TextEdit::load_state(ui.ctx(), te.id) {
            let all = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(r.text.chars().count()),
            );
            st.cursor.set_char_range(Some(all));
            st.store(ui.ctx(), te.id);
        }
        r.focus = false;
    }
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        cancel = true;
    } else if te.lost_focus() {
        commit = true;
    }
    (rect, commit, cancel)
}

/// Editable key/value table with an always-present blank row at the end.
fn kv_table(
    ui: &mut Ui,
    id: &str,
    rows: &mut Vec<KeyValue>,
    key_hint: &str,
    val_hint: &str,
) -> bool {
    let p = theme::palette(ui);
    if rows.last().is_none_or(|r| !r.is_blank()) {
        rows.push(KeyValue::default());
    }
    let mut changed = false;
    let mut remove = None;
    let last = rows.len() - 1;
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let w = ui.available_width();
            let check_w = 36.0;
            let del_w = 36.0;
            let col = ((w - check_w - del_w) / 2.0).floor();
            let head_h = 30.0;
            let row_h = size::TABLE_ROW;
            let top = ui.cursor().top();
            let table = Rect::from_min_size(
                pos2(ui.cursor().left(), top),
                vec2(w, head_h + row_h * rows.len() as f32),
            );

            // Header.
            let (head, _) = ui.allocate_exact_size(vec2(w, head_h), Sense::hover());
            ui.painter().rect_filled(
                head,
                CornerRadius {
                    nw: radius::LG,
                    ne: radius::LG,
                    sw: 0,
                    se: 0,
                },
                mix(p.bg_app, p.text, if p.dark { 0.03 } else { 0.025 }),
            );
            let hx = head.left() + check_w;
            for (x, label) in [(hx + 10.0, key_hint), (hx + col + 10.0, val_hint)] {
                ui.painter().text(
                    pos2(x, head.center().y),
                    Align2::LEFT_CENTER,
                    label.to_uppercase(),
                    font::overline(),
                    p.text_faint,
                );
            }

            for (i, row) in rows.iter_mut().enumerate() {
                let ghost = i == last;
                let (rr, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());
                ui.painter()
                    .hline(rr.x_range(), rr.top(), Stroke::new(1.0, p.border));
                let hovered = ui.rect_contains_pointer(rr);
                if hovered && !ghost {
                    ui.painter().rect_filled(
                        rr.shrink2(vec2(1.0, 0.0)).with_min_y(rr.top() + 1.0),
                        CornerRadius::ZERO,
                        mix(p.bg_app, p.bg_hover, 0.6),
                    );
                }
                let check = Rect::from_min_size(rr.min, vec2(check_w, row_h));
                let kcell = Rect::from_min_size(pos2(check.right(), rr.top()), vec2(col, row_h));
                let vcell = Rect::from_min_size(pos2(kcell.right(), rr.top()), vec2(col, row_h));
                let dcell = Rect::from_min_max(pos2(vcell.right(), rr.top()), rr.max);
                ui.painter()
                    .vline(kcell.left(), rr.y_range(), Stroke::new(1.0, p.border));
                ui.painter()
                    .vline(vcell.left(), rr.y_range(), Stroke::new(1.0, p.border));

                if !ghost {
                    changed |= kit::checkbox_at(
                        ui,
                        check,
                        ui.scope_id().with((id, "check", i)),
                        &mut row.enabled,
                        "Include",
                    )
                    .changed();
                } else {
                    kit::paint_icon(
                        ui.painter(),
                        Rect::from_center_size(check.center(), vec2(12.0, 12.0)),
                        Icon::Plus,
                        p.text_faint,
                    );
                }
                let text_color = if row.enabled || ghost {
                    p.text
                } else {
                    p.text_faint
                };
                for (cell, text, hint) in [
                    (kcell, &mut row.key, key_hint),
                    (vcell, &mut row.value, val_hint),
                ] {
                    let inner = cell.shrink2(vec2(1.0, 1.0));
                    let r = ui.put(
                        inner,
                        TextEdit::singleline(text)
                            .frame(Frame::NONE.inner_margin(Margin::symmetric(10, 0)))
                            .hint_text(hint)
                            .font(font::mono())
                            .text_color(text_color)
                            .desired_width(f32::INFINITY)
                            .min_size(inner.size())
                            .align(Align2::LEFT_CENTER),
                    );
                    if r.has_focus() {
                        ui.painter().rect_stroke(
                            inner,
                            CornerRadius::same(radius::SM),
                            Stroke::new(1.0, p.accent),
                            StrokeKind::Inside,
                        );
                    }
                    changed |= r.changed();
                }
                if !ghost {
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(dcell)
                            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
                    );
                    child.set_clip_rect(dcell.intersect(ui.clip_rect()));
                    let resp = kit::icon_button_sized(&mut child, Icon::Close, "Remove", 22.0);
                    if resp.clicked() {
                        remove = Some(i);
                    }
                }
            }
            ui.painter().rect_stroke(
                table,
                CornerRadius::same(radius::LG),
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            ui.add_space(space::MD);
        });
    if let Some(i) = remove {
        rows.remove(i);
        changed = true;
    }
    changed
}

#[allow(clippy::too_many_arguments)]
/// Response body: find bar and tools, then the (foldable) body.
fn body_view(
    ui: &mut Ui,
    r: &http::HttpResponse,
    body: &mut BodyView,
    find: &mut Find,
    toast: &mut Option<(String, Instant)>,
    url: &str,
) {
    let p = theme::palette(ui);
    if r.is_json && body.folds.is_none() {
        body.folds = Some(viewer::folds(&r.display));
    }
    let BodyView { folds, collapsed, fold_gen, matches, layout } = body;
    let folds: &[viewer::Fold] = folds.as_deref().unwrap_or(&[]);
    if matches.as_ref().is_none_or(|(q, _)| *q != find.query) {
        *matches = Some((find.query.clone(), viewer::find(&r.display, &find.query, MAX_MATCHES)));
    }
    let hits = &matches.as_ref().unwrap().1;
    if find.current >= hits.len() {
        find.current = 0;
    }

    // Toolbar: find field, previous/next, then fold, save and copy buttons.
    let find_id = Id::unique("kolibri-response-find");
    if ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F))) {
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), find_id).unwrap_or_default();
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(find.query.chars().count()),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), find_id);
        ui.memory_mut(|m| m.request_focus(find_id));
    }
    let mut step = 0i64;
    ui.horizontal(|ui| {
        ui.set_height(size::CONTROL);
        let fw = (ui.available_width() * 0.45).clamp(170.0, 320.0);
        let (rect, _) = ui.allocate_exact_size(vec2(fw, size::CONTROL), Sense::hover());
        let focused = ui.memory(|m| m.has_focus(find_id));
        ui.painter().rect(
            rect,
            CornerRadius::same(radius::MD),
            p.bg_surface,
            Stroke::new(1.0, if focused { p.accent } else { p.border }),
            StrokeKind::Inside,
        );
        kit::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0)),
            Icon::Search,
            p.text_faint,
        );
        let count = if find.query.is_empty() {
            String::new()
        } else if hits.is_empty() {
            "No results".into()
        } else {
            let more = if hits.len() == MAX_MATCHES { "+" } else { "" };
            format!("{} of {}{more}", find.current + 1, hits.len())
        };
        let count_w = if count.is_empty() { 0.0 } else { 84.0 };
        let field = Rect::from_min_max(
            pos2(rect.left() + 26.0, rect.top()),
            pos2(rect.right() - 4.0 - count_w, rect.bottom()),
        );
        let te = ui.new_child(egui::UiBuilder::new().max_rect(field)).put(
            field,
            TextEdit::singleline(&mut find.query)
                .id(find_id)
                .frame(Frame::NONE)
                .hint_text("Find in response")
                .font(font::body())
                .desired_width(f32::INFINITY)
                .min_size(field.size())
                .align(Align2::LEFT_CENTER),
        );
        if !count.is_empty() {
            ui.painter().text(
                pos2(rect.right() - 10.0, rect.center().y),
                Align2::RIGHT_CENTER,
                count,
                font::small(),
                if hits.is_empty() { p.danger } else { p.text_muted },
            );
        }
        if !focused {
            te.clone().on_hover_text(format!("Find in response ({})", shortcut("F")));
        }
        if te.changed() {
            find.current = 0;
            find.scroll = true;
        }
        let (enter, shift, esc) =
            ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
        if te.lost_focus() && enter {
            step = if shift { -1 } else { 1 };
            te.request_focus();
        }
        if (te.has_focus() || te.lost_focus()) && esc {
            find.query.clear();
            te.surrender_focus();
        }
        if !find.query.is_empty() {
            ui.add_space(space::XS);
            if kit::icon_button(ui, Icon::ChevronUp, "Previous match (Shift+Enter)").clicked() {
                step = -1;
            }
            if kit::icon_button(ui, Icon::ChevronDown, "Next match (Enter)").clicked() {
                step = 1;
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if kit::icon_button(ui, Icon::Copy, "Copy body").clicked() {
                ui.ctx().copy_text(r.display.clone());
                *toast = Some(("Copied response body".into(), Instant::now()));
            }
            if kit::icon_button(ui, Icon::Import, "Save body to file").clicked() {
                let ct = r
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.as_str());
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Save response body")
                    .set_file_name(viewer::file_name(url, ct))
                    .save_file()
                {
                    let msg = match std::fs::write(&path, &r.raw) {
                        Ok(()) => format!(
                            "Saved {}",
                            path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
                        ),
                        Err(e) => format!("Could not save: {e}"),
                    };
                    *toast = Some((msg, Instant::now()));
                }
            }
            if !folds.is_empty() {
                ui.add_space(space::XS);
                if kit::icon_button(ui, Icon::ExpandAll, "Expand all").clicked() {
                    collapsed.clear();
                    *fold_gen += 1;
                }
                if kit::icon_button(ui, Icon::CollapseAll, "Collapse all").clicked() {
                    // Everything but the outermost block, so its keys stay visible.
                    *collapsed = folds.iter().filter(|f| f.open > 0).map(|f| f.open).collect();
                    *fold_gen += 1;
                }
            }
        });
    });
    ui.add_space(space::SM);

    if step != 0 && !hits.is_empty() {
        find.current = (find.current as i64 + step).rem_euclid(hits.len() as i64) as usize;
        find.scroll = true;
    }
    let current = (!hits.is_empty()).then_some(find.current);
    if let (true, Some(i)) = (find.scroll, current) {
        let line = viewer::line_of(&r.display, hits[i].start);
        if viewer::reveal_line(line, folds, collapsed) {
            *fold_gen += 1;
        }
    }

    // Lay out the visible text (folds applied, matches highlighted) when anything changed.
    let dark = ui.visuals().dark_mode;
    let gutter = if folds.is_empty() { 0.0 } else { 18.0 };
    let width = ui.available_width() - 2.0 * space::MD - 4.0 - gutter;
    let fresh = layout.as_ref().is_some_and(|l| {
        (l.width - width).abs() < 0.5
            && l.dark == dark
            && l.scheme == theme::scheme()
            && l.fold_gen == *fold_gen
            && l.query == find.query
            && l.current == current
    });
    if !fresh {
        let visible = viewer::visible(&r.display, folds, collapsed);
        let highlight = r.is_json && r.display.len() < 2 * 1024 * 1024;
        let mut job = json_job(&visible.text, font::mono(), dark, highlight);
        job.wrap.max_width = width;
        let mut marks: Vec<(Range<usize>, Mark)> =
            visible.placeholders.iter().map(|r| (r.clone(), Mark::Placeholder)).collect();
        for (i, m) in hits.iter().enumerate() {
            if let Some(v) = visible.map(m) {
                marks.push((v, if Some(i) == current { Mark::Current } else { Mark::Match }));
            }
        }
        marks.sort_by_key(|m| m.0.start);
        let hit_bg = p.warning.gamma_multiply(0.3);
        viewer::overlay(&mut job, &marks, |f, m| match m {
            Mark::Placeholder => {
                f.color = p.text_faint;
                f.italics = true;
            }
            Mark::Match => f.background = hit_bg,
            Mark::Current => {
                f.background = p.warning;
                f.color = Color32::from_rgb(24, 24, 27);
            }
        });
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        *layout = Some(BodyLayout {
            width,
            dark,
            scheme: theme::scheme(),
            fold_gen: *fold_gen,
            query: find.query.clone(),
            current,
            visible,
            galley,
        });
    }
    let l = layout.as_ref().unwrap();

    let mut toggle = None;
    kit::card(p).show(ui, |ui| {
        ScrollArea::vertical()
            .id_salt("resp_body")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(gutter);
                    let resp = ui.add(Label::new(l.galley.clone()).selectable(true));
                    let origin = resp.rect.min;
                    // Fold arrows next to the first row of each foldable line.
                    if gutter > 0.0 {
                        let clip = ui.clip_rect();
                        let (mut line, mut first) = (0, true);
                        for row in &l.galley.rows {
                            let rr = row.rect().translate(origin.to_vec2());
                            if rr.top() > clip.bottom() {
                                break;
                            }
                            if let (true, Some(Some(k))) = (first && rr.bottom() >= clip.top(), l.visible.line_fold.get(line)) {
                                let f = &folds[*k];
                                let c = pos2(origin.x - gutter / 2.0 - 2.0, rr.center().y);
                                let hit = Rect::from_center_size(c, vec2(gutter, rr.height().max(14.0)));
                                let resp = ui
                                    .interact(hit, ui.scope_id().with(("fold", f.open)), Sense::click())
                                    .on_hover_cursor(CursorIcon::PointingHand);
                                let icon = if collapsed.contains(&f.open) {
                                    Icon::ChevronRight
                                } else {
                                    Icon::ChevronDown
                                };
                                let color = if resp.hovered() { p.text } else { p.text_faint };
                                kit::paint_icon(ui.painter(), Rect::from_center_size(c, vec2(12.0, 12.0)), icon, color);
                                if resp.clicked() {
                                    toggle = Some(f.open);
                                }
                            }
                            first = row.ends_with_newline;
                            line += usize::from(row.ends_with_newline);
                        }
                    }
                    if std::mem::take(&mut find.scroll) {
                        if let Some(v) = current.and_then(|i| l.visible.map(&hits[i])) {
                            let ci = l.visible.text[..v.start].chars().count();
                            let at = l.galley.pos_from_cursor(egui::text::CCursor::new(ci));
                            ui.scroll_to_rect(at.translate(origin.to_vec2()).expand(8.0), Some(Align::Center));
                        }
                    }
                });
            });
    });
    if let Some(open) = toggle {
        if !collapsed.remove(&open) {
            collapsed.insert(open);
        }
        *fold_gen += 1;
    }
}

fn response_area(
    ui: &mut Ui,
    id: u64,
    tab_state: &mut RespTab,
    responses: &mut HashMap<u64, ResponseView>,
    inflight: &HashMap<u64, (Instant, Receiver<HttpResult>)>,
    loads: &HashMap<u64, loadtest::Run>,
    cfg: &mut loadtest::Config,
    cache: &mut Option<(Instant, u64, loadtest::Summary)>,
    start_load: &mut bool,
    stop_load: &mut bool,
    cancel_send: &mut bool,
    find: &mut Find,
    toast: &mut Option<(String, Instant)>,
    url: &str,
    bird: Option<egui::TextureId>,
    // This request's recent response times and statuses, oldest first.
    times: &[(Duration, u16)],
) {
    let p = theme::palette(ui);
    let view = responses.get_mut(&id);
    let ok = view.as_ref().and_then(|v| v.result.as_ref().ok());
    ui.horizontal(|ui| {
        // Tall enough for the big status number, so the row doesn't jump when it appears.
        ui.set_height(40.0);
        if ui.available_width() > 560.0 {
            ui.label(RichText::new("Response").font(font::label()).color(p.text));
            ui.add_space(space::XS);
        }
        kit::segmented(
            ui,
            "resp_tabs",
            tab_state,
            &[
                seg(RespTab::Body, "Body", 0),
                seg(
                    RespTab::Headers,
                    "Headers",
                    ok.map_or(0, |r| r.headers.len()),
                ),
                seg(RespTab::LoadTest, "Load test", 0),
            ],
        );
        if *tab_state != RespTab::LoadTest {
            if let Some(r) = ok {
                let room = ui.available_width();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let details = format!("{} · {}", fmt_dur(r.elapsed), fmt_size(r.size as u64));
                    let details = (room > 220.0).then_some(details.as_str());
                    kit::status_hero(ui, r.status, &r.reason, details)
                        .on_hover_text(format!("Status {}. Time {}, size {}.", r.status, fmt_dur(r.elapsed), fmt_size(r.size as u64)));
                    // Trend of this request's recent response times.
                    if times.len() >= 2 && room > 380.0 {
                        ui.add_space(space::MD);
                        let pts: Vec<(f32, Color32)> = times
                            .iter()
                            .map(|(d, code)| (d.as_secs_f32() * 1000.0, p.status(*code)))
                            .collect();
                        kit::sparkline(ui, &pts, vec2(96.0, 30.0));
                    }
                });
            }
        }
    });
    ui.add_space(space::MD);

    if *tab_state == RespTab::LoadTest {
        load_test_ui(ui, id, loads.get(&id), cfg, cache, start_load, stop_load);
        return;
    }

    if let Some((started, _)) = inflight.get(&id) {
        ui.add_space((ui.available_height() * 0.25).min(60.0));
        ui.vertical_centered(|ui| {
            match bird {
                Some(bird) => {
                    kit::flying_bird(ui, bird, ui.available_width().min(280.0));
                }
                None => {
                    kit::spinner(ui, 22.0);
                }
            }
            ui.add_space(space::SM);
            ui.label(
                RichText::new("Sending request…")
                    .font(font::heading())
                    .color(p.text),
            );
            ui.label(
                RichText::new(format!("{:.1} s", started.elapsed().as_secs_f32()))
                    .font(font::mono())
                    .color(p.text_muted),
            );
            ui.add_space(space::SM);
            if ui
                .add(kit::Button::secondary("Cancel").icon(Icon::Stop).small())
                .clicked()
            {
                *cancel_send = true;
            }
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        return;
    }
    let Some(view) = view else {
        ui.add_space((ui.available_height() * 0.22).min(56.0));
        let send = shortcut("↵");
        let beautify = shortcut("B");
        kit::empty_state(
            ui,
            Icon::Send,
            "No response yet",
            "Send the request to see its response here.",
            &[(&send, "Send request"), (&beautify, "Beautify JSON body")],
        );
        return;
    };
    let r = match &view.result {
        Ok(r) => r,
        Err(e) => {
            kit::callout(ui, p.danger, Icon::ErrorCircle, "Request failed", e);
            return;
        }
    };

    match *tab_state {
        RespTab::Body => {
            if r.display.is_empty() {
                ui.add_space(space::LG);
                kit::empty_state(
                    ui,
                    Icon::Inbox,
                    "Empty body",
                    "The server sent no content.",
                    &[],
                );
                return;
            }
            if r.truncated {
                kit::callout(
                    ui,
                    p.info,
                    Icon::Alert,
                    "Large response",
                    "Showing the first 4 MB of the body.",
                );
                ui.add_space(space::SM);
            }
            body_view(ui, r, &mut view.body, find, toast, url);
        }
        RespTab::Headers => {
            kit::card(p).inner_margin(Margin::same(0)).show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("resp_headers")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let w = ui.available_width();
                        let key_w = (w * 0.32).clamp(140.0, 260.0);
                        for (i, (k, v)) in r.headers.iter().enumerate() {
                            if i > 0 {
                                kit::divider(ui);
                            }
                            Frame::new()
                                .inner_margin(Margin::symmetric(space::MD as i8, 7))
                                .show(ui, |ui| {
                                    ui.horizontal_top(|ui| {
                                        ui.allocate_ui_with_layout(
                                            vec2(key_w, 0.0),
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.set_width(key_w);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(k)
                                                            .font(font::mono())
                                                            .color(p.text_muted),
                                                    )
                                                    .selectable(true)
                                                    .wrap(),
                                                );
                                            },
                                        );
                                        ui.add(
                                            Label::new(
                                                RichText::new(v).font(font::mono()).color(p.text),
                                            )
                                            .selectable(true)
                                            .wrap(),
                                        );
                                    });
                                });
                        }
                    });
            });
        }
        RespTab::LoadTest => {}
    }
}

fn load_test_ui(
    ui: &mut Ui,
    id: u64,
    run: Option<&loadtest::Run>,
    cfg: &mut loadtest::Config,
    cache: &mut Option<(Instant, u64, loadtest::Summary)>,
    start: &mut bool,
    stop: &mut bool,
) {
    // One scroll area for the whole view, so it fits short windows.
    ScrollArea::vertical()
        .id_salt("load_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            load_test_body(ui, id, run, cfg, cache, start, stop)
        });
}

fn load_test_body(
    ui: &mut Ui,
    id: u64,
    run: Option<&loadtest::Run>,
    cfg: &mut loadtest::Config,
    cache: &mut Option<(Instant, u64, loadtest::Summary)>,
    start: &mut bool,
    stop: &mut bool,
) {
    let p = theme::palette(ui);
    let running = run.is_some_and(|r| r.is_running());
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!running, |ui| {
            ui.horizontal(|ui| {
                kit::segmented(
                    ui,
                    "load_mode",
                    &mut cfg.mode,
                    &[
                        seg(loadtest::Mode::Count, "Requests", 0),
                        seg(loadtest::Mode::Duration, "Duration", 0),
                    ],
                );
                match cfg.mode {
                    loadtest::Mode::Count => {
                        ui.add_sized(
                            [96.0, size::CONTROL],
                            egui::DragValue::new(&mut cfg.total)
                                .range(1..=10_000_000)
                                .speed(5),
                        );
                    }
                    loadtest::Mode::Duration => {
                        ui.add_sized(
                            [96.0, size::CONTROL],
                            egui::DragValue::new(&mut cfg.seconds)
                                .range(1..=3600)
                                .suffix(" s"),
                        );
                    }
                }
                ui.add_space(space::SM);
                ui.label(
                    RichText::new("Concurrency")
                        .font(font::body())
                        .color(p.text_muted),
                );
                ui.add_sized(
                    [72.0, size::CONTROL],
                    egui::DragValue::new(&mut cfg.concurrency).range(1..=1000),
                );
            });
        });
        ui.add_space(space::SM);
        if running {
            if ui
                .add(kit::Button::secondary("Stop").icon(Icon::Stop))
                .clicked()
            {
                *stop = true;
            }
        } else if ui
            .add(kit::Button::primary("Start load test").icon(Icon::Bolt))
            .clicked()
        {
            *start = true;
        }
    });
    ui.add_space(space::XS);
    ui.label(
        RichText::new("Sends this exact request, as configured above, from parallel workers.")
            .font(font::small())
            .color(p.text_faint),
    );
    ui.add_space(space::MD);

    let Some(run) = run else {
        ui.add_space(space::LG);
        kit::empty_state(
            ui,
            Icon::Bolt,
            "No load test yet",
            "Pick a request count or duration, then start the test.",
            &[],
        );
        return;
    };
    let fresh = matches!(cache, Some((t, rid, _)) if *rid == id && t.elapsed() < Duration::from_millis(200));
    if !fresh {
        *cache = Some((Instant::now(), id, run.summary()));
    }
    let s = cache.as_ref().unwrap().2.clone();
    if s.running {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }

    ui.horizontal(|ui| {
        let pct = format!("{:.0}%", s.progress * 100.0);
        let label_w = 44.0;
        ui.allocate_ui(vec2(ui.available_width() - label_w, 14.0), |ui| {
            ui.add_space(4.0);
            kit::progress(ui, s.progress, if s.running { p.accent } else { p.success });
        });
        ui.label(
            RichText::new(pct)
                .font(font::small_medium())
                .color(p.text_muted),
        );
    });
    ui.add_space(space::MD);

    {
        {
            // Metric cards wrap onto more rows when the window is narrow.
            let gap = space::SM;
            // Leave room for the floating scrollbar.
            let avail = ui.available_width() - 4.0;
            let per_row = ((avail + gap) / (150.0 + gap)).floor().clamp(1.0, 5.0);
            let card_w = ((avail - gap * (per_row - 1.0)) / per_row).floor();
            let failed_color = (s.failed > 0).then_some(p.danger);
            let metrics: [(&str, String, Option<Color32>); 5] = [
                ("Requests / sec", format!("{:.1}", s.rps), None),
                ("Completed", s.completed.to_string(), None),
                ("Failed", s.failed.to_string(), failed_color),
                ("Elapsed", format!("{:.2} s", s.elapsed.as_secs_f64()), None),
                ("Data received", fmt_size(s.bytes), None),
            ];
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                for (label, value, color) in &metrics {
                    kit::metric(ui, label, value, *color, card_w);
                }
            });
            ui.add_space(gap);

            let two_col = avail > 560.0;
            let half = if two_col {
                ((avail - gap) / 2.0).floor()
            } else {
                avail
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                // Latency distribution with proportional bars.
                kit::card(p).show(ui, |ui| {
                    ui.set_width(half - 2.0 * space::MD - 2.0);
                    ui.vertical(|ui| {
                        kit::overline(ui, "Latency");
                        ui.add_space(space::XS);
                        let max = s.max.as_secs_f64().max(1e-9);
                        for (k, v) in [
                            ("Min", s.min),
                            ("Average", s.avg),
                            ("p50", s.p50),
                            ("p90", s.p90),
                            ("p95", s.p95),
                            ("p99", s.p99),
                            ("Max", s.max),
                        ] {
                            ui.horizontal(|ui| {
                                ui.set_height(22.0);
                                let w = ui.available_width();
                                ui.allocate_ui(vec2(64.0, 22.0), |ui| {
                                    ui.set_width(64.0);
                                    ui.label(
                                        RichText::new(k).font(font::small()).color(p.text_muted),
                                    );
                                });
                                let bar_w = (w - 64.0 - 80.0 - 2.0 * space::SM).max(20.0);
                                let (bar, _) =
                                    ui.allocate_exact_size(vec2(bar_w, 6.0), Sense::hover());
                                ui.painter()
                                    .rect_filled(bar, CornerRadius::same(3), p.bg_active);
                                let f = (v.as_secs_f64() / max) as f32;
                                if f > 0.0 {
                                    let fill = Rect::from_min_size(
                                        bar.min,
                                        vec2((bar.width() * f).max(4.0), bar.height()),
                                    );
                                    ui.painter().rect_filled(
                                        fill,
                                        CornerRadius::same(3),
                                        p.accent.gamma_multiply(0.85),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(fmt_dur(v)).font(font::mono()).color(p.text),
                                    );
                                });
                            });
                        }
                    });
                });
                // Status code breakdown and errors.
                kit::card(p).show(ui, |ui| {
                    ui.set_width(half - 2.0 * space::MD - 2.0);
                    ui.vertical(|ui| {
                        kit::overline(ui, "Status codes");
                        ui.add_space(space::XS);
                        if s.statuses.is_empty() {
                            ui.label(
                                RichText::new("None yet")
                                    .font(font::small())
                                    .color(p.text_faint),
                            );
                        }
                        let total: u64 = s.statuses.iter().map(|(_, n)| *n).sum::<u64>().max(1);
                        for (code, n) in &s.statuses {
                            ui.horizontal(|ui| {
                                ui.set_height(24.0);
                                kit::badge(ui, &code.to_string(), p.status(*code));
                                ui.label(
                                    RichText::new(format!("{n}"))
                                        .font(font::mono())
                                        .color(p.text),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let pct = *n as f64 * 100.0 / total as f64;
                                    ui.label(
                                        RichText::new(format!("{pct:.1}%"))
                                            .font(font::small())
                                            .color(p.text_faint),
                                    );
                                });
                            });
                        }
                        if !s.errors.is_empty() {
                            ui.add_space(space::SM);
                            kit::overline(ui, "Errors");
                            ui.add_space(space::XS);
                            for (e, n) in &s.errors {
                                ui.add(
                                    Label::new(
                                        RichText::new(format!("{n} × {e}"))
                                            .font(font::small())
                                            .color(p.danger),
                                    )
                                    .wrap(),
                                );
                            }
                        }
                    });
                });
            });
            ui.add_space(space::MD);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> App {
        let path = std::env::temp_dir().join(format!("kolibri-test-{}.json", std::process::id()));
        App::with_store(Store::starter(), path, None)
    }

    fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 780.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| app.draw(ui));
        out.textures_delta.clear();
    }

    #[test]
    fn copy_as_curl_from_shortcut() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        frame(&ctx, &mut app, vec![]);
        let id = app.store.selected.unwrap();
        let want = curl::to_curl(app.store.find_request(id).unwrap()).unwrap();
        let key = egui::Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        };
        let raw = egui::RawInput { events: vec![key], ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| app.draw(ui));
        out.textures_delta.clear();
        let copied = out.platform_output.commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        });
        assert_eq!(copied.as_deref(), Some(want.as_str()));
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Copied as cURL"));

        // A request without a URL can't be copied; nothing goes on the clipboard.
        app.store.find_request_mut(id).unwrap().url.clear();
        app.apply(Action::CopyCurl(id));
        assert_eq!(app.clipboard, None);
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Can't copy as cURL: Enter a URL"));
    }

    #[test]
    fn sends_are_recorded_in_history() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        frame(&ctx, &mut app, vec![]);
        let id = app.store.selected.unwrap();
        // Nothing listens on port 1: fails fast without the network.
        app.store.find_request_mut(id).unwrap().url = "http://127.0.0.1:1/x".into();
        app.send(&ctx, id);
        assert_eq!(app.history.entries[0].outcome, Outcome::Pending);
        let start = Instant::now();
        while app.inflight.contains_key(&id) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
            app.poll_inflight();
        }
        let e = &app.history.entries[0];
        assert!(matches!(e.outcome, Outcome::Failed(_)), "{:?}", e.outcome);
        assert!(e.curl.as_ref().unwrap().contains("http://127.0.0.1:1/x"));
        let seq = e.seq;
        // ⌘Y opens the panel; expanding the entry and reopening it makes a draft.
        let key = egui::Event::Key {
            key: Key::Y,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        frame(&ctx, &mut app, vec![key]);
        assert!(app.history_open);
        app.history_sel = Some(seq);
        frame(&ctx, &mut app, vec![]);
        app.apply(Action::OpenFromHistory(seq));
        let draft = app.store.selected.unwrap();
        assert_ne!(draft, id);
        assert!(app.store.is_draft(draft));
        assert_eq!(app.store.find_request(draft).unwrap().url, "http://127.0.0.1:1/x");
    }

    #[test]
    fn tab_in_body_inserts_four_spaces() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        app.req_tab = ReqTab::Body;
        let id = app.store.selected.unwrap();
        let req = app.store.find_request_mut(id).unwrap();
        req.body_kind = BodyKind::Json;
        req.body = "{\n}".into();
        frame(&ctx, &mut app, vec![]);
        let body_id = Id::unique("kolibri-body-editor");
        ctx.memory_mut(|m| m.request_focus(body_id));
        let mut state = egui::text_edit::TextEditState::default();
        let after_brace = egui::text::CCursor::new(2);
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(after_brace)));
        state.store(&ctx, body_id);
        frame(&ctx, &mut app, vec![]);
        let tab = egui::Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut app, vec![tab, egui::Event::Text("\"a\": 1".into())]);
        let req = app.store.find_request(id).unwrap();
        assert_eq!(req.body, "{\n    \"a\": 1}");
    }

    #[test]
    fn pasting_curl_into_url_bar_imports_it() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        frame(&ctx, &mut app, vec![]);
        ctx.memory_mut(|m| m.request_focus(Id::unique("kolibri-url-bar")));
        frame(&ctx, &mut app, vec![]);
        let cmd = "curl --url 'https://x.test/api/v1/items' \\\n  -H 'Accept: */*' \\\n  -b 'a=1; b=x|y$z' \\\n  --data-raw '{\"sortBy\":\"default\"}'\n";
        frame(&ctx, &mut app, vec![egui::Event::Paste(cmd.into())]);
        frame(&ctx, &mut app, vec![]);
        let id = app.store.selected.unwrap();
        let req = app.store.find_request(id).unwrap();
        assert_eq!(app.curl_err, None);
        assert_eq!(req.url, "https://x.test/api/v1/items");
        assert_eq!(req.method, Method::POST);
        assert_eq!(req.body, "{\"sortBy\":\"default\"}");
        assert_eq!(req.headers.len(), 3);
        assert_eq!(
            app.curl_ok.as_deref(),
            Some("Set the method (POST), URL, 3 headers and a body.")
        );

        // Editing the URL afterwards hides the confirmation.
        frame(&ctx, &mut app, vec![egui::Event::Text("x".into())]);
        assert_eq!(app.curl_ok, None);
    }

    #[test]
    fn tabs_open_close_and_drafts() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        frame(&ctx, &mut app, vec![]);
        let saved = app.store.selected.unwrap();
        assert_eq!(app.store.tabs, [saved], "the selected request gets a tab");

        // A new draft is in no folder and opens next to the active tab.
        app.apply(Action::NewDraft);
        let draft = app.store.selected.unwrap();
        assert!(app.store.is_draft(draft));
        assert_eq!(app.store.tabs, [saved, draft]);
        frame(&ctx, &mut app, vec![]);

        // Re-selecting an open request just switches to it.
        app.apply(Action::Select(saved));
        assert_eq!(app.store.tabs, [saved, draft]);

        // Closing a blank draft discards it without asking.
        app.apply(Action::CloseTab(draft));
        assert!(app.store.find_request(draft).is_none());
        assert_eq!(app.store.tabs, [saved]);

        // A draft with content asks first; saving it moves it into a folder.
        app.apply(Action::NewDraft);
        let draft = app.store.selected.unwrap();
        app.store.find_request_mut(draft).unwrap().url = "https://x.test".into();
        app.apply(Action::CloseTab(draft));
        assert_eq!(app.confirm_delete, Some(Item::Request(draft)));
        app.confirm_delete = None;
        let fid = app.store.folders[0].id;
        app.apply(Action::SaveDraft(draft, fid));
        assert_eq!(app.store.locate_request(draft), Some((fid, 1)));

        // Closing a saved request keeps it; the next tab becomes active.
        app.apply(Action::Select(saved));
        app.apply(Action::CloseTab(saved));
        assert!(app.store.find_request(saved).is_some());
        assert_eq!(app.store.tabs, [draft]);
        assert_eq!(app.store.selected, Some(draft));

        // Deleting a request closes its tab.
        app.delete(Item::Request(draft));
        assert!(app.store.tabs.is_empty());
        assert_eq!(app.store.selected, None);
        frame(&ctx, &mut app, vec![]);
    }

    #[test]
    fn switching_tabs_reveals_the_request_in_the_sidebar() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        // A second request inside a subfolder.
        let (sub, rid) = (app.store.new_id(), app.store.new_id());
        app.store.folders[0].folders.push(Folder {
            id: sub,
            requests: vec![Request {
                id: rid,
                ..Default::default()
            }],
            ..Default::default()
        });
        let first = app.store.selected.unwrap();
        app.apply(Action::Select(rid));
        frame(&ctx, &mut app, vec![]);

        // Collapse all closes everything, including the active request's folders.
        app.apply(Action::CollapseAll);
        assert!(!app.store.folders[0].expanded);

        // Switching tab opens the path to that request and selects it.
        app.apply(Action::Select(first));
        assert!(app.store.folders[0].expanded);
        assert!(
            !app.store.folder(sub).unwrap().expanded,
            "only the needed folders open"
        );
        assert_eq!(app.store.selected, Some(first));
        app.apply(Action::Select(rid));
        assert!(app.store.folder(sub).unwrap().expanded);
        assert_eq!(app.reveal, Some(rid));
        frame(&ctx, &mut app, vec![]);
        assert_eq!(app.reveal, None, "the sidebar scrolled to it");

        // Clicking the already-active tab after collapsing reopens it too.
        app.apply(Action::CollapseAll);
        app.apply(Action::Select(rid));
        assert!(app.store.folder(sub).unwrap().expanded);
    }

    #[test]
    fn draft_can_be_saved_when_there_are_no_folders() {
        let mut app = test_app();
        app.store.folders.clear();
        app.apply(Action::NewDraft);
        let id = app.store.selected.unwrap();
        app.apply(Action::NewFolderAndSave(id));
        assert!(!app.store.is_draft(id));
        assert_eq!(app.store.folders.len(), 1);
    }

    #[test]
    fn dark_by_default_and_toggle_is_saved() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = test_app();
        frame(&ctx, &mut app, vec![]);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        app.set_dark(&ctx, false);
        frame(&ctx, &mut app, vec![]);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        assert!(app.store.light_mode);
        assert!(app.dirty, "the choice is written to the data file");
    }

    #[test]
    fn every_screen_renders_in_both_themes() {
        for dark in [true, false] {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            let mut app = test_app();
            app.store.light_mode = !dark;
            let id = app.store.selected.unwrap();
            for tab in [ReqTab::Params, ReqTab::Headers, ReqTab::Body] {
                app.req_tab = tab;
                frame(&ctx, &mut app, vec![]);
            }
            app.responses.insert(
                id,
                ResponseView::new(Err("boom".into())),
            );
            for tab in [RespTab::Body, RespTab::Headers, RespTab::LoadTest] {
                app.resp_tab = tab;
                frame(&ctx, &mut app, vec![]);
            }
            app.confirm_delete = Some(Item::Request(id));
            app.notice = Some("notice".into());
            frame(&ctx, &mut app, vec![]);
            app.confirm_delete = None;
            app.store.selected = None;
            frame(&ctx, &mut app, vec![]);
            app.store.folders.clear();
            frame(&ctx, &mut app, vec![]);
        }
    }
}
