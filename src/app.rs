//! Application state, background work and what every key and button does.
//! The drawing lives in `views.rs`; views move the cursor and marks directly
//! and record everything else as an `Intent`, applied after the frame.

use crate::apps::{self, Choices, Launcher};
use crate::fs::{self, ConnConfig, ConnectError, Entry, Fs, Op, Progress, Remote, Res};
use crate::theme::{Palette, Watcher};
use crate::trash::{self, TrashItem};
use crate::vault;
use eframe::egui;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, PartialEq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Date,
}

/// One folder tab of a panel.
pub struct PaneTab {
    pub id: u64,
    pub fs: Fs,
    pub dir: String,
    /// Sorted, with ".." first unless this is the top.
    pub entries: Vec<Entry>,
    /// Indices into `entries` that are shown (hidden files and the quick filter).
    pub view: Vec<usize>,
    /// Position in `view`.
    pub cursor: usize,
    /// Names of the marked entries.
    pub marked: BTreeSet<String>,
    pub filter: String,
    pub loading: bool,
    pub error: Option<String>,
    pub req: u64,
    /// Put the cursor on this name when the listing arrives.
    pub select: Option<String>,
    pub reveal: bool,
    pub offset: f32,
    pub view_h: f32,
    /// Folders visited before this one (Alt+Left).
    pub back: Vec<String>,
    /// The location field is being edited.
    pub editing: Option<String>,
    /// The folder `entries` belong to.
    pub shown: Option<String>,
    /// The folder's own change time when it was read (local folders).
    pub stamp: Option<SystemTime>,
    /// Sizes of folders counted with Space (None while counting).
    pub dir_sizes: std::collections::HashMap<String, Option<u64>>,
    /// Free and total bytes of the disk the folder is on (local folders).
    pub space: Option<(u64, u64)>,
}

impl PaneTab {
    fn new(id: u64, fs: Fs, dir: String) -> Self {
        Self {
            id,
            fs,
            dir,
            entries: vec![],
            view: vec![],
            cursor: 0,
            marked: BTreeSet::new(),
            filter: String::new(),
            loading: true,
            error: None,
            req: 0,
            select: None,
            reveal: true,
            offset: 0.0,
            view_h: 400.0,
            back: vec![],
            editing: None,
            shown: None,
            stamp: None,
            dir_sizes: Default::default(),
            space: None,
        }
    }

    pub fn title(&self) -> String {
        let n = fs::file_name(&self.dir);
        let n = if n.is_empty() { "/" } else { n };
        match &self.fs {
            Fs::Local => n.to_string(),
            Fs::Remote(r) => format!("{}: {n}", r.cfg.label()),
        }
    }

    pub fn current(&self) -> Option<&Entry> {
        self.view.get(self.cursor).and_then(|&k| self.entries.get(k))
    }

    /// The folder Ctrl+Left/Right shows in the other panel, and the entry to put
    /// the cursor on there: the folder under the cursor, or a file's own folder.
    fn transfer_target(&self) -> (String, Option<String>) {
        match self.current() {
            Some(e) if e.name == ".." => (fs::parent(&self.dir), Some(fs::file_name(&self.dir).to_string())),
            Some(e) if e.is_dir => (fs::join(&self.dir, &e.name), None),
            e => (self.dir.clone(), e.map(|e| e.name.clone())),
        }
    }

    /// What an operation works on: the marked entries, else the one under the cursor.
    pub fn targets(&self) -> Vec<Entry> {
        if !self.marked.is_empty() {
            return self.entries.iter().filter(|e| self.marked.contains(&e.name)).cloned().collect();
        }
        self.current().filter(|e| e.name != "..").cloned().into_iter().collect()
    }

    pub fn refilter(&mut self, hidden: bool) {
        let keep = self.select.take().or_else(|| self.current().map(|e| e.name.clone()));
        let q = self.filter.to_lowercase();
        self.view = (0..self.entries.len())
            .filter(|&k| {
                let e = &self.entries[k];
                e.name == ".." || ((hidden || !e.name.starts_with('.')) && (q.is_empty() || fs::glob_contains(&q, &e.name.to_lowercase())))
            })
            .collect();
        self.marked.retain(|m| self.entries.iter().any(|e| &e.name == m));
        self.cursor = keep.and_then(|n| self.view.iter().position(|&k| self.entries[k].name == n)).unwrap_or(0).min(self.view.len().saturating_sub(1));
        if !q.is_empty() {
            // Typing a filter puts the cursor on the first match.
            if let Some(p) = self.view.iter().position(|&k| self.entries[k].name != "..") {
                self.cursor = p;
            }
        }
        self.reveal = true;
    }

    pub fn sort(&mut self, key: SortKey, asc: bool) {
        let cur = self.select.take().or_else(|| self.current().map(|e| e.name.clone()));
        self.entries.retain(|e| e.name != "..");
        self.entries.sort_by(|a, b| {
            let ord = match key {
                SortKey::Name => natural(&a.name, &b.name),
                SortKey::Ext => a.ext().to_lowercase().cmp(&b.ext().to_lowercase()).then_with(|| natural(&a.name, &b.name)),
                SortKey::Size => a.size.cmp(&b.size).then_with(|| natural(&a.name, &b.name)),
                SortKey::Date => a.modified.cmp(&b.modified).then_with(|| natural(&a.name, &b.name)),
            };
            // Folders always first, like Total Commander.
            b.is_dir.cmp(&a.is_dir).then(if asc { ord } else { ord.reverse() })
        });
        if self.dir != "/" {
            self.entries.insert(0, Entry::up());
        }
        self.select = cur;
    }
}

fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

pub struct Pane {
    pub tabs: Vec<PaneTab>,
    pub active: usize,
    pub sort: SortKey,
    pub asc: bool,
}

impl Pane {
    pub fn tab(&self) -> &PaneTab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut PaneTab {
        &mut self.tabs[self.active]
    }
}

#[derive(Clone)]
pub enum Intent {
    /// Enter: open the folder or file under the cursor.
    Open(usize),
    /// Ctrl+O: pick the app to open the file under the cursor with.
    OpenWith,
    /// Open a panel's file with the app picked, which becomes the default
    /// for the type when there is one.
    Launch(usize, Entry, Launcher, Option<String>),
    Up(usize),
    Back(usize),
    Go { side: usize, fs: Option<Fs>, path: String, select: Option<String> },
    Refresh,
    Activate(usize),
    View,
    Edit,
    Transfer(Op),
    /// Ctrl+M: compare what's selected in Oximerge.
    Merge,
    /// Alt+F5: pack into an archive.
    Pack,
    /// Alt+F6: unpack archives.
    Unpack,
    Rename,
    NewFolder,
    /// F8: to the trash here, for good on a server.
    Delete,
    /// Shift+F8 / Shift+Delete: for good.
    DeleteForever,
    /// The trash: what's in it, to restore or delete for good.
    Trash,
    TrashRestore(Vec<TrashItem>),
    TrashPurge(Vec<TrashItem>),
    NewTab(usize),
    CloseTab(usize, usize),
    SwitchTab(usize, usize),
    ToggleHidden,
    Swap,
    SameFolder,
    /// Ctrl+Left / Ctrl+Right: show a folder in the left (0) or right (1) panel.
    ShowIn(usize),
    Sort(usize, SortKey),
    Connect(usize),
    Connections,
    Disconnect(usize),
    UnlockVault,
    Terminal,
    Palette,
    Zoom(f32),
    ToggleActivity,
    RunCommand,
    Search,
    Copy(String),
    Quit,
    /// Ctrl+D: the folder hotlist.
    Hotlist,
    /// Add the active panel's folder to the hotlist.
    HotlistAdd,
    /// Count how much a folder in the active panel holds.
    DirSize(usize, String),
    /// Delete, after the user said yes: to the trash when true.
    DeleteNow(bool),
    /// Alt+F1 / Alt+F2: the drives, to show one in the left (0) or right (1) panel.
    Drives(usize),
    /// Open a drive that isn't open yet, then show it in that panel.
    Mount(usize, String),
}

pub enum Modal {
    Confirm { title: String, body: String, then: Intent },
    Transfer { op: Op, items: Vec<Entry>, dest: String, overwrite: bool },
    /// None while it's being read.
    Trash { items: Option<Vec<TrashItem>>, marked: BTreeSet<usize>, query: String, confirm: Option<Vec<TrashItem>> },
    OpenWith { side: usize, entry: Entry, choices: Choices, query: String, sel: usize, always: bool },
    Pack { items: Vec<Entry>, dest: String, overwrite: bool },
    Unpack { items: Vec<Entry>, dest: String, overwrite: bool, separate: bool },
    NewFolder { name: String },
    Rename { old: String, name: String },
    Connections { sel: Option<usize>, edit: Option<(Option<usize>, ConnConfig)>, error: Option<String> },
    SignIn { cfg: ConnConfig, side: usize, username: String, password: String, error: Option<String> },
    TrustHost { cfg: ConnConfig, side: usize, fingerprint: String },
    Hotlist { sel: usize },
    Drives { side: usize, sel: usize, drives: Vec<fs::Drive> },
    Search { query: String, fs: Fs, dir: String, side: usize, found: Arc<Mutex<Vec<String>>>, job: Option<Arc<Progress>>, done: bool },
}

pub struct Activity {
    pub title: String,
    pub place: String,
    pub ok: bool,
    pub output: String,
    pub at: Instant,
}

#[derive(Default)]
pub struct VaultPrompt {
    pub password: String,
    pub error: Option<String>,
    pub busy: bool,
    /// Oxivault takes a fingerprint.
    pub fingerprint: bool,
    /// Oxivault is waiting for a finger; typing the password works meanwhile.
    pub touch: Option<vault::Waiting>,
    /// The connection to open once unlocked, and in which panel.
    pub then: Option<(usize, usize)>,
}

pub struct Job {
    pub id: u64,
    pub title: String,
    pub progress: Arc<Progress>,
    pub started: Instant,
}

pub struct Viewer {
    pub title: String,
    pub text: String,
    pub loading: bool,
    pub error: Option<String>,
    pub req: u64,
    pub truncated: bool,
}

/// A remote file opened here: sent back to the server when it's saved.
struct Watched {
    local: PathBuf,
    fs: Fs,
    remote: String,
    stamp: Option<SystemTime>,
}

enum Msg {
    Listed(u64, u64, Option<SystemTime>, Res<Vec<Entry>>),
    Vault(Result<(Vec<ConnConfig>, Vec<Option<String>>), String>, Option<(usize, usize)>),
    /// The same, after a touch.
    Touched(vault::Touch, Result<(Vec<ConnConfig>, Vec<Option<String>>), String>, Option<(usize, usize)>),
    Connected(usize, ConnConfig, Result<Remote, ConnectError>),
    JobDone(u64, String, String, Res<String>),
    Viewed(u64, Res<(String, bool)>),
    Fetched(PathBuf, Fs, String, Option<Launcher>, Res<()>),
    Opened(String, Res<()>),
    TrashListed(Vec<TrashItem>),
    Mounted(usize, String, Res<String>),
    Uploaded(String, Res<()>),
    Ran(String, Res<String>),
    DirSize(u64, String, String, Res<u64>),
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct UiState {
    /// Local folders of each panel's tabs, and the active tab.
    panes: Vec<(Vec<String>, usize)>,
    sort: Vec<(SortKey, bool)>,
    side: usize,
    show_hidden: bool,
}

pub struct App {
    pub pal: Palette,
    watcher: Watcher,
    last_poll: Instant,
    pub panes: [Pane; 2],
    pub side: usize,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    pub conns: Vec<ConnConfig>,
    pub vault: Option<VaultPrompt>,
    pub modal: Option<Modal>,
    pub palette_open: bool,
    pub palette_query: String,
    pub palette_sel: usize,
    pub activity: Vec<Activity>,
    pub show_activity: bool,
    pub toast: Option<(String, bool, Instant)>,
    pub jobs: Vec<Job>,
    pub viewer: Option<Viewer>,
    pub cmdline: String,
    pub focus_cmdline: bool,
    pub show_hidden: bool,
    /// Ctrl+D folders: (name, path).
    pub hotlist: Vec<(String, String)>,
    watched: Vec<Watched>,
    last_watch: Instant,
    last_folder_poll: Instant,
    next_id: u64,
    shot: Option<(PathBuf, u32)>,
    shot_rx: Option<Receiver<Result<(), String>>>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shot: Option<PathBuf>, folders: Vec<String>) -> Self {
        crate::views::install_fonts(&cc.egui_ctx);
        let watcher = Watcher::new();
        watcher.palette.apply(&cc.egui_ctx);
        let (tx, rx) = channel();
        let home = crate::home().to_string_lossy().into_owned();
        let saved: UiState = if shot.is_some() { UiState::default() } else { std::fs::read(crate::config_file("ui.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() };
        let mut next_id = 0;
        let mut pane = |k: usize| {
            let (mut paths, active) = saved.panes.get(k).cloned().unwrap_or_default();
            paths.retain(|p| std::path::Path::new(p).is_dir());
            if let Some(f) = folders.get(k) {
                let f = std::fs::canonicalize(f).map(|p| p.to_string_lossy().into_owned()).unwrap_or(f.clone());
                paths = vec![f];
            }
            if paths.is_empty() {
                paths.push(if k == 1 && shot.is_some() { "/usr".into() } else { home.clone() });
            }
            let tabs: Vec<PaneTab> = paths.into_iter().map(|p| {
                next_id += 1;
                PaneTab::new(next_id, Fs::Local, p)
            }).collect();
            let (sort, asc) = saved.sort.get(k).copied().unwrap_or((SortKey::Name, true));
            Pane { active: active.min(tabs.len() - 1), tabs, sort, asc }
        };
        let panes = [pane(0), pane(1)];
        let mut app = Self {
            pal: watcher.palette,
            watcher,
            last_poll: Instant::now(),
            panes,
            side: saved.side.min(1),
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            conns: fs::load_connections(),
            vault: None,
            modal: None,
            palette_open: false,
            palette_query: String::new(),
            palette_sel: 0,
            activity: vec![],
            show_activity: false,
            toast: None,
            jobs: vec![],
            viewer: None,
            cmdline: String::new(),
            focus_cmdline: false,
            show_hidden: saved.show_hidden,
            hotlist: load_hotlist(),
            watched: vec![],
            last_watch: Instant::now(),
            last_folder_poll: Instant::now(),
            next_id,
            shot: shot.map(|p| (p, 0)),
            shot_rx: None,
        };
        for s in 0..2 {
            for t in 0..app.panes[s].tabs.len() {
                app.load(s, t);
            }
        }
        app
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn spawn(&self, f: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    /// (Re)reads a tab's folder in the background.
    fn load(&mut self, side: usize, t: usize) {
        let req = self.id();
        let tab = &mut self.panes[side].tabs[t];
        tab.req = req;
        tab.loading = true;
        let (fs, dir, id) = (tab.fs.clone(), tab.dir.clone(), tab.id);
        self.spawn(move || {
            // Taken before reading, so a change made while reading is seen next time.
            let stamp = if fs.is_local() { folder_stamp(&dir) } else { None };
            Msg::Listed(id, req, stamp, fs.list(&dir))
        });
    }

    fn reload_all(&mut self) {
        for s in 0..2 {
            let a = self.panes[s].active;
            self.load(s, a);
        }
    }

    fn find_tab(&mut self, id: u64) -> Option<(usize, usize)> {
        (0..2).find_map(|s| self.panes[s].tabs.iter().position(|t| t.id == id).map(|t| (s, t)))
    }

    pub fn toast(&mut self, text: String, ok: bool) {
        self.toast = Some((text, ok, Instant::now()));
    }

    fn log(&mut self, title: &str, place: String, ok: bool, output: String) {
        self.activity.push(Activity { title: title.into(), place, ok, output, at: Instant::now() });
        if self.activity.len() > 200 {
            self.activity.remove(0);
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Listed(id, req, stamp, r) => {
                let Some((s, t)) = self.find_tab(id) else { return };
                let (sort, asc, hidden) = (self.panes[s].sort, self.panes[s].asc, self.show_hidden);
                let tab = &mut self.panes[s].tabs[t];
                if tab.req != req {
                    return;
                }
                tab.loading = false;
                match r {
                    Ok(list) => {
                        let keep = tab.select.take().or_else(|| tab.current().map(|e| e.name.clone()));
                        tab.view.clear();
                        tab.entries = list;
                        tab.error = None;
                        if tab.shown.as_deref() != Some(tab.dir.as_str()) {
                            tab.dir_sizes.clear();
                        }
                        tab.shown = Some(tab.dir.clone());
                        tab.stamp = stamp;
                        tab.space = if tab.fs.is_local() { fs::disk_space(&tab.dir) } else { None };
                        tab.select = keep;
                        tab.sort(sort, asc);
                        tab.refilter(hidden);
                        self.save_ui();
                    }
                    Err(e) => match tab.shown.clone().filter(|s| *s != tab.dir) {
                        // A folder that won't open: stay where we were and say why.
                        Some(prev) => {
                            tab.dir = prev;
                            tab.back.pop();
                            self.toast(e, false);
                        }
                        None => {
                            tab.entries.clear();
                            tab.view.clear();
                            tab.error = Some(e);
                        }
                    },
                }
            }
            Msg::Touched(touch, r, then) => {
                // Called off (password typed, or prompt closed): it doesn't count.
                if !touch.is_off() {
                    self.handle(Msg::Vault(r, then));
                }
            }
            Msg::Vault(Ok((cfgs, errs)), then) => {
                self.vault = None;
                for (c, err) in cfgs.into_iter().zip(&errs) {
                    if err.is_none() && !c.credential_ref.is_empty() {
                        if let Some(m) = self.conns.iter_mut().find(|m| m.name == c.name && m.host == c.host) {
                            (m.username, m.password) = (c.username, c.password);
                        }
                    }
                }
                if let Some((i, side)) = then {
                    match errs.get(i).cloned().flatten() {
                        Some(e) => {
                            self.toast(e.clone(), false);
                            self.modal = Some(Modal::Connections { sel: Some(i), edit: self.conns.get(i).cloned().map(|c| (Some(i), c)), error: Some(e) });
                        }
                        None => self.connect(i, side),
                    }
                }
            }
            Msg::Vault(Err(e), _) => {
                if let Some(v) = &mut self.vault {
                    v.touch = None;
                    v.busy = false;
                    v.error = Some(e);
                }
            }
            Msg::Connected(side, cfg, r) => {
                self.jobs.retain(|j| j.title != format!("Connecting to {}", cfg.label()));
                match r {
                    Ok(remote) => {
                        let dir = if cfg.path.trim().is_empty() { remote.home.clone() } else { cfg.path.trim().to_string() };
                        self.log("Connect", cfg.url(), true, format!("Connected to {}", cfg.url()));
                        let id = self.id();
                        let p = &mut self.panes[side];
                        p.tabs.push(PaneTab::new(id, Fs::Remote(Arc::new(remote)), dir));
                        p.active = p.tabs.len() - 1;
                        self.side = side;
                        self.load(side, self.panes[side].active);
                        self.toast(format!("Connected to {}", cfg.label()), true);
                    }
                    Err(ConnectError::UnknownHost(fingerprint)) => self.modal = Some(Modal::TrustHost { cfg, side, fingerprint }),
                    Err(ConnectError::Auth(e)) => {
                        let tried = !cfg.password.is_empty();
                        let error = Some(if tried { format!("The server didn't accept that login: {e}") } else { e });
                        let username = cfg.username.clone();
                        self.modal = Some(Modal::SignIn { cfg, side, username, password: String::new(), error });
                    }
                    Err(ConnectError::Other(e)) => {
                        self.log("Connect", cfg.url(), false, e.clone());
                        self.toast(format!("Couldn't connect to {}: {e}", cfg.label()), false);
                    }
                }
            }
            Msg::JobDone(id, title, place, r) => {
                self.jobs.retain(|j| j.id != id);
                let ok = r.is_ok();
                let out = match r {
                    Ok(o) | Err(o) => o,
                };
                let first = out.lines().next().unwrap_or("").to_string();
                self.log(&title, place, ok, out);
                self.toast(if ok { first } else { format!("{title} stopped: {first}") }, ok);
                self.reload_all();
                if matches!(self.modal, Some(Modal::Trash { .. })) {
                    self.read_trash();
                }
            }
            Msg::Viewed(req, r) => {
                if let Some(v) = self.viewer.as_mut().filter(|v| v.req == req) {
                    v.loading = false;
                    match r {
                        Ok((t, cut)) => (v.text, v.truncated) = (t, cut),
                        Err(e) => v.error = Some(e),
                    }
                }
            }
            Msg::Fetched(local, fs, remote, with, r) => match r {
                Ok(()) => {
                    let stamp = std::fs::metadata(&local).and_then(|m| m.modified()).ok();
                    match with {
                        None => self.open_default(local.clone()),
                        Some(a) => {
                            if let Err(e) = a.open(&local) {
                                return self.toast(format!("Couldn't start {}: {e}", a.name), false);
                            }
                        }
                    }
                    self.watched.push(Watched { local, fs, remote, stamp });
                }
                Err(e) => self.toast(format!("Couldn't download it: {e}"), false),
            },
            Msg::TrashListed(list) => {
                if let Some(Modal::Trash { items, marked, confirm, .. }) = &mut self.modal {
                    *items = Some(list);
                    marked.clear();
                    *confirm = None;
                }
            }
            Msg::Mounted(side, dev, r) => match r {
                Ok(path) => self.run(Intent::Go { side, fs: Some(Fs::Local), path, select: None }),
                Err(e) => self.toast(format!("Couldn't open {dev}: {e}"), false),
            },
            Msg::Opened(name, r) => {
                if let Err(e) = r {
                    self.toast(format!("Couldn't open {name}: {e}"), false);
                }
            }
            Msg::Uploaded(name, r) => {
                match &r {
                    Ok(()) => self.toast(format!("Saved {name} back to the server"), true),
                    Err(e) => self.toast(format!("Couldn't send {name} back: {e}"), false),
                }
                self.log("Upload edited file", name, r.is_ok(), r.err().unwrap_or_else(|| "done".into()));
                self.reload_all();
            }
            Msg::DirSize(id, dir, name, r) => {
                let Some((s, t)) = self.find_tab(id) else { return };
                let tab = &mut self.panes[s].tabs[t];
                if tab.dir != dir {
                    return;
                }
                match r {
                    Ok(n) => {
                        tab.dir_sizes.insert(name, Some(n));
                    }
                    Err(e) => {
                        tab.dir_sizes.remove(&name);
                        self.toast(e, false);
                    }
                }
            }
            Msg::Ran(cmd, r) => {
                let ok = r.is_ok();
                let out = match r {
                    Ok(o) | Err(o) => o,
                };
                let last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("done").to_string();
                self.log(&cmd, String::new(), ok, out);
                self.toast(format!("{cmd}: {last}"), ok);
                self.reload_all();
            }
        }
    }

    pub fn tab(&self) -> &PaneTab {
        self.panes[self.side].tab()
    }

    fn other(&self) -> &PaneTab {
        self.panes[1 - self.side].tab()
    }

    pub fn apply(&mut self, intent: Intent) {
        // Destructive things ask first.
        if let Intent::Delete | Intent::DeleteForever = intent {
            let items = self.tab().targets();
            if items.is_empty() {
                return;
            }
            let to_trash = matches!(intent, Intent::Delete) && self.tab().fs.is_local();
            let list = items.iter().take(12).map(|e| format!("  {}{}", e.name, if e.is_dir { "/" } else { "" })).collect::<Vec<_>>().join("\n");
            let more = if items.len() > 12 { format!("\n  … and {} more", items.len() - 12) } else { String::new() };
            let (title, body) = if to_trash {
                ("Move to the trash", format!("Move {} item(s) to the trash? You can restore them from there (the trash is in the places menu).", items.len()))
            } else if self.tab().fs.is_local() {
                ("Delete for good", format!("Delete {} item(s) for good? They don't go to the trash and can't be brought back.", items.len()))
            } else {
                ("Delete", format!("Delete {} item(s) on the server? Servers have no trash, so they can't be brought back.", items.len()))
            };
            self.modal = Some(Modal::Confirm { title: title.into(), body: format!("{body}\n\n{list}{more}"), then: Intent::DeleteNow(to_trash) });
            return;
        }
        self.run(intent);
    }

    fn run(&mut self, intent: Intent) {
        let s = self.side;
        match intent {
            Intent::DeleteNow(to_trash) => self.delete(to_trash),
            Intent::Trash => {
                self.modal = Some(Modal::Trash { items: None, marked: BTreeSet::new(), query: String::new(), confirm: None });
                self.read_trash();
            }
            Intent::TrashRestore(items) => {
                self.job(format!("Restore {} item(s)", items.len()), "the trash".into(), move |p| {
                    let mut failed = vec![];
                    for i in &items {
                        p.check()?;
                        p.current(&i.orig.to_string_lossy());
                        if let Err(e) = trash::restore(i) {
                            failed.push(e);
                        }
                    }
                    match failed.len() {
                        0 => Ok(format!("Restored {} item(s)", items.len())),
                        n => Err(format!("{n} of {} couldn't be restored:\n{}", items.len(), failed.join("\n"))),
                    }
                });
            }
            Intent::TrashPurge(items) => {
                self.job(format!("Delete {} item(s) for good", items.len()), "the trash".into(), move |p| {
                    for i in &items {
                        trash::purge(i, p)?;
                    }
                    Ok(format!("Deleted {} item(s) from the trash for good", items.len()))
                });
            }
            Intent::Activate(k) => self.side = k,
            Intent::Open(k) => {
                self.side = k;
                let tab = self.panes[k].tab();
                let Some(e) = tab.current().cloned() else { return };
                if e.name == ".." {
                    return self.run(Intent::Up(k));
                }
                let path = fs::join(&tab.dir, &e.name);
                if e.is_dir {
                    self.run(Intent::Go { side: k, fs: None, path, select: None });
                } else {
                    self.open_file(k, &e, None);
                }
            }
            Intent::OpenWith => {
                let Some(entry) = self.tab().current().cloned().filter(|e| !e.is_dir) else {
                    return self.toast("Put the cursor on a file to choose the app it opens with.".into(), false);
                };
                let tab = self.tab();
                let path = PathBuf::from(fs::join(&tab.dir, &entry.name));
                let choices = apps::for_file(&entry.name, Some(path.as_path()).filter(|_| tab.fs.is_local()));
                self.modal = Some(Modal::OpenWith { side: s, entry, choices, query: String::new(), sel: 0, always: false });
            }
            Intent::Launch(k, e, with, kind) => {
                if let Some(kind) = kind {
                    match apps::set_default(&kind, &with) {
                        Ok(()) => self.toast(format!("{} now opens this kind of file ({kind})", with.name), true),
                        Err(err) => self.toast(format!("Couldn't make {} the default: {err}", with.name), false),
                    }
                }
                self.open_file(k, &e, Some(with));
            }
            Intent::Up(k) => {
                let tab = self.panes[k].tab();
                if tab.dir == "/" {
                    return;
                }
                let name = fs::file_name(&tab.dir).to_string();
                let path = fs::parent(&tab.dir);
                self.run(Intent::Go { side: k, fs: None, path, select: Some(name) });
            }
            Intent::Back(k) => {
                let tab = self.panes[k].tab_mut();
                if let Some(prev) = tab.back.pop() {
                    let name = fs::file_name(&tab.dir).to_string();
                    tab.dir = prev;
                    tab.select = Some(name);
                    tab.filter.clear();
                    tab.marked.clear();
                    let a = self.panes[k].active;
                    self.load(k, a);
                }
            }
            Intent::Go { side, fs, path, select } => {
                let tab = self.panes[side].tab_mut();
                let path = if path.len() > 1 { path.trim_end_matches('/').to_string() } else { path };
                if let Some(f) = fs {
                    if !tab.fs.same(&f) {
                        // Another place altogether: nothing of the old one applies.
                        tab.back.clear();
                        tab.marked.clear();
                        tab.filter.clear();
                        tab.shown = None;
                        tab.space = None;
                        tab.dir = path.clone();
                    }
                    tab.fs = f;
                }
                if tab.dir != path {
                    let old = std::mem::replace(&mut tab.dir, path);
                    tab.back.push(old);
                    if tab.back.len() > 100 {
                        tab.back.remove(0);
                    }
                    tab.marked.clear();
                    tab.filter.clear();
                    tab.cursor = 0;
                    tab.offset = 0.0;
                }
                tab.select = select;
                tab.editing = None;
                let a = self.panes[side].active;
                self.load(side, a);
            }
            Intent::Refresh => self.reload_all(),
            Intent::View => self.view(),
            Intent::Edit => {
                if let Some(e) = self.tab().current().cloned().filter(|e| !e.is_dir) {
                    self.open_file(s, &e, None);
                }
            }
            Intent::Transfer(op) => {
                let items = self.tab().targets();
                if items.is_empty() {
                    return self.toast("Put the cursor on a file, or mark some (Insert / Space).".into(), false);
                }
                let dest = if op == Op::Move && items.len() == 1 && self.other().fs.same(&self.tab().fs) && self.other().dir == self.tab().dir {
                    items[0].name.clone()
                } else {
                    self.other().dir.clone()
                };
                self.modal = Some(Modal::Transfer { op, items, dest, overwrite: false });
            }
            Intent::Merge => {
                let mine = self.tab().targets().len();
                // Another server's files are left out unless they're needed.
                if !self.tab().fs.is_local() || (mine < 2 && !self.other().fs.is_local()) {
                    return self.toast("Oximerge compares files on this computer; copy them here first.".into(), false);
                }
                match merge_paths(&self.panes[s], &self.panes[1 - s], s == 0).and_then(|p| apps::oximerge(&p)) {
                    Ok(()) => {}
                    Err(e) => self.toast(e, false),
                }
            }
            Intent::Pack | Intent::Unpack => {
                let pack = matches!(intent, Intent::Pack);
                if !self.tab().fs.is_local() || !self.other().fs.is_local() {
                    return self.toast("Archives work between folders on this computer; copy the files here first.".into(), false);
                }
                let mut items = self.tab().targets();
                if !pack {
                    items.retain(|e| !e.is_dir && fs::split_archive(&e.name).is_some());
                }
                if items.is_empty() {
                    return self.toast(if pack { "Put the cursor on a file, or mark some (Insert / Space)." } else { "Put the cursor on an archive, or mark some (zip, 7z, rar, tar…)." }.into(), false);
                }
                let dest = self.other().dir.clone();
                self.modal = Some(if pack {
                    let name = match &items[..] {
                        [e] if e.ext().is_empty() => e.name.clone(),
                        [e] => e.name[..e.name.len() - e.ext().len() - 1].to_string(),
                        _ => Some(fs::file_name(&self.tab().dir).to_string()).filter(|n| !n.is_empty()).unwrap_or("archive".into()),
                    };
                    Modal::Pack { items, dest: fs::join(&dest, &format!("{name}.zip")), overwrite: false }
                } else {
                    Modal::Unpack { items, dest, overwrite: false, separate: false }
                });
            }
            Intent::Rename => {
                if let Some(e) = self.tab().current().filter(|e| e.name != "..") {
                    self.modal = Some(Modal::Rename { old: e.name.clone(), name: e.name.clone() });
                }
            }
            Intent::NewFolder => self.modal = Some(Modal::NewFolder { name: String::new() }),
            Intent::Delete | Intent::DeleteForever => self.apply(intent),
            Intent::NewTab(k) => {
                let t = self.panes[k].tab();
                let (fs, dir) = (t.fs.clone(), t.dir.clone());
                let id = self.id();
                let p = &mut self.panes[k];
                p.tabs.insert(p.active + 1, PaneTab::new(id, fs, dir));
                p.active += 1;
                self.load(k, self.panes[k].active);
            }
            Intent::CloseTab(k, t) => {
                let p = &mut self.panes[k];
                if p.tabs.len() > 1 && t < p.tabs.len() {
                    p.tabs.remove(t);
                    if p.active >= p.tabs.len() || p.active > t {
                        p.active = p.active.saturating_sub(1);
                    }
                } else if let Some(tab) = p.tabs.get_mut(t).filter(|t| !t.fs.is_local()) {
                    // The last tab of a panel closes back to your home folder.
                    tab.fs = Fs::Local;
                    tab.back.clear();
                    tab.dir = crate::home().to_string_lossy().into_owned();
                    self.load(k, t);
                }
                self.save_ui();
            }
            Intent::SwitchTab(k, t) => {
                if t < self.panes[k].tabs.len() {
                    self.panes[k].active = t;
                    self.side = k;
                    self.save_ui();
                }
            }
            Intent::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                for p in &mut self.panes {
                    for t in &mut p.tabs {
                        t.refilter(self.show_hidden);
                    }
                }
                self.save_ui();
            }
            Intent::Swap => {
                self.panes.swap(0, 1);
                self.side = 1 - self.side;
                self.save_ui();
            }
            Intent::SameFolder => {
                let t = self.tab();
                let (fs, path) = (t.fs.clone(), t.dir.clone());
                self.run(Intent::Go { side: 1 - s, fs: Some(fs), path, select: None });
            }
            Intent::ShowIn(to) => {
                let from = self.panes[1 - to].tab();
                // Towards the other panel: what's under the cursor. Towards
                // this one: the other panel's folder, like Total Commander.
                let (path, select) = if to == s { (from.dir.clone(), None) } else { from.transfer_target() };
                let fs = from.fs.clone();
                self.run(Intent::Go { side: to, fs: Some(fs), path, select });
            }
            Intent::Sort(k, key) => {
                let p = &mut self.panes[k];
                if p.sort == key {
                    p.asc = !p.asc;
                } else {
                    (p.sort, p.asc) = (key, true);
                }
                let (sort, asc) = (p.sort, p.asc);
                for t in &mut p.tabs {
                    t.sort(sort, asc);
                    t.refilter(self.show_hidden);
                }
                self.save_ui();
            }
            Intent::Connect(i) => self.connect(i, s),
            Intent::Connections => self.modal = Some(Modal::Connections { sel: (!self.conns.is_empty()).then_some(0), edit: None, error: None }),
            Intent::Disconnect(k) => {
                let a = self.panes[k].active;
                // The shortcut works anywhere: on a local folder there's nothing to hang up.
                if !self.panes[k].tabs[a].fs.is_local() {
                    self.run(Intent::CloseTab(k, a));
                }
            }
            Intent::UnlockVault => {
                if self.vault.is_none() {
                    self.ask_vault(None);
                }
            }
            Intent::Terminal => {
                let t = self.tab();
                if !t.fs.is_local() {
                    return self.toast("A terminal opens in local folders only.".into(), false);
                }
                let term = std::env::var("TERMINAL").unwrap_or_else(|_| "kitty".into());
                if let Err(e) = std::process::Command::new(&term).current_dir(&t.dir).spawn() {
                    self.toast(format!("Could not start {term}: {e}"), false);
                }
            }
            Intent::Palette => {
                self.palette_open = !self.palette_open;
                self.palette_query.clear();
                self.palette_sel = 0;
            }
            Intent::Zoom(z) => {
                let f = if z == 0.0 { 1.0 } else { (self.ctx.zoom_factor() + z).clamp(0.6, 2.0) };
                self.ctx.set_zoom_factor(f);
            }
            Intent::ToggleActivity => self.show_activity = !self.show_activity,
            Intent::RunCommand => self.run_command(),
            Intent::Search => {
                let t = self.tab();
                self.modal = Some(Modal::Search { query: String::new(), fs: t.fs.clone(), dir: t.dir.clone(), side: s, found: Default::default(), job: None, done: false });
            }
            Intent::Copy(text) => {
                self.ctx.copy_text(text.clone());
                self.toast(format!("Copied {text}"), true);
            }
            Intent::Quit => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Intent::Hotlist => {
                let here = self.tab().dir.clone();
                let sel = self.hotlist.iter().position(|(_, p)| *p == here).unwrap_or(0);
                self.modal = Some(Modal::Hotlist { sel });
            }
            Intent::Drives(side) => {
                let drives = fs::drives();
                let here = &self.panes[side].tab().dir;
                let on = |m: &str| here == m || m == "/" || here.starts_with(&format!("{m}/"));
                // The drive this panel is on: the one with the longest matching path.
                let sel = drives.iter().enumerate().filter_map(|(k, d)| d.mount.as_deref().filter(|m| on(m)).map(|m| (m.len(), k))).max().map_or(0, |(_, k)| k);
                self.modal = Some(Modal::Drives { side, sel, drives });
            }
            Intent::Mount(side, dev) => {
                self.toast(format!("Opening {dev}…"), true);
                self.spawn(move || Msg::Mounted(side, dev.clone(), fs::mount(&dev)));
            }
            Intent::HotlistAdd => {
                let t = self.tab();
                if !t.fs.is_local() {
                    return self.toast("The hotlist keeps folders on this computer; servers are under Connect (Ctrl+F).".into(), false);
                }
                let path = t.dir.clone();
                if !self.hotlist.iter().any(|(_, p)| *p == path) {
                    let name = if path == "/" { "/".to_string() } else { fs::file_name(&path).to_string() };
                    self.hotlist.push((name.clone(), path));
                    match save_hotlist(&self.hotlist) {
                        Ok(()) => self.toast(format!("Added {name} to the hotlist (Ctrl+D)"), true),
                        Err(e) => self.toast(format!("The hotlist couldn't be saved: {e}"), false),
                    }
                }
            }
            Intent::DirSize(k, name) => {
                let tab = self.panes[k].tab_mut();
                if tab.dir_sizes.contains_key(&name) {
                    return;
                }
                tab.dir_sizes.insert(name.clone(), None);
                let (fs, dir, id) = (tab.fs.clone(), tab.dir.clone(), tab.id);
                let path = fs::join(&dir, &name);
                self.spawn(move || Msg::DirSize(id, dir, name, fs::dir_size(&fs, &path, 0)));
            }
        }
    }

    /// Opens a local file with its default app, in the background.
    fn open_default(&self, path: PathBuf) {
        self.spawn(move || {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            Msg::Opened(name, apps::open_default(&path))
        });
    }

    /// Enter / F4 on a file: local files open with their usual app; remote
    /// ones are downloaded first and sent back whenever they're saved.
    /// `with` is the app picked for it, if one was.
    fn open_file(&mut self, side: usize, e: &Entry, with: Option<Launcher>) {
        let tab = self.panes[side].tab();
        let path = fs::join(&tab.dir, &e.name);
        match &tab.fs {
            Fs::Local => {
                let editor = std::env::var("OXIPANE_EDITOR").ok().filter(|v| !v.trim().is_empty());
                let r = match (&with, editor) {
                    (Some(a), _) => a.open(std::path::Path::new(&path)),
                    (None, Some(ed)) => std::process::Command::new(ed).arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string()),
                    (None, None) => return self.open_default(PathBuf::from(path)),
                };
                if let Err(err) = r {
                    self.toast(format!("Couldn't open {}: {err}", e.name), false);
                }
            }
            fs @ Fs::Remote(_) => {
                let fs = fs.clone();
                let n = self.id();
                let dir = fs::temp_dir().join(format!("open-{n}"));
                let local = dir.join(&e.name);
                self.toast(format!("Downloading {}…", e.name), true);
                self.spawn(move || {
                    let r = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| {
                        let mut f = std::fs::File::create(&local).map_err(|e| e.to_string())?;
                        fs.read_into(&path, &mut f)
                    });
                    Msg::Fetched(local, fs, path, with, r)
                });
            }
        }
    }

    /// F3: the internal viewer (text, or a hex dump for binary files).
    fn view(&mut self) {
        let Some(e) = self.tab().current().cloned().filter(|e| !e.is_dir) else { return };
        let path = fs::join(&self.tab().dir, &e.name);
        let fs = self.tab().fs.clone();
        let req = self.id();
        self.viewer = Some(Viewer { title: path.clone(), text: String::new(), loading: true, error: None, req, truncated: false });
        self.spawn(move || {
            const LIMIT: usize = 4 << 20;
            struct Cap(Vec<u8>);
            impl std::io::Write for Cap {
                fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                    if self.0.len() >= LIMIT {
                        return Err(std::io::Error::other("enough"));
                    }
                    self.0.extend_from_slice(b);
                    Ok(b.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let mut cap = Cap(Vec::new());
            let r = fs.read_into(&path, &mut cap);
            let cut = cap.0.len() >= LIMIT;
            if let (Err(e), false) = (&r, cut) {
                return Msg::Viewed(req, Err(e.clone()));
            }
            Msg::Viewed(req, Ok((render(&cap.0), cut)))
        });
    }

    /// Reads the trash in the background for its window.
    fn read_trash(&self) {
        self.spawn(|| Msg::TrashListed(trash::list()));
    }

    fn delete(&mut self, to_trash: bool) {
        let tab = self.tab();
        let items = tab.targets();
        let (fs, dir) = (tab.fs.clone(), tab.dir.clone());
        if to_trash {
            let paths: Vec<String> = items.iter().map(|e| fs::join(&dir, &e.name)).collect();
            self.job(format!("Move {} item(s) to the trash", items.len()), dir, move |p| trash::put(&paths, p));
            self.panes[self.side].tab_mut().marked.clear();
            return;
        }
        let title = format!("Delete {} item(s)", items.len());
        self.job(title, dir.clone(), move |p| {
            for e in &items {
                fs.delete(&fs::join(&dir, &e.name), e.is_dir && !e.is_link, p)?;
            }
            Ok(format!("Deleted {} item(s) from {dir}", items.len()))
        });
        self.panes[self.side].tab_mut().marked.clear();
    }

    fn job(&mut self, title: String, place: String, f: impl FnOnce(&Progress) -> Res<String> + Send + 'static) {
        let id = self.id();
        let progress = Arc::new(Progress::default());
        self.jobs.push(Job { id, title: title.clone(), progress: progress.clone(), started: Instant::now() });
        self.spawn(move || {
            let r = f(&progress);
            Msg::JobDone(id, title, place, r)
        });
    }

    fn connect(&mut self, i: usize, side: usize) {
        let Some(cfg) = self.conns.get(i).cloned() else { return };
        if !cfg.credential_ref.trim().is_empty() && cfg.password.is_empty() {
            // Its password is in Oxivault: unlock it first, as in Oxitrunk.
            self.ask_vault(Some((i, side)));
            return;
        }
        self.connect_cfg(cfg, side, false);
    }

    fn connect_cfg(&mut self, cfg: ConnConfig, side: usize, trust: bool) {
        let id = self.id();
        self.jobs.push(Job { id, title: format!("Connecting to {}", cfg.label()), progress: Arc::new(Progress::default()), started: Instant::now() });
        self.spawn(move || {
            let r = fs::connect(&cfg, trust);
            Msg::Connected(side, cfg, r)
        });
    }

    /// Opens the prompt, waiting for a finger at once when Oxivault takes one.
    fn ask_vault(&mut self, then: Option<(usize, usize)>) {
        // The old prompt's touch is called off before a new one starts.
        self.vault = None;
        self.vault = Some(VaultPrompt { fingerprint: vault::fingerprint_on(), then, ..Default::default() });
        self.touch_vault();
    }

    pub fn touch_vault(&mut self) {
        let Some(v) = &mut self.vault else { return };
        if !v.fingerprint || v.busy || v.touch.is_some() {
            return;
        }
        v.error = None;
        let touch = vault::Touch::default();
        v.touch = Some(vault::Waiting(touch.clone()));
        let then = v.then;
        let mut cfgs = self.conns.clone();
        self.spawn(move || {
            let r = vault::resolve(&mut cfgs, &vault::Key::Finger(touch.clone())).map(|e| (cfgs, e));
            Msg::Touched(touch, r, then)
        });
    }

    pub fn unlock_vault(&mut self) {
        let Some(v) = &mut self.vault else { return };
        v.touch = None;
        v.busy = true;
        v.error = None;
        let key = vault::Key::Master(std::mem::take(&mut v.password));
        let then = v.then;
        let mut cfgs = self.conns.clone();
        self.spawn(move || Msg::Vault(vault::resolve(&mut cfgs, &key).map(|e| (cfgs, e)), then));
    }

    fn run_command(&mut self) {
        let cmd = std::mem::take(&mut self.cmdline).trim().to_string();
        if cmd.is_empty() {
            return;
        }
        let tab = self.tab();
        if let Some(rest) = cmd.strip_prefix("cd ").map(str::trim).or((cmd == "cd").then_some("~")) {
            let base = tab.dir.clone();
            let path = if rest == "~" || rest.is_empty() {
                if tab.fs.is_local() { crate::home().to_string_lossy().into_owned() } else { "/".into() }
            } else if let Some(r) = rest.strip_prefix("~/").filter(|_| tab.fs.is_local()) {
                crate::home().join(r).to_string_lossy().into_owned()
            } else if rest.starts_with('/') {
                rest.to_string()
            } else if rest == ".." {
                fs::parent(&base)
            } else {
                fs::join(&base, rest)
            };
            return self.run(Intent::Go { side: self.side, fs: None, path, select: None });
        }
        if !tab.fs.is_local() {
            return self.toast("Commands run in local folders only; use cd to move around here.".into(), false);
        }
        let dir = tab.dir.clone();
        self.spawn(move || {
            let r = std::process::Command::new("sh").arg("-c").arg(&cmd).current_dir(&dir).stdin(std::process::Stdio::null()).output();
            let r = match r {
                Ok(o) => {
                    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    if o.status.success() { Ok(text) } else { Err(format!("{text}\n{}", o.status)) }
                }
                Err(e) => Err(e.to_string()),
            };
            Msg::Ran(cmd, r)
        });
    }

    pub fn finish_modal(&mut self, ok: bool) {
        let Some(m) = self.modal.take() else { return };
        if !ok {
            if let Modal::Search { job: Some(j), .. } = &m {
                j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        match m {
            Modal::Confirm { then, .. } => self.run(then),
            Modal::Transfer { op, items, dest, overwrite } => {
                let (src, sdir) = (self.tab().fs.clone(), self.tab().dir.clone());
                let other = self.other();
                let dfs = other.fs.clone();
                let dest = dest.trim();
                // A full path is in the other panel's place (this computer or
                // its server); a plain name means right here, under that name.
                let (dfs, dest) = if dest.starts_with('/') {
                    (dfs, dest.to_string())
                } else if let Some(r) = dest.strip_prefix("~/").filter(|_| dfs.is_local()) {
                    (dfs, crate::home().join(r).to_string_lossy().into_owned())
                } else {
                    (src.clone(), fs::join(&sdir, dest))
                };
                let title = format!("{} {} item(s)", if op == Op::Copy { "Copy" } else { "Move" }, items.len());
                let place = dest.clone();
                self.job(title, place, move |p| fs::transfer(op, &src, &sdir, &items, &dfs, &dest, overwrite, p));
                self.panes[self.side].tab_mut().marked.clear();
            }
            Modal::Pack { items, dest, overwrite } => {
                let dir = self.tab().dir.clone();
                let dest = local_path(&dir, &dest);
                self.job(format!("Pack {} item(s)", items.len()), dest.clone(), move |p| fs::pack(&dir, &items, &dest, overwrite, p));
                self.panes[self.side].tab_mut().marked.clear();
            }
            Modal::Unpack { items, dest, overwrite, separate } => {
                let dir = self.tab().dir.clone();
                let dest = local_path(&dir, &dest);
                self.job(format!("Unpack {} archive(s)", items.len()), dest.clone(), move |p| fs::unpack(&dir, &items, &dest, overwrite, separate, p));
                self.panes[self.side].tab_mut().marked.clear();
            }
            Modal::NewFolder { name } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return;
                }
                let t = self.tab();
                let (fs, path) = (t.fs.clone(), fs::join(&t.dir, &name));
                let first = name.split('/').next().unwrap_or(&name).to_string();
                match name.split('/').filter(|p| !p.is_empty()).try_fold(t.dir.clone(), |dir, part| {
                    let p = fs::join(&dir, part);
                    if !fs.is_dir(&p) {
                        fs.mkdir(&p)?;
                    }
                    Ok::<_, String>(p)
                }) {
                    Ok(_) => {
                        self.panes[self.side].tab_mut().select = Some(first);
                        self.reload_all();
                    }
                    Err(e) => self.toast(format!("Couldn't make {path}: {e}"), false),
                }
            }
            Modal::Rename { old, name } => {
                let name = name.trim().to_string();
                if name.is_empty() || name == old {
                    return;
                }
                let t = self.tab();
                let (a, b) = (fs::join(&t.dir, &old), if name.starts_with('/') { name.clone() } else { fs::join(&t.dir, &name) });
                match t.fs.rename(&a, &b) {
                    Ok(()) => {
                        self.panes[self.side].tab_mut().select = Some(fs::file_name(&b).to_string());
                        self.reload_all();
                    }
                    Err(e) => self.toast(format!("Couldn't rename: {e}"), false),
                }
            }
            Modal::SignIn { mut cfg, side, username, password, .. } => {
                // Kept in memory for this session only; nothing is written to disk.
                cfg.username = username.trim().to_string();
                cfg.password = password;
                if let Some(m) = self.conns.iter_mut().find(|m| m.name == cfg.name && m.host == cfg.host) {
                    (m.username, m.password) = (cfg.username.clone(), cfg.password.clone());
                }
                self.connect_cfg(cfg, side, false);
            }
            Modal::TrustHost { cfg, side, .. } => self.connect_cfg(cfg, side, true),
            Modal::Trash { .. } | Modal::OpenWith { .. } | Modal::Connections { .. } | Modal::Search { .. } | Modal::Hotlist { .. } | Modal::Drives { .. } => {}
        }
    }

    /// Saves the connection list (never a password).
    pub fn save_connections(&mut self) -> Res<()> {
        fs::save_connections(&self.conns)
    }

    pub fn start_search(&mut self) {
        let Some(Modal::Search { query, fs, dir, found, job, done, .. }) = &mut self.modal else { return };
        if query.trim().is_empty() {
            return;
        }
        if let Some(j) = job.take() {
            j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *found = Default::default();
        *done = false;
        let p = Arc::new(Progress::default());
        *job = Some(p.clone());
        let (fs, dir, q, out, ctx) = (fs.clone(), dir.clone(), query.trim().to_string(), found.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = fs::search(&fs, &dir, &q, &p, &out, 0);
            p.files.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    fn save_ui(&self) {
        if self.shot.is_some() {
            return;
        }
        let state = UiState {
            panes: self.panes.iter().map(|p| {
                let local: Vec<&PaneTab> = p.tabs.iter().filter(|t| t.fs.is_local()).collect();
                let active = local.iter().position(|t| t.id == p.tab().id).unwrap_or(0);
                (local.iter().map(|t| t.dir.clone()).collect(), active)
            }).collect(),
            sort: self.panes.iter().map(|p| (p.sort, p.asc)).collect(),
            side: self.side,
            show_hidden: self.show_hidden,
        };
        let file = crate::config_file("ui.json");
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(b) = serde_json::to_vec_pretty(&state) {
            let _ = std::fs::write(file, b);
        }
    }

    /// Palette commands.
    pub fn commands(&self) -> Vec<(String, Intent)> {
        let mut v: Vec<(String, Intent)> = vec![
            ("View file (F3)".into(), Intent::View),
            ("Edit / open file (F4)".into(), Intent::Edit),
            ("Open with… / set the default app (Ctrl+O)".into(), Intent::OpenWith),
            ("Copy to the other panel (F5)".into(), Intent::Transfer(Op::Copy)),
            ("Move to the other panel (F6)".into(), Intent::Transfer(Op::Move)),
            ("Compare with Oximerge (Ctrl+M)".into(), Intent::Merge),
            ("Pack into an archive (Alt+F5)".into(), Intent::Pack),
            ("Unpack archive (Alt+F6)".into(), Intent::Unpack),
            ("Sort by name (Ctrl+F3)".into(), Intent::Sort(self.side, SortKey::Name)),
            ("Sort by extension (Ctrl+F4)".into(), Intent::Sort(self.side, SortKey::Ext)),
            ("Sort by date modified (Ctrl+F5)".into(), Intent::Sort(self.side, SortKey::Date)),
            ("Sort by size (Ctrl+F6)".into(), Intent::Sort(self.side, SortKey::Size)),
            ("Rename (Shift+F6)".into(), Intent::Rename),
            ("New folder (F7)".into(), Intent::NewFolder),
            ("Move to the trash (F8)".into(), Intent::Delete),
            ("Delete for good (Shift+F8)".into(), Intent::DeleteForever),
            ("Trash: restore or delete for good".into(), Intent::Trash),
            ("Find files (Alt+F7)".into(), Intent::Search),
            ("Drives for the left panel (Alt+F1)".into(), Intent::Drives(0)),
            ("Drives for the right panel (Alt+F2)".into(), Intent::Drives(1)),
            ("Folder hotlist (Ctrl+D)".into(), Intent::Hotlist),
            ("Add this folder to the hotlist".into(), Intent::HotlistAdd),
            ("Refresh (Ctrl+R)".into(), Intent::Refresh),
            (if self.show_hidden { "Hide hidden files (Ctrl+H)" } else { "Show hidden files (Ctrl+H)" }.into(), Intent::ToggleHidden),
            ("Swap panels (Ctrl+U)".into(), Intent::Swap),
            ("Same folder in the other panel".into(), Intent::SameFolder),
            ("Show in the left panel (Ctrl+Left)".into(), Intent::ShowIn(0)),
            ("Show in the right panel (Ctrl+Right)".into(), Intent::ShowIn(1)),
            ("New tab (Ctrl+T)".into(), Intent::NewTab(self.side)),
            ("Next tab (Ctrl+Tab)".into(), Intent::SwitchTab(self.side, (self.panes[self.side].active + 1) % self.panes[self.side].tabs.len())),
            ("Previous tab (Ctrl+Shift+Tab)".into(), Intent::SwitchTab(self.side, (self.panes[self.side].active + self.panes[self.side].tabs.len() - 1) % self.panes[self.side].tabs.len())),
            ("Close tab (Ctrl+W)".into(), Intent::CloseTab(self.side, self.panes[self.side].active)),
            ("Remote connections… (Ctrl+N)".into(), Intent::Connections),
            ("Disconnect from the server (Ctrl+Shift+N)".into(), Intent::Disconnect(self.side)),
            ("Unlock Oxivault".into(), Intent::UnlockVault),
            ("Open terminal here (F9)".into(), Intent::Terminal),
            ("Toggle activity log".into(), Intent::ToggleActivity),
            ("Copy folder path".into(), Intent::Copy(self.tab().dir.clone())),
            ("Zoom in (Ctrl +)".into(), Intent::Zoom(0.1)),
            ("Zoom out (Ctrl -)".into(), Intent::Zoom(-0.1)),
            ("Reset zoom (Ctrl 0)".into(), Intent::Zoom(0.0)),
            ("Quit (Ctrl+Q)".into(), Intent::Quit),
        ];
        for (i, c) in self.conns.iter().enumerate() {
            v.push((format!("Connect to {}  ({})", c.label(), c.url()), Intent::Connect(i)));
        }
        for (label, path) in places() {
            v.push((format!("Go to {label}  ({path})"), Intent::Go { side: self.side, fs: Some(Fs::Local), path, select: None }));
        }
        v
    }

    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, frames)) = &mut self.shot else { return };
        *frames += 1;
        ctx.request_repaint();
        if *frames == 120 {
            let (tx, rx) = channel();
            let path = path.clone();
            ctx.request_screenshot(move |img| {
                let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                let r = image::save_buffer(&path, &bytes, img.size[0] as u32, img.size[1] as u32, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string());
                tx.send(r).ok();
            });
            self.shot_rx = Some(rx);
        }
        if let Some(r) = self.shot_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if let Err(e) = r {
                eprintln!("oxipane: screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Local folders on show are re-read when something in them is added,
    /// removed or renamed (a download finishing, another program saving).
    fn poll_folders(&mut self) {
        if self.last_folder_poll.elapsed() < Duration::from_millis(800) {
            return;
        }
        self.last_folder_poll = Instant::now();
        for s in 0..2 {
            let a = self.panes[s].active;
            let t = &mut self.panes[s].tabs[a];
            if t.fs.is_local() {
                t.space = fs::disk_space(&t.dir);
            }
            if t.fs.is_local() && !t.loading && t.shown.as_deref() == Some(t.dir.as_str()) && folder_stamp(&t.dir) != t.stamp {
                self.load(s, a);
            }
        }
    }

    /// Remote files open here go back to the server when they're saved.
    fn poll_watched(&mut self) {
        if self.last_watch.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_watch = Instant::now();
        let mut send = Vec::new();
        for w in &mut self.watched {
            let now = std::fs::metadata(&w.local).and_then(|m| m.modified()).ok();
            if now.is_some() && now != w.stamp {
                w.stamp = now;
                send.push((w.local.clone(), w.fs.clone(), w.remote.clone()));
            }
        }
        for (local, fs, remote) in send {
            let name = remote.clone();
            self.spawn(move || {
                let r = std::fs::File::open(&local).map_err(|e| e.to_string()).and_then(|mut f| fs.write_from(&remote, &mut f));
                Msg::Uploaded(name, r)
            });
        }
    }
}

/// The hotlist file in the config folder: one folder per line, `name=path` or just a path.
pub fn parse_hotlist(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| match l.split_once('=') {
            Some((n, p)) if p.trim().starts_with('/') => (n.trim().to_string(), p.trim().to_string()),
            _ => (fs::file_name(l).to_string(), l.to_string()),
        })
        .collect()
}

fn load_hotlist() -> Vec<(String, String)> {
    std::fs::read_to_string(crate::config_file("hotlist.txt")).map(|t| parse_hotlist(&t)).unwrap_or_default()
}

pub fn save_hotlist(list: &[(String, String)]) -> Res<()> {
    let file = crate::config_file("hotlist.txt");
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let text: String = list.iter().map(|(n, p)| format!("{n}={p}\n")).collect();
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))
}

/// What Ctrl+M compares, left first: two or three things selected in the active
/// panel, or one here and what's marked, has the same name or is under the
/// cursor in the other panel. On "..", the two panels' folders.
fn merge_paths(here: &Pane, there: &Pane, here_is_left: bool) -> Res<Vec<String>> {
    let (a, b) = (here.tab(), there.tab());
    let full = |t: &PaneTab, v: Vec<Entry>| v.iter().map(|e| fs::join(&t.dir, &e.name)).collect::<Vec<_>>();
    let mine = a.targets();
    let paths = match &mine[..] {
        [] | [_] => {
            let (x, y) = match mine.first() {
                None => (vec![a.dir.clone()], vec![b.dir.clone()]),
                Some(one) => {
                    let same = b.entries.iter().find(|e| b.marked.is_empty() && e.name == one.name && a.dir != b.dir).cloned();
                    (full(a, mine.clone()), full(b, same.map_or_else(|| b.targets(), |e| vec![e])))
                }
            };
            let mut v = if here_is_left { [x, y].concat() } else { [y, x].concat() };
            v.dedup();
            v
        }
        _ => full(a, mine),
    };
    if paths.len() > 3 {
        return Err("Oximerge compares two or three files or folders; mark fewer.".into());
    }
    Ok(paths)
}

/// A typed local path: full, from home with `~`, or from `base`.
fn local_path(base: &str, typed: &str) -> String {
    let t = typed.trim();
    if t.starts_with('/') {
        t.to_string()
    } else if let Some(r) = t.strip_prefix("~/") {
        crate::home().join(r).to_string_lossy().into_owned()
    } else {
        fs::join(base, t)
    }
}

fn folder_stamp(dir: &str) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|m| m.modified()).ok()
}

/// Text as is; anything with NUL bytes as a hex dump.
fn render(b: &[u8]) -> String {
    if !b[..b.len().min(8192)].contains(&0) {
        return String::from_utf8_lossy(b).into_owned();
    }
    let mut s = String::new();
    for (k, chunk) in b.chunks(16).take(16384).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|c| format!("{c:02x}")).collect();
        let txt: String = chunk.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect();
        s += &format!("{:08x}  {:<48}  {txt}\n", k * 16, hex.join(" "));
    }
    s
}

/// Places for the folder menu: home, your usual folders, the top, and mounted drives.
pub fn places() -> Vec<(String, String)> {
    let home = crate::home();
    let mut v = vec![("Home".to_string(), home.to_string_lossy().into_owned())];
    for n in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos", "Projects"] {
        let p = home.join(n);
        if p.is_dir() {
            v.push((n.to_string(), p.to_string_lossy().into_owned()));
        }
    }
    v.push(("Computer".into(), "/".into()));
    let user = std::env::var("USER").unwrap_or_default();
    for base in [format!("/run/media/{user}"), "/media".into(), "/mnt".into()] {
        if let Ok(rd) = std::fs::read_dir(&base) {
            for d in rd.flatten().filter(|d| d.path().is_dir()) {
                v.push((d.file_name().to_string_lossy().into_owned(), d.path().to_string_lossy().into_owned()));
            }
        }
    }
    v
}

impl App {
    /// Takes in what background work has finished.
    pub(crate) fn take_messages(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.take_messages();
        if self.last_poll.elapsed() >= Duration::from_secs(2) {
            self.last_poll = Instant::now();
            if self.watcher.poll() {
                self.pal = self.watcher.palette;
                self.pal.apply(ctx);
            }
        }
        self.poll_watched();
        self.poll_folders();
        if !self.jobs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        self.screenshot(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let intents = crate::views::draw(self, ui);
        for it in intents {
            self.apply(it);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(fs::temp_dir());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_sorting_filter_and_targets() {
        let e = |n: &str, d: bool, s: u64| Entry { name: n.into(), is_dir: d, is_link: false, size: s, modified: None, mode: None };
        let mut t = PaneTab::new(1, Fs::Local, "/x".into());
        t.entries = vec![e("b.txt", false, 5), e("Zed", true, 0), e(".hid", false, 1), e("a.rs", false, 9)];
        t.sort(SortKey::Name, true);
        t.refilter(false);
        let shown: Vec<&str> = t.view.iter().map(|&k| t.entries[k].name.as_str()).collect();
        assert_eq!(shown, ["..", "Zed", "a.rs", "b.txt"]);
        t.sort(SortKey::Size, false);
        t.refilter(true);
        let shown: Vec<&str> = t.view.iter().map(|&k| t.entries[k].name.as_str()).collect();
        assert_eq!(shown, ["..", "Zed", "a.rs", "b.txt", ".hid"]);
        t.filter = "*.rs".into();
        t.refilter(true);
        assert_eq!(t.current().unwrap().name, "a.rs");
        assert_eq!(t.targets().len(), 1);
        t.marked.insert("b.txt".into());
        t.marked.insert("Zed".into());
        assert_eq!(t.targets().len(), 2);
        t.cursor = 0;
        t.marked.clear();
        assert!(t.targets().is_empty(), ".. is never a target");
        // Ctrl+M in Oximerge.
        let pane = |dir: &str, names: &[&str], cursor: usize, marked: &[&str]| {
            let mut t = PaneTab::new(1, Fs::Local, dir.into());
            t.entries = names.iter().map(|n| e(n, false, 1)).collect();
            t.sort(SortKey::Name, true);
            t.refilter(true);
            t.cursor = cursor;
            t.marked = marked.iter().map(|m| m.to_string()).collect();
            Pane { tabs: vec![t], active: 0, sort: SortKey::Name, asc: true }
        };
        let (l, r) = (pane("/l", &["a", "b"], 1, &[]), pane("/r", &["a", "c"], 2, &[]));
        assert_eq!(merge_paths(&l, &r, true).unwrap(), ["/l/a", "/r/a"], "the same name comes first");
        assert_eq!(merge_paths(&r, &l, false).unwrap(), ["/l/a", "/r/c"], "left stays left");
        assert_eq!(merge_paths(&l, &pane("/r", &["a", "c", "d"], 0, &["c", "d"]), true).unwrap(), ["/l/a", "/r/c", "/r/d"]);
        assert_eq!(merge_paths(&l, &pane("/r", &["x"], 0, &[]), true).unwrap(), ["/l/a"], "Oximerge asks for the other");
        assert_eq!(merge_paths(&l, &l, true).unwrap(), ["/l/a"], "never with itself");
        assert_eq!(merge_paths(&pane("/l", &["a"], 0, &[]), &r, true).unwrap(), ["/l", "/r"], "on .. the folders");
        assert_eq!(merge_paths(&pane("/l", &["a", "b", "c"], 0, &["a", "c"]), &r, true).unwrap(), ["/l/a", "/l/c"]);
        assert!(merge_paths(&pane("/l", &["a", "b", "c", "d"], 0, &["a", "b", "c", "d"]), &r, true).is_err());
        // Ctrl+Left/Right: "..", a folder, and a file.
        t.dir = "/x/y".into();
        t.filter.clear();
        t.refilter(false);
        t.cursor = 0;
        assert_eq!(t.transfer_target(), ("/x".to_string(), Some("y".to_string())));
        t.cursor = 1;
        assert_eq!(t.transfer_target(), ("/x/y/Zed".to_string(), None));
        t.cursor = 2;
        assert_eq!(t.transfer_target(), ("/x/y".to_string(), Some("a.rs".to_string())));
        let (free, total) = fs::disk_space("/").unwrap();
        assert!(total > 0 && free <= total);
        assert!(fs::disk_space("/no/such/folder").is_none());
        assert!(render(b"a\0b").starts_with("00000000  61 00 62"));
        let h = parse_hotlist("# c\nWork=/home/u/work\n/srv/data\n");
        assert_eq!(h, [("Work".to_string(), "/home/u/work".to_string()), ("data".to_string(), "/srv/data".to_string())]);
    }
}
