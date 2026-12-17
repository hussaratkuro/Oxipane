//! Drawing: two Total Commander panels in the Oxitrunk/Oxivault look
//! (wallbash colours, Noto Sans, Nerd Font icons, the same toolbar, modals,
//! palette and toasts). Views move the cursor and marks themselves and
//! record everything else as an `Intent`.

use crate::apps::Launcher;
use crate::trash::TrashItem;
use crate::app::{places, App, Intent, Modal, PaneTab, SortKey};
use crate::fs::{self, ConnConfig, Entry, Fs, Op};
use crate::theme::Palette;
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Id, Key, Layout, Margin, Modifiers, Painter, Pos2, Rect, RichText, Sense, Stroke, Ui, UiBuilder,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const ROW_H: f32 = 24.0;
const DIGITS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];

/// The same fonts as Oxitrunk: Noto Sans for the UI, JetBrains Mono for
/// text, a medium weight for headings, and the Nerd Font for icons.
pub fn install_fonts(ctx: &egui::Context) {
    let home = crate::home();
    let mut f = FontDefinitions::default();
    let noto = |n: &str| std::path::PathBuf::from(format!("/usr/share/fonts/noto/{n}"));
    let jb = |n: &str| home.join(".local/share/fonts/JetBrainsMono").join(n);
    let mut load = |name: &str, paths: &[std::path::PathBuf]| -> Option<String> {
        let bytes = paths.iter().find_map(|p| std::fs::read(p).ok())?;
        f.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
        Some(name.to_string())
    };
    let sans = load("sans", &[noto("NotoSans-Regular.ttf")]);
    let sans_medium = load("sans-medium", &[noto("NotoSans-Medium.ttf"), noto("NotoSans-Bold.ttf")]);
    let icons = load("icons", &[jb("JetBrainsMonoNerdFontPropo-Regular.ttf")]);
    let mono_font = load("mono", &[jb("JetBrainsMonoNerdFontMono-Regular.ttf")]);
    let defaults = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: Option<String>| first.into_iter().chain(icons.clone()).chain(defaults.iter().cloned()).collect::<Vec<_>>();
    f.families.insert(FontFamily::Proportional, chain(sans.clone()));
    f.families.insert(FontFamily::Name("medium".into()), chain(sans_medium.or(sans)));
    let mono_defaults = f.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    f.families.insert(FontFamily::Monospace, mono_font.into_iter().chain(icons.clone()).chain(mono_defaults).collect());
    // The desktop's own fonts go first; these stay as the fallback.
    crate::sysfont::install(ctx, f);
}

fn prop(size: f32) -> FontId {
    FontId::proportional(size)
}
fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}
fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

fn primary(text: &str, pal: &Palette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).color(pal.on_accent)).fill(pal.mauve)
}

/// Icon and colour for a list entry.
fn entry_icon(e: &Entry, pal: &Palette) -> (&'static str, Color32) {
    if e.name == ".." {
        return ("\u{f062}", pal.overlay1);
    }
    if e.is_dir {
        return (if e.is_link { "\u{f0c1}" } else { "\u{f07b}" }, pal.blue);
    }
    if e.is_link {
        return ("\u{f0c1}", pal.teal);
    }
    let ext = e.ext().to_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => ("\u{f1c5}", pal.pink),
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "tgz" => ("\u{f1c6}", pal.peach),
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" => ("\u{f1c7}", pal.mauve),
        "mp4" | "mkv" | "webm" | "avi" | "mov" => ("\u{f1c8}", pal.mauve),
        "pdf" => ("\u{f1c1}", pal.red),
        "rs" | "c" | "h" | "cpp" | "py" | "js" | "ts" | "go" | "java" | "sh" | "toml" | "json" | "yaml" | "yml" | "html" | "css" | "php" | "lua" => ("\u{f1c9}", pal.green),
        "txt" | "md" | "log" | "conf" | "ini" | "cfg" => ("\u{f15c}", pal.subtext0),
        _ if e.mode.is_some_and(|m| m & 0o111 != 0) => ("\u{f013}", pal.green),
        _ => ("\u{f15b}", pal.subtext0),
    }
}

fn date(t: Option<std::time::SystemTime>) -> String {
    t.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn home_short(p: &str) -> String {
    let home = crate::home().to_string_lossy().into_owned();
    match p.strip_prefix(&home) {
        Some(r) if r.is_empty() || r.starts_with('/') => format!("~{r}"),
        _ => p.to_string(),
    }
}

fn tail(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let rev: Vec<char> = s.chars().rev().take(n - 1).collect();
    format!("…{}", rev.into_iter().rev().collect::<String>())
}

pub fn draw(app: &mut App, ui: &mut Ui) -> Vec<Intent> {
    let mut out = Vec::new();
    let pal = app.pal;
    let ctx = ui.ctx().clone();
    keyboard(app, &ctx, &mut out);
    let theme_name = if pal == Palette::mocha() { "Catppuccin" } else { "Wallbash" };

    egui::Panel::top("toolbar")
        .exact_size(58.0)
        .frame(egui::Frame::NONE.fill(pal.crust).inner_margin(Margin::symmetric(14, 4)))
        .show_separator_line(false)
        .show(ui, |ui| toolbar(app, ui, &pal, &mut out));

    egui::Panel::bottom("status")
        .exact_size(24.0)
        .frame(egui::Frame::NONE.fill(pal.crust).inner_margin(Margin::symmetric(10, 0)))
        .show_separator_line(false)
        .show(ui, |ui| status_bar(app, ui, &pal, theme_name, &mut out));

    egui::Panel::bottom("fkeys")
        .exact_size(34.0)
        .frame(egui::Frame::NONE.fill(pal.crust).inner_margin(Margin::symmetric(6, 3)))
        .show_separator_line(false)
        .show(ui, |ui| fkeys(ui, &pal, &mut out));

    egui::Panel::bottom("cmdline")
        .exact_size(32.0)
        .frame(egui::Frame::NONE.fill(pal.crust).inner_margin(Margin::symmetric(10, 4)))
        .show_separator_line(false)
        .show(ui, |ui| cmdline(app, ui, &pal, &mut out));

    if app.show_activity {
        let acts = &app.activity;
        egui::Panel::bottom("activity")
            .resizable(true)
            .default_size(200.0)
            .frame(egui::Frame::NONE.fill(pal.mantle).inner_margin(Margin::same(8)))
            .show(ui, |ui| activity_panel(acts, ui, &pal));
    }

    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(pal.crust).inner_margin(Margin::symmetric(6, 2))).show(ui, |ui| {
        if app.viewer.is_some() {
            viewer(app, ui, &pal);
            return;
        }
        let full = ui.available_rect_before_wrap();
        let gap = 6.0;
        let w = (full.width() - gap) / 2.0;
        for k in 0..2 {
            let r = Rect::from_min_size(Pos2::new(full.left() + k as f32 * (w + gap), full.top()), vec2(w, full.height()));
            ui.scope_builder(UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)).id_salt(("pane", k)), |ui| pane(app, k, ui, &pal, &mut out));
        }
    });

    modals(app, &ctx, &pal, &mut out);
    palette(app, &ctx, &pal, &mut out);
    jobs(app, &ctx, &pal);
    toast(app, &ctx, &pal);
    out
}

fn keyboard(app: &mut App, ctx: &egui::Context, out: &mut Vec<Intent>) {
    let modal = app.modal.is_some() || app.vault.is_some() || app.palette_open;
    // egui moves keyboard focus onto buttons with Tab and the arrows; the
    // panels own those keys, so outside dialogs only a text field keeps focus.
    let typing = ctx.text_edit_focused();
    if !modal && !typing {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }
    ctx.input_mut(|i| {
        if i.consume_key(Modifiers::COMMAND, Key::P) && app.vault.is_none() {
            out.push(Intent::Palette);
        }
        if i.consume_key(Modifiers::COMMAND, Key::Q) {
            out.push(Intent::Quit);
        }
        if i.consume_key(Modifiers::COMMAND, Key::Equals) || i.consume_key(Modifiers::COMMAND, Key::Plus) {
            out.push(Intent::Zoom(0.1));
        }
        if i.consume_key(Modifiers::COMMAND, Key::Minus) {
            out.push(Intent::Zoom(-0.1));
        }
        if i.consume_key(Modifiers::COMMAND, Key::Num0) {
            out.push(Intent::Zoom(0.0));
        }
        // Tabs, all on the main keys and also while typing in a field:
        // Ctrl+1…9 picks one, Ctrl+(Shift+)Tab steps.
        if !modal && app.viewer.is_none() {
            let s = app.side;
            let (at, tabs) = (app.panes[s].active, app.panes[s].tabs.len());
            if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab) {
                out.push(Intent::SwitchTab(s, (at + tabs - 1) % tabs));
            }
            if i.consume_key(Modifiers::COMMAND, Key::Tab) {
                out.push(Intent::SwitchTab(s, (at + 1) % tabs));
            }
            for (t, key) in DIGITS.into_iter().enumerate() {
                if i.consume_key(Modifiers::COMMAND, key) {
                    out.push(Intent::SwitchTab(s, t));
                }
            }
        }
        if modal || typing {
            return;
        }
        if app.viewer.is_some() {
            if i.consume_key(Modifiers::NONE, Key::Escape) || i.consume_key(Modifiers::NONE, Key::F3) || i.consume_key(Modifiers::NONE, Key::Q) {
                app.viewer = None;
            }
            return;
        }
        let s = app.side;
        let keys: &[(Modifiers, Key, Intent)] = &[
            // Before the plain keys, which would match with Alt held too.
            (Modifiers::ALT, Key::F1, Intent::Drives(0)),
            (Modifiers::ALT, Key::F2, Intent::Drives(1)),
            (Modifiers::ALT, Key::F5, Intent::Pack),
            (Modifiers::ALT, Key::F6, Intent::Unpack),
            (Modifiers::ALT, Key::F7, Intent::Search),
            (Modifiers::COMMAND, Key::F3, Intent::Sort(s, SortKey::Name)),
            (Modifiers::COMMAND, Key::F4, Intent::Sort(s, SortKey::Ext)),
            (Modifiers::COMMAND, Key::F5, Intent::Sort(s, SortKey::Date)),
            (Modifiers::COMMAND, Key::F6, Intent::Sort(s, SortKey::Size)),
            (Modifiers::NONE, Key::F3, Intent::View),
            (Modifiers::NONE, Key::F4, Intent::Edit),
            (Modifiers::NONE, Key::F5, Intent::Transfer(Op::Copy)),
            (Modifiers::SHIFT, Key::F6, Intent::Rename),
            (Modifiers::NONE, Key::F2, Intent::Rename),
            (Modifiers::NONE, Key::F6, Intent::Transfer(Op::Move)),
            (Modifiers::NONE, Key::F7, Intent::NewFolder),
            (Modifiers::SHIFT, Key::F8, Intent::DeleteForever),
            (Modifiers::SHIFT, Key::Delete, Intent::DeleteForever),
            (Modifiers::NONE, Key::F8, Intent::Delete),
            (Modifiers::NONE, Key::F9, Intent::Terminal),
            (Modifiers::NONE, Key::Delete, Intent::Delete),
            (Modifiers::NONE, Key::Enter, Intent::Open(s)),
            (Modifiers::ALT, Key::ArrowLeft, Intent::Back(s)),
            (Modifiers::COMMAND, Key::ArrowLeft, Intent::ShowIn(0)),
            (Modifiers::COMMAND, Key::ArrowRight, Intent::ShowIn(1)),
            (Modifiers::COMMAND, Key::O, Intent::OpenWith),
            (Modifiers::COMMAND, Key::M, Intent::Merge),
            (Modifiers::COMMAND, Key::R, Intent::Refresh),
            (Modifiers::COMMAND, Key::H, Intent::ToggleHidden),
            (Modifiers::COMMAND, Key::U, Intent::Swap),
            (Modifiers::COMMAND, Key::T, Intent::NewTab(s)),
            (Modifiers::COMMAND, Key::W, Intent::CloseTab(s, app.panes[s].active)),
            (Modifiers::COMMAND, Key::F, Intent::Connections),
            (Modifiers::COMMAND, Key::D, Intent::Hotlist),
            // Before Ctrl+N: a shortcut without Shift also matches with it held.
            (Modifiers::COMMAND | Modifiers::SHIFT, Key::N, Intent::Disconnect(s)),
            (Modifiers::COMMAND, Key::N, Intent::Connections),
        ];
        for (m, k, it) in keys {
            if i.consume_key(*m, *k) {
                out.push(it.clone());
            }
        }
        if i.consume_key(Modifiers::NONE, Key::Tab) {
            app.side = 1 - app.side;
        }
        if i.consume_key(Modifiers::COMMAND, Key::L) {
            let t = app.panes[s].tab_mut();
            t.editing = Some(t.dir.clone());
        }
        let hidden = app.show_hidden;
        let tab = app.panes[s].tab_mut();
        if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::A) {
            tab.marked.clear();
        }
        if i.consume_key(Modifiers::COMMAND, Key::A) {
            tab.marked = tab.view.iter().map(|&k| tab.entries[k].name.clone()).filter(|n| n != "..").collect();
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            if !tab.filter.is_empty() {
                tab.filter.clear();
                tab.refilter(hidden);
            } else {
                tab.marked.clear();
            }
        }
        if i.consume_key(Modifiers::NONE, Key::Backspace) {
            if tab.filter.is_empty() {
                out.push(Intent::Up(s));
            } else {
                tab.filter.pop();
                tab.refilter(hidden);
            }
        }
        let n = tab.view.len();
        if n == 0 {
            return;
        }
        let page = ((tab.view_h / ROW_H) as usize).saturating_sub(1).max(1);
        let mut moved = None;
        for (shift, key, to) in [
            (false, Key::ArrowDown, (tab.cursor + 1).min(n - 1)),
            (false, Key::ArrowUp, tab.cursor.saturating_sub(1)),
            (false, Key::PageDown, (tab.cursor + page).min(n - 1)),
            (false, Key::PageUp, tab.cursor.saturating_sub(page)),
            (false, Key::Home, 0),
            (false, Key::End, n - 1),
            (true, Key::ArrowDown, (tab.cursor + 1).min(n - 1)),
            (true, Key::ArrowUp, tab.cursor.saturating_sub(1)),
            (true, Key::PageDown, (tab.cursor + page).min(n - 1)),
            (true, Key::PageUp, tab.cursor.saturating_sub(page)),
        ] {
            if i.consume_key(if shift { Modifiers::SHIFT } else { Modifiers::NONE }, key) {
                moved = Some((to, shift));
            }
        }
        // Insert and Space mark the entry and step down, like Total Commander.
        let mut stepped = false;
        if i.consume_key(Modifiers::NONE, Key::Insert) {
            toggle(tab, tab.cursor);
            moved = Some(((tab.cursor + 1).min(n - 1), false));
            stepped = true;
        }
        if i.consume_key(Modifiers::NONE, Key::Space) {
            toggle(tab, tab.cursor);
            stepped = true;
            // Space on a folder also counts its size, like Total Commander.
            if let Some(e) = tab.current().filter(|e| e.is_dir && e.name != ".." && tab.marked.contains(&e.name)) {
                out.push(Intent::DirSize(s, e.name.clone()));
            }
        }
        if let Some((to, shift)) = moved {
            if shift {
                // Shift+arrows mark what the cursor passes over.
                let (a, b) = if to >= tab.cursor { (tab.cursor, to) } else { (to + 1, tab.cursor + 1) };
                for k in a..b.min(n) {
                    toggle(tab, k);
                }
            }
            tab.cursor = to;
            tab.reveal = true;
        }
        // Typing letters filters the panel (Esc clears it).
        let typed: String = i
            .events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Text(t) if !i.modifiers.ctrl && !i.modifiers.alt && !(stepped && t == " ") => Some(t.clone()),
                _ => None,
            })
            .collect();
        let typed = typed.trim_start().to_string();
        if !typed.is_empty() {
            tab.filter += &typed;
            tab.refilter(hidden);
        }
    });
}

fn toggle(tab: &mut PaneTab, k: usize) {
    let Some(name) = tab.view.get(k).map(|&i| tab.entries[i].name.clone()) else { return };
    if name == ".." {
        return;
    }
    if !tab.marked.remove(&name) {
        tab.marked.insert(name);
    }
}

/// Oxitrunk's toolbar button: label above, icon below, optional badge.
fn tool(ui: &mut Ui, icon: &str, label: &str, enabled: bool, badge: Option<usize>, pal: &Palette, tip: &str) -> bool {
    let compact = ui.data(|d| d.get_temp::<bool>(Id::unique("compact"))).unwrap_or(false);
    let (rect, resp) = ui.allocate_exact_size(vec2(if compact { 34.0 } else { 56.0 }, 46.0), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    if enabled && resp.hovered() {
        p.rect_filled(rect, CornerRadius::same(4), pal.surface0.gamma_multiply(0.7));
    }
    let c = if enabled { pal.subtext1 } else { pal.overlay0 };
    if !compact {
        p.text(rect.center_top() + vec2(0.0, 11.0), Align2::CENTER_CENTER, label, prop(11.5), c);
    }
    p.text(rect.center_top() + vec2(0.0, if compact { 23.0 } else { 31.0 }), Align2::CENTER_CENTER, icon, prop(17.0), if enabled { pal.text } else { pal.overlay0 });
    if let Some(n) = badge.filter(|n| *n > 0) {
        let b = Rect::from_center_size(rect.center_top() + vec2(15.0, 26.0), vec2(if n > 9 { 22.0 } else { 16.0 }, 14.0));
        p.rect_filled(b, CornerRadius::same(7), pal.mauve);
        p.text(b.center(), Align2::CENTER_CENTER, n.to_string(), medium(10.0), pal.on_accent);
    }
    let resp = resp.on_hover_text(if compact { format!("{label}: {tip}") } else { tip.to_string() });
    enabled && resp.clicked()
}

/// Small caption above a name with ▾, like Oxitrunk's repository picker.
fn picker(ui: &mut Ui, caption: &str, value: &str, pal: &Palette, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(RichText::new(caption).size(11.0).color(pal.overlay1));
        let r = ui.add(egui::Button::new(RichText::new(format!("{value}  \u{f078}")).font(medium(14.5)).color(pal.text)).frame(false));
        egui::Popup::menu(&r).show(add);
    });
}

fn places_menu(ui: &mut Ui, side: usize, conns: &[ConnConfig], pal: &Palette, out: &mut Vec<Intent>) {
    ui.set_min_width(240.0);
    ui.label(RichText::new("PLACES").font(medium(11.0)).color(pal.subtext1));
    for (label, path) in places() {
        let icon = if label == "Home" {
            "\u{f015}"
        } else if label == "Computer" {
            "\u{f0a0}"
        } else if path.starts_with("/run/media") || path.starts_with("/mnt") || path.starts_with("/media") {
            "\u{f287}"
        } else {
            "\u{f07b}"
        };
        if ui.button(format!("{icon}  {label}")).on_hover_text(&path).clicked() {
            out.push(Intent::Go { side, fs: Some(Fs::Local), path, select: None });
        }
    }
    if ui.button("\u{f0a0}  Drives…").on_hover_text("Every disk and USB drive, also ones not open yet (Alt+F1 / Alt+F2)").clicked() {
        out.push(Intent::Drives(side));
    }
    if ui.button("\u{f014}  Trash").on_hover_text("Restore or delete for good what's in the trash").clicked() {
        out.push(Intent::Trash);
    }
    ui.separator();
    ui.label(RichText::new("SERVERS").font(medium(11.0)).color(pal.subtext1));
    for (i, c) in conns.iter().enumerate() {
        let lock = if c.credential_ref.trim().is_empty() { "" } else { "  \u{f023}" };
        if ui.button(format!("\u{f233}  {}{lock}", c.label())).on_hover_text(c.url()).clicked() {
            out.push(Intent::Activate(side));
            out.push(Intent::Connect(i));
        }
    }
    if ui.button("\u{f067}  Remote connections…").clicked() {
        out.push(Intent::Activate(side));
        out.push(Intent::Connections);
    }
}

fn toolbar(app: &mut App, ui: &mut Ui, pal: &Palette, out: &mut Vec<Intent>) {
    let full = ui.max_rect();
    let s = app.side;
    let tab = app.tab();
    let remote = !tab.fs.is_local();
    let compact = full.width() < 1100.0;
    ui.data_mut(|d| d.insert_temp(Id::unique("compact"), compact));
    // Left: where the active panel is (the path bars show it too, so it goes first when space is short).
    if full.width() >= 760.0 {
    ui.scope_builder(UiBuilder::new().max_rect(full).layout(Layout::left_to_right(Align::Center)), |ui| {
        let caption = if s == 0 { "left panel" } else { "right panel" };
        let value = match &tab.fs {
            Fs::Local => home_short(&tab.dir),
            Fs::Remote(r) => format!("{} · {}", r.cfg.label(), tab.dir),
        };
        let conns = app.conns.clone();
        picker(ui, caption, &tail(&value, if compact { 22 } else { 34 }), pal, |ui| places_menu(ui, s, &conns, pal, out));
    });
    }
    // Centre: the main actions.
    let center = Rect::from_center_size(full.center(), vec2(8.0 * if compact { 38.0 } else { 60.0 } + 20.0, full.height()));
    let connected = app.panes.iter().flat_map(|p| &p.tabs).filter(|t| !t.fs.is_local()).count();
    let marked = app.tab().marked.len();
    ui.scope_builder(UiBuilder::new().max_rect(center).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if tool(ui, "\u{f0c5}", "Copy", true, Some(marked), pal, "Copy to the other panel (F5)") {
            out.push(Intent::Transfer(Op::Copy));
        }
        if tool(ui, "\u{f0c4}", "Move", true, None, pal, "Move to the other panel (F6)") {
            out.push(Intent::Transfer(Op::Move));
        }
        if tool(ui, "\u{f07b}", "Folder", true, None, pal, "New folder (F7)") {
            out.push(Intent::NewFolder);
        }
        if tool(ui, "\u{f1f8}", "Delete", true, None, pal, "Move to the trash (F8); Shift+F8 deletes for good") {
            out.push(Intent::Delete);
        }
        if tool(ui, "\u{f002}", "Find", true, None, pal, "Find files below this folder (Alt+F7)") {
            out.push(Intent::Search);
        }
        ui.add_space(4.0);
        let (sep, _) = ui.allocate_exact_size(vec2(1.0, 34.0), Sense::hover());
        ui.painter().rect_filled(sep, CornerRadius::ZERO, pal.surface1);
        if tool(ui, "\u{f233}", "Connect", true, Some(connected), pal, "SFTP / FTP connections; passwords come from Oxivault (Ctrl+F)") {
            out.push(Intent::Connections);
        }
        if tool(ui, "\u{f0ec}", "Swap", true, None, pal, "Swap the panels (Ctrl+U)") {
            out.push(Intent::Swap);
        }
        if tool(ui, ">_", "Terminal", !remote, None, pal, "Open a terminal in this folder (F9)") {
            out.push(Intent::Terminal);
        }
    });
    // Right: palette, refresh, hidden files.
    ui.scope_builder(UiBuilder::new().max_rect(full).layout(Layout::right_to_left(Align::Center)), |ui| {
        if ui.add(egui::Button::new(RichText::new("\u{f0c9}").size(15.0)).frame(false)).on_hover_text("Command palette (Ctrl+P)").clicked() {
            out.push(Intent::Palette);
        }
        if ui.add(egui::Button::new(RichText::new("\u{f021}").size(15.0)).frame(false)).on_hover_text("Refresh (Ctrl+R)").clicked() {
            out.push(Intent::Refresh);
        }
        let (icon, tip) = if app.show_hidden { ("\u{f06e}", "Hidden files are shown (Ctrl+H)") } else { ("\u{f070}", "Hidden files are hidden (Ctrl+H)") };
        if ui.add(egui::Button::new(RichText::new(icon).size(15.0).color(if app.show_hidden { pal.mauve } else { pal.text })).frame(false)).on_hover_text(tip).clicked() {
            out.push(Intent::ToggleHidden);
        }
        if let Some(j) = app.jobs.first() {
            ui.spinner();
            ui.label(RichText::new(&j.title).size(12.0).color(pal.subtext0));
        }
    });
}

fn pane(app: &mut App, k: usize, ui: &mut Ui, pal: &Palette, out: &mut Vec<Intent>) {
    let active = app.side == k && app.viewer.is_none();
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.base);
    if active {
        ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, pal.mauve.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    }
    let conns = app.conns.clone();
    let hidden = app.show_hidden;
    let p = &mut app.panes[k];
    ui.spacing_mut().item_spacing.y = 0.0;

    // Folder tabs.
    let (bar, _) = ui.allocate_exact_size(vec2(rect.width(), 32.0), Sense::hover());
    ui.scope_builder(UiBuilder::new().max_rect(bar.shrink2(vec2(6.0, 0.0))).layout(Layout::left_to_right(Align::Max)), |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let n = p.tabs.len();
        let w = ((ui.available_width() - 30.0) / n as f32).clamp(60.0, 180.0);
        for (t, tab) in p.tabs.iter().enumerate() {
            let on = t == p.active;
            let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
            let pt = ui.painter_at(r);
            let round = CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 };
            if on {
                pt.rect_filled(r, round, pal.surface0);
            } else if resp.hovered() {
                pt.rect_filled(r, round, pal.mantle);
            }
            if on && active {
                pt.rect_filled(Rect::from_min_size(r.left_top(), vec2(r.width(), 2.0)), CornerRadius::ZERO, pal.mauve);
            }
            let icon = if tab.fs.is_local() { "\u{f07b}" } else { "\u{f233}" };
            let y = r.center().y;
            pt.text(Pos2::new(r.left() + 10.0, y), Align2::LEFT_CENTER, icon, prop(11.5), if on { pal.mauve } else { pal.overlay1 });
            let clip = ui.painter_at(Rect::from_min_max(r.min, Pos2::new(r.right() - 20.0, r.bottom())));
            clip.text(Pos2::new(r.left() + 26.0, y), Align2::LEFT_CENTER, tab.title(), medium(12.5), if on { pal.text } else { pal.subtext0 });
            let x = Rect::from_center_size(Pos2::new(r.right() - 11.0, y), vec2(14.0, 14.0));
            let xr = ui.interact(x, ui.scope_id().with(("close", k, t)), Sense::click());
            if (n > 1 || !tab.fs.is_local()) && (on || resp.hovered() || xr.hovered()) {
                pt.text(x.center(), Align2::CENTER_CENTER, "\u{f00d}", prop(10.0), if xr.hovered() { pal.red } else { pal.overlay1 });
            }
            if xr.clicked() {
                out.push(Intent::CloseTab(k, t));
            } else if resp.clicked() {
                out.push(Intent::SwitchTab(k, t));
            } else if resp.middle_clicked() {
                out.push(Intent::CloseTab(k, t));
            }
            let key = if t < DIGITS.len() { format!("  (Ctrl+{})", t + 1) } else { String::new() };
            resp.on_hover_text(match &tab.fs {
                Fs::Local => format!("{}{key}", tab.dir),
                Fs::Remote(r) => format!("{}{}{key}", r.cfg.url(), tab.dir),
            });
        }
        if ui.add(egui::Button::new(RichText::new("\u{f067}").size(12.0).color(pal.overlay1)).frame(false)).on_hover_text("New tab (Ctrl+T)").clicked() {
            out.push(Intent::NewTab(k));
        }
    });

    let tab = p.tab_mut();

    // Location: places button, back and up, then the path as clickable parts.
    let (loc, _) = ui.allocate_exact_size(vec2(rect.width(), 34.0), Sense::hover());
    ui.painter().rect_filled(loc.shrink2(vec2(6.0, 3.0)), CornerRadius::same(4), pal.crust);
    ui.scope_builder(UiBuilder::new().max_rect(loc.shrink2(vec2(12.0, 3.0))).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let icon = match &tab.fs {
            Fs::Local if tab.dir.starts_with(&*crate::home().to_string_lossy()) => "\u{f015}",
            Fs::Local => "\u{f0a0}",
            Fs::Remote(_) => "\u{f233}",
        };
        let r = ui.add(egui::Button::new(RichText::new(format!("{icon} \u{f078}")).size(12.5).color(pal.mauve)).frame(false)).on_hover_text("Places and servers");
        egui::Popup::menu(&r).show(|ui| places_menu(ui, k, &conns, pal, out));
        if ui.add(egui::Button::new(RichText::new("\u{f060}").size(12.0).color(if tab.back.is_empty() { pal.overlay0 } else { pal.subtext1 })).frame(false)).on_hover_text("Back (Alt+Left)").clicked() {
            out.push(Intent::Back(k));
        }
        if ui.add(egui::Button::new(RichText::new("\u{f062}").size(12.0).color(pal.subtext1)).frame(false)).on_hover_text("Up (Backspace)").clicked() {
            out.push(Intent::Up(k));
        }
        ui.add_space(4.0);
        if let Fs::Remote(rm) = &tab.fs {
            ui.label(RichText::new(format!(" {} ", rm.cfg.label())).font(medium(12.0)).color(pal.on_accent).background_color(pal.teal)).on_hover_text(rm.cfg.url());
            if ui.add(egui::Button::new(RichText::new("\u{f127}").size(12.0).color(pal.red)).frame(false)).on_hover_text("Disconnect (Ctrl+Shift+N; closes this tab)").clicked() {
                out.push(Intent::Disconnect(k));
            }
            ui.add_space(4.0);
        }
        if let Some(text) = &mut tab.editing {
            let r = ui.add(egui::TextEdit::singleline(text).font(mono(12.5)).desired_width(ui.available_width() - 30.0));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            if r.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    let t = text.trim();
                    let path = match t.strip_prefix('~').filter(|_| tab.fs.is_local()) {
                        Some(rest) => format!("{}{rest}", crate::home().display()),
                        None => t.to_string(),
                    };
                    out.push(Intent::Go { side: k, fs: None, path, select: None });
                }
                tab.editing = None;
            }
        } else {
            let mut acc = String::new();
            let parts: Vec<&str> = tab.dir.split('/').filter(|s| !s.is_empty()).collect();
            ui.spacing_mut().item_spacing.x = 1.0;
            if ui.add(egui::Button::new(RichText::new("/").font(mono(12.5)).color(pal.subtext0)).frame(false)).clicked() {
                out.push(Intent::Go { side: k, fs: None, path: "/".into(), select: None });
            }
            for (n, part) in parts.iter().enumerate() {
                acc = format!("{acc}/{part}");
                let last = n + 1 == parts.len();
                if ui.add(egui::Button::new(RichText::new(*part).font(mono(12.5)).color(if last { pal.text } else { pal.subtext0 })).frame(false)).clicked() {
                    out.push(Intent::Go { side: k, fs: None, path: acc.clone(), select: None });
                }
                if !last {
                    ui.label(RichText::new("/").font(mono(12.5)).color(pal.overlay0));
                }
            }
            let rest = ui.allocate_response(vec2((ui.available_width() - 24.0).max(0.0), 24.0), Sense::click());
            if rest.clicked() {
                tab.editing = Some(tab.dir.clone());
            }
            rest.on_hover_text("Click to type a path (Ctrl+L)");
        }
        if tab.loading {
            ui.spinner();
        }
    });

    // Column headers.
    let cols = Cols::new(rect.width() - 12.0);
    let (hdr, _) = ui.allocate_exact_size(vec2(rect.width(), 24.0), Sense::hover());
    let hp = ui.painter_at(hdr);
    hp.line_segment([hdr.left_bottom() + vec2(6.0, 0.0), hdr.right_bottom() - vec2(6.0, 0.0)], Stroke::new(1.0, pal.surface0));
    let (sort, asc) = (p.sort, p.asc);
    for (key, label, x0, x1, right) in cols.headers(hdr.left() + 6.0) {
        let r = Rect::from_min_max(Pos2::new(x0, hdr.top()), Pos2::new(x1, hdr.bottom()));
        let resp = ui.interact(r, ui.scope_id().with(("hdr", k, label)), Sense::click());
        if resp.hovered() {
            hp.rect_filled(r, CornerRadius::same(3), pal.surface0.gamma_multiply(0.6));
        }
        let arrow = if sort == key { if asc { " \u{f0de}" } else { " \u{f0dd}" } } else { "" };
        let txt = format!("{label}{arrow}");
        let c = if sort == key { pal.mauve } else { pal.subtext1 };
        if right {
            hp.text(Pos2::new(x1 - 6.0, r.center().y), Align2::RIGHT_CENTER, txt, medium(11.5), c);
        } else {
            hp.text(Pos2::new(x0 + 6.0, r.center().y), Align2::LEFT_CENTER, txt, medium(11.5), c);
        }
        let resp = resp.on_hover_text(match key {
            SortKey::Name => "Sort by name (Ctrl+F3)",
            SortKey::Ext => "Sort by extension (Ctrl+F4)",
            SortKey::Date => "Sort by date modified (Ctrl+F5)",
            SortKey::Size => "Sort by size (Ctrl+F6)",
        });
        if resp.clicked() {
            out.push(Intent::Sort(k, key));
        }
    }
    if cols.attr > 0.0 {
        hp.text(Pos2::new(hdr.right() - cols.attr - 2.0, hdr.center().y), Align2::LEFT_CENTER, "Attr", medium(11.5), pal.subtext1);
    }
    let tab = p.tab_mut();

    // The list.
    let footer_h = 26.0;
    let top = hdr.bottom() + 2.0;
    let list_rect = Rect::from_min_max(Pos2::new(rect.left() + 6.0, top), Pos2::new(rect.right() - 6.0, (rect.bottom() - footer_h).max(top + 40.0)));
    if ui.interact(list_rect, ui.scope_id().with(("bg", k)), Sense::click()).clicked() {
        out.push(Intent::Activate(k));
    }
    ui.scope_builder(UiBuilder::new().max_rect(list_rect).layout(Layout::top_down(Align::Min)), |ui| {
        if let Some(e) = &tab.error {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("\u{f071}  This folder can't be shown").size(16.0).color(pal.red));
                ui.label(RichText::new(e).color(pal.subtext0));
            });
            return;
        }
        let n = tab.view.len();
        let mut area = egui::ScrollArea::vertical().auto_shrink([false; 2]).id_salt(("list", k, tab.id));
        if tab.reveal {
            tab.reveal = false;
            let y = tab.cursor as f32 * ROW_H;
            if y < tab.offset {
                tab.offset = y;
            } else if y + ROW_H > tab.offset + tab.view_h {
                tab.offset = y + ROW_H - tab.view_h;
            }
            area = area.vertical_scroll_offset(tab.offset.max(0.0));
        }
        let mut clicked: Option<(usize, Modifiers, bool)> = None;
        let mut menu_for: Option<usize> = None;
        let o = area.show_rows(ui, ROW_H, n, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                let e = &tab.entries[tab.view[i]];
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                let pt = ui.painter_at(r);
                let marked = tab.marked.contains(&e.name);
                if i == tab.cursor {
                    if active {
                        pt.rect_filled(r, CornerRadius::same(3), pal.mauve.gamma_multiply(0.24));
                    } else {
                        pt.rect_stroke(r.shrink(0.5), CornerRadius::same(3), Stroke::new(1.0, pal.surface2), egui::StrokeKind::Inside);
                    }
                } else if resp.hovered() {
                    pt.rect_filled(r, CornerRadius::same(3), pal.surface0.gamma_multiply(0.6));
                } else if i % 2 == 1 {
                    pt.rect_filled(r, CornerRadius::ZERO, pal.text.gamma_multiply(0.025));
                }
                row_cells(&pt, r, &cols, e, tab.dir_sizes.get(&e.name).copied(), marked, pal);
                if resp.double_clicked() {
                    clicked = Some((i, Modifiers::NONE, true));
                } else if resp.clicked() {
                    clicked = Some((i, ui.input(|x| x.modifiers), false));
                } else if resp.secondary_clicked() {
                    menu_for = Some(i);
                }
                resp.context_menu(|ui| entry_menu(ui, k, e, out));
            }
        });
        tab.offset = o.state.clamped_offset().y;
        tab.view_h = o.inner_rect.height();
        if let Some(i) = menu_for {
            tab.cursor = i;
            out.push(Intent::Activate(k));
        }
        if let Some((i, m, double)) = clicked {
            out.push(Intent::Activate(k));
            if m.command {
                toggle(tab, i);
            } else if m.shift {
                let (a, b) = if i >= tab.cursor { (tab.cursor, i) } else { (i, tab.cursor) };
                for j in a..=b {
                    let name = &tab.entries[tab.view[j]].name;
                    if name != ".." {
                        tab.marked.insert(name.clone());
                    }
                }
            }
            tab.cursor = i;
            if double {
                out.push(Intent::Open(k));
            }
        }
    });

    // Footer: what's here, what's marked, the quick filter and the free space.
    let foot = Rect::from_min_size(Pos2::new(rect.left(), rect.bottom() - footer_h), vec2(rect.width(), footer_h));
    let fp = ui.painter_at(foot);
    fp.line_segment([foot.left_top() + vec2(6.0, 0.0), foot.right_top() - vec2(6.0, 0.0)], Stroke::new(1.0, pal.surface0));
    let files: Vec<&Entry> = tab.entries.iter().filter(|e| !e.is_dir).collect();
    let dirs = tab.entries.iter().filter(|e| e.is_dir && e.name != "..").count();
    let total: u64 = files.iter().map(|e| e.size).sum();
    let m: Vec<&Entry> = tab.entries.iter().filter(|e| tab.marked.contains(&e.name)).collect();
    let msize: u64 = m.iter().map(|e| if e.is_dir { tab.dir_sizes.get(&e.name).copied().flatten().unwrap_or(0) } else { e.size }).sum();
    let text = if m.is_empty() {
        format!("{dirs} folders, {} files · {}", files.len(), fs::human(total))
    } else {
        format!("{} of {} marked · {} of {}", m.len(), dirs + files.len(), fs::human(msize), fs::human(total))
    };
    fp.text(Pos2::new(foot.left() + 12.0, foot.center().y), Align2::LEFT_CENTER, text, prop(11.5), if m.is_empty() { pal.subtext0 } else { pal.peach });
    let mut right = Pos2::new(foot.right() - 12.0, foot.center().y);
    if let Some((free, total)) = tab.space {
        // Narrow panels leave out the disk's size.
        let t = if foot.width() > 560.0 { format!("\u{f0a0} {} free of {}", fs::human(free), fs::human(total)) } else { format!("\u{f0a0} {} free", fs::human(free)) };
        right.x = fp.text(right, Align2::RIGHT_CENTER, t, medium(11.5), pal.text).left() - 14.0;
    }
    if !tab.filter.is_empty() {
        let t = format!("\u{f0b0} {}   Esc clears", tab.filter);
        let galley = fp.layout_no_wrap(t, medium(11.5), pal.on_accent);
        let r = Align2::RIGHT_CENTER.anchor_size(right, galley.size());
        fp.rect_filled(r.expand2(vec2(6.0, 2.0)), CornerRadius::same(4), pal.mauve);
        fp.galley(r.min, galley, pal.on_accent);
    } else if !hidden {
        let n = tab.entries.iter().filter(|e| e.name.starts_with('.') && e.name != "..").count();
        if n > 0 {
            fp.text(right, Align2::RIGHT_CENTER, format!("{n} hidden"), prop(11.0), pal.overlay1);
        }
    }
}

/// Column widths for a panel width.
struct Cols {
    name: f32,
    ext: f32,
    size: f32,
    date: f32,
    attr: f32,
}

impl Cols {
    fn new(w: f32) -> Self {
        let attr = if w > 640.0 { 84.0 } else { 0.0 };
        let date = if w > 440.0 { 128.0 } else { 0.0 };
        let (ext, size) = (52.0, 78.0);
        Self { name: (w - ext - size - date - attr).max(80.0), ext, size, date, attr }
    }

    fn headers(&self, x: f32) -> Vec<(SortKey, &'static str, f32, f32, bool)> {
        let mut v = vec![(SortKey::Name, "Name", x, x + self.name, false)];
        let mut at = x + self.name;
        v.push((SortKey::Ext, "Ext", at, at + self.ext, false));
        at += self.ext;
        v.push((SortKey::Size, "Size", at, at + self.size, true));
        at += self.size;
        if self.date > 0.0 {
            v.push((SortKey::Date, "Date", at, at + self.date, false));
        }
        v
    }
}

fn row_cells(p: &Painter, r: Rect, c: &Cols, e: &Entry, counted: Option<Option<u64>>, marked: bool, pal: &Palette) {
    let y = r.center().y;
    let x = r.left();
    let (icon, ic) = entry_icon(e, pal);
    let fg = if marked { pal.peach } else if e.is_dir { pal.text } else { pal.subtext1 };
    if marked {
        p.rect_filled(Rect::from_min_size(Pos2::new(x, r.top() + 4.0), vec2(3.0, r.height() - 8.0)), CornerRadius::same(1), pal.peach);
    }
    p.text(Pos2::new(x + 16.0, y), Align2::CENTER_CENTER, icon, prop(13.0), if marked { pal.peach } else { ic });
    let ext = e.ext();
    let shown = if e.is_dir || ext.is_empty() { e.name.as_str() } else { &e.name[..e.name.len() - ext.len() - 1] };
    let clip = p.with_clip_rect(Rect::from_min_max(Pos2::new(x + 28.0, r.top()), Pos2::new(x + c.name - 4.0, r.bottom())).intersect(r));
    clip.text(Pos2::new(x + 30.0, y), Align2::LEFT_CENTER, shown, if e.is_dir { medium(13.0) } else { prop(13.0) }, fg);
    let mut at = x + c.name;
    let clip = p.with_clip_rect(Rect::from_min_max(Pos2::new(at, r.top()), Pos2::new(at + c.ext - 2.0, r.bottom())).intersect(r));
    clip.text(Pos2::new(at + 6.0, y), Align2::LEFT_CENTER, ext, prop(12.5), if marked { pal.peach } else { pal.subtext0 });
    at += c.ext;
    let size = match counted {
        _ if e.name == ".." => String::new(),
        Some(Some(n)) => fs::human(n),
        Some(None) => "counting…".into(),
        None if e.is_dir => "<DIR>".into(),
        None => fs::human(e.size),
    };
    p.text(Pos2::new(at + c.size - 6.0, y), Align2::RIGHT_CENTER, size, mono(12.0), if marked { pal.peach } else if e.is_dir { pal.overlay1 } else { pal.subtext0 });
    at += c.size;
    if c.date > 0.0 {
        p.text(Pos2::new(at + 8.0, y), Align2::LEFT_CENTER, date(e.modified), mono(12.0), if marked { pal.peach } else { pal.overlay1 });
    }
    if c.attr > 0.0 {
        if let Some(m) = e.mode {
            p.text(Pos2::new(r.right() - c.attr + 4.0, y), Align2::LEFT_CENTER, fs::mode_string(m), mono(11.5), pal.overlay1);
        }
    }
}

fn entry_menu(ui: &mut Ui, k: usize, e: &Entry, out: &mut Vec<Intent>) {
    if e.name == ".." {
        if ui.button("\u{f062}  Up one folder").clicked() {
            out.push(Intent::Up(k));
        }
        if ui.button("\u{f126}  Compare both panels' folders with Oximerge (Ctrl+M)").clicked() {
            out.push(Intent::Merge);
        }
        return;
    }
    if ui.button(if e.is_dir { "\u{f07c}  Open" } else { "\u{f08e}  Open with its app" }).clicked() {
        out.push(Intent::Open(k));
    }
    if !e.is_dir && ui.button("\u{f08e}  Open with… / set default (Ctrl+O)").clicked() {
        out.push(Intent::OpenWith);
    }
    if !e.is_dir && ui.button("\u{f06e}  View (F3)").clicked() {
        out.push(Intent::View);
    }
    if e.is_dir && ui.button("\u{f067}  Open in a new tab").clicked() {
        out.push(Intent::NewTab(k));
        out.push(Intent::Open(k));
    }
    ui.separator();
    if ui.button("\u{f0c5}  Copy to other panel (F5)").clicked() {
        out.push(Intent::Transfer(Op::Copy));
    }
    if ui.button("\u{f0c4}  Move to other panel (F6)").clicked() {
        out.push(Intent::Transfer(Op::Move));
    }
    if ui.button("\u{f126}  Compare with Oximerge (Ctrl+M)").clicked() {
        out.push(Intent::Merge);
    }
    if ui.button("\u{f1c6}  Pack into an archive (Alt+F5)").clicked() {
        out.push(Intent::Pack);
    }
    if !e.is_dir && fs::split_archive(&e.name).is_some() && ui.button("\u{f07c}  Unpack to other panel (Alt+F6)").clicked() {
        out.push(Intent::Unpack);
    }
    if ui.button("\u{f040}  Rename (Shift+F6)").clicked() {
        out.push(Intent::Rename);
    }
    if ui.button("\u{f1f8}  Move to the trash (F8)").clicked() {
        out.push(Intent::Delete);
    }
    if ui.button(RichText::new("\u{f1f8}  Delete for good (Shift+F8)").color(Color32::from_rgb(0xe0, 0x6c, 0x75))).clicked() {
        out.push(Intent::DeleteForever);
    }
    ui.separator();
    if ui.button("Copy name").clicked() {
        out.push(Intent::Copy(e.name.clone()));
    }
    if ui.button("\u{f07b}  New folder (F7)").clicked() {
        out.push(Intent::NewFolder);
    }
}

/// Total Commander's function key bar.
fn fkeys(ui: &mut Ui, pal: &Palette, out: &mut Vec<Intent>) {
    let keys: [(&str, &str, Intent); 12] = [
        ("F3", "View", Intent::View),
        ("F4", "Edit", Intent::Edit),
        ("F5", "Copy", Intent::Transfer(Op::Copy)),
        ("F6", "Move", Intent::Transfer(Op::Move)),
        ("F7", "Folder", Intent::NewFolder),
        ("F8", "Delete", Intent::Delete),
        ("F9", "Terminal", Intent::Terminal),
        ("Alt+F5", "Pack", Intent::Pack),
        ("Alt+F6", "Unpack", Intent::Unpack),
        ("Alt+F7", "Find", Intent::Search),
        ("Ctrl+F", "Connect", Intent::Connections),
        ("Ctrl+D", "Hotlist", Intent::Hotlist),
    ];
    let full = ui.max_rect();
    let gap = 6.0;
    let w = (full.width() - gap * (keys.len() - 1) as f32) / keys.len() as f32;
    for (n, (key, label, it)) in keys.into_iter().enumerate() {
        let r = Rect::from_min_size(Pos2::new(full.left() + n as f32 * (w + gap), full.top()), vec2(w, full.height()));
        let resp = ui.interact(r, ui.scope_id().with(("fk", n)), Sense::click());
        let p = ui.painter();
        p.rect_filled(r, CornerRadius::same(5), if resp.hovered() { pal.surface1 } else { pal.surface0 });
        let kw = p.layout_no_wrap(key.to_string(), medium(11.5), pal.mauve).size().x;
        let lw = p.layout_no_wrap(label.to_string(), prop(12.5), pal.text).size().x;
        let clip = ui.painter_at(r.shrink2(vec2(3.0, 0.0)));
        if kw + 6.0 + lw <= w - 8.0 {
            let x0 = r.center().x - (kw + 6.0 + lw) / 2.0;
            clip.text(Pos2::new(x0, r.center().y), Align2::LEFT_CENTER, key, medium(11.5), pal.mauve);
            clip.text(Pos2::new(x0 + kw + 6.0, r.center().y), Align2::LEFT_CENTER, label, prop(12.5), pal.text);
        } else {
            // Too narrow for both: the key, with the action on hover.
            clip.text(r.center(), Align2::CENTER_CENTER, if lw <= w - 8.0 { label } else { key }, if lw <= w - 8.0 { prop(12.5) } else { medium(11.5) }, if lw <= w - 8.0 { pal.text } else { pal.mauve });
        }
        let resp = resp.on_hover_text(format!("{key}: {label}"));
        if resp.clicked() {
            out.push(it);
        }
    }
}

fn cmdline(app: &mut App, ui: &mut Ui, pal: &Palette, out: &mut Vec<Intent>) {
    let t = app.tab();
    let prompt = match &t.fs {
        Fs::Local => format!("{} $", tail(&home_short(&t.dir), 40)),
        Fs::Remote(r) => format!("{}:{} (cd only)", r.cfg.label(), tail(&t.dir, 30)),
    };
    ui.horizontal_centered(|ui| {
        ui.label(RichText::new("\u{f120}").color(pal.mauve));
        ui.label(RichText::new(prompt).font(mono(12.5)).color(pal.subtext0));
        let focus = std::mem::take(&mut app.focus_cmdline);
        let r = ui.add(egui::TextEdit::singleline(&mut app.cmdline).font(mono(12.5)).hint_text("a command, or cd folder — runs in this folder").desired_width(f32::INFINITY));
        if focus {
            r.request_focus();
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            out.push(Intent::RunCommand);
        }
    });
}

fn status_bar(app: &App, ui: &mut Ui, pal: &Palette, theme: &str, out: &mut Vec<Intent>) {
    ui.horizontal_centered(|ui| {
        let t = app.tab();
        if let Some(e) = t.current() {
            let what = if e.name == ".." { "parent folder".to_string() } else { format!("{}  ·  {}  ·  {}", e.name, if e.is_dir { "folder".into() } else { fs::human(e.size) }, date(e.modified)) };
            ui.label(RichText::new(what).size(11.5).color(pal.subtext0));
            if let Some(m) = e.mode.filter(|_| e.name != "..") {
                ui.label(RichText::new(fs::mode_string(m)).font(mono(11.0)).color(pal.overlay1));
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).size(11.0).color(pal.overlay1));
            let z = (ui.ctx().zoom_factor() * 100.0).round();
            if ui.add(egui::Button::new(RichText::new(format!("\u{f002} {z}%")).size(11.5).color(pal.subtext0)).frame(false)).on_hover_text("Zoom: Ctrl + / Ctrl - ; click to reset").clicked() {
                out.push(Intent::Zoom(0.0));
            }
            let a = if app.show_activity { "\u{f078} Activity" } else { "\u{f077} Activity" };
            if ui.add(egui::Button::new(RichText::new(format!("{a} ({})", app.activity.len())).size(11.5).color(pal.subtext0)).frame(false)).clicked() {
                out.push(Intent::ToggleActivity);
            }
            ui.label(RichText::new(format!("\u{f1fc} {theme}")).size(11.0).color(pal.overlay1)).on_hover_text("Colours follow your HyDE wallbash theme live");
            if app.conns.iter().any(|c| !c.credential_ref.is_empty()) {
                let unlocked = app.conns.iter().any(|c| !c.credential_ref.is_empty() && !c.password.is_empty());
                let (icon, tip) = if unlocked { ("\u{f09c} Oxivault", "Logins from Oxivault are unlocked for this session") } else { ("\u{f023} Oxivault", "Unlock Oxivault for your saved connections") };
                if ui.add(egui::Button::new(RichText::new(icon).size(11.0).color(if unlocked { pal.green } else { pal.overlay1 })).frame(false)).on_hover_text(tip).clicked() && !unlocked {
                    out.push(Intent::UnlockVault);
                }
            }
        });
    });
}

fn activity_panel(acts: &[crate::app::Activity], ui: &mut Ui, pal: &Palette) {
    ui.label(RichText::new("ACTIVITY").font(medium(11.5)).color(pal.subtext1));
    egui::ScrollArea::vertical().auto_shrink([false; 2]).stick_to_bottom(true).show(ui, |ui| {
        if acts.is_empty() {
            ui.label(RichText::new("Nothing has run yet.").color(pal.overlay1));
        }
        for (k, a) in acts.iter().enumerate() {
            let secs = a.at.elapsed().as_secs();
            let when = if secs < 60 { format!("{secs}s ago") } else { format!("{} min ago", secs / 60) };
            let mark = if a.ok { "\u{f00c}" } else { "\u{f00d}" };
            let head = RichText::new(format!("{mark}  {}  ·  {}  ·  {when}", a.title, a.place)).color(if a.ok { pal.text } else { pal.red });
            egui::CollapsingHeader::new(head).id_salt(("act", k)).default_open(!a.ok && k + 1 == acts.len()).show(ui, |ui| {
                let mut t = a.output.as_str();
                ui.add(egui::TextEdit::multiline(&mut t).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
            });
        }
    });
}

/// F3: the built-in viewer, with line numbers.
fn viewer(app: &mut App, ui: &mut Ui, pal: &Palette) {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.base);
    let mut close = false;
    let v = app.viewer.as_ref().unwrap();
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(RichText::new("\u{f06e}").color(pal.mauve));
        ui.label(RichText::new(&v.title).font(medium(14.0)));
        if v.truncated {
            ui.label(RichText::new("· first 4 MB").size(12.0).color(pal.overlay1));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            if ui.button("\u{f00d}  Close (Esc)").clicked() {
                close = true;
            }
        });
    });
    ui.separator();
    if v.loading {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| ui.spinner());
    } else if let Some(e) = &v.error {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| ui.label(RichText::new(e).color(pal.red)));
    } else {
        let lines: Vec<&str> = v.text.lines().collect();
        let digits = lines.len().to_string().len();
        egui::ScrollArea::both().auto_shrink([false; 2]).show_rows(ui, 18.0, lines.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                ui.horizontal(|ui| {
                    ui.set_height(18.0);
                    ui.add_space(8.0);
                    ui.label(RichText::new(format!("{:>digits$}", i + 1)).font(mono(12.5)).color(pal.overlay0));
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(lines[i].replace('\t', "    ")).font(mono(12.5)).color(pal.text)).extend());
                });
            }
        });
    }
    if close {
        app.viewer = None;
    }
}

enum ConnAction {
    Connect(usize),
    Delete(usize),
    Save(Option<usize>, ConnConfig, bool),
    Edit(Option<usize>, ConnConfig),
}

fn modals(app: &mut App, ctx: &egui::Context, pal: &Palette, out: &mut Vec<Intent>) {
    if app.vault.is_some() {
        let n = app.conns.iter().filter(|c| !c.credential_ref.trim().is_empty()).count();
        let (mut submit, mut skip, mut touch) = (false, false, false);
        let then = app.vault.as_ref().and_then(|v| v.then).and_then(|(i, _)| app.conns.get(i)).map(|c| (c.label(), c.credential_ref.clone()));
        egui::Modal::new(Id::unique("vault")).show(ctx, |ui| {
            let v = app.vault.as_mut().unwrap();
            ui.set_width(380.0);
            ui.heading("\u{f023} Unlock Oxivault");
            match &then {
                Some((name, r)) => ui.label(format!("{name} uses the Oxivault login “{r}”.")),
                None => ui.label(if n == 1 { "1 connection uses a login stored in Oxivault.".to_string() } else { format!("{n} connections use logins stored in Oxivault.") }),
            };
            ui.label(RichText::new("The passwords stay in memory for this session only; nothing is written to disk.").size(12.0).color(pal.subtext0));
            ui.add_space(8.0);
            let r = ui.add_enabled(!v.busy, egui::TextEdit::singleline(&mut v.password).password(true).hint_text("Oxivault master password").desired_width(f32::INFINITY));
            if !v.busy && v.password.is_empty() && !r.has_focus() {
                r.request_focus();
            }
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                submit = true;
            }
            if v.touch.is_some() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Touch the fingerprint reader, or type your master password");
                });
            }
            if let Some(e) = &v.error {
                ui.colored_label(pal.red, e);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if v.busy {
                    ui.spinner();
                    ui.label("Unlocking…");
                } else {
                    if ui.add(primary("Unlock", pal)).clicked() {
                        submit = true;
                    }
                    if v.fingerprint && v.touch.is_none() && ui.button("\u{f0a6}  Use fingerprint").clicked() {
                        touch = true;
                    }
                    if ui.button("Not now").clicked() {
                        skip = true;
                    }
                }
            });
        });
        if submit && app.vault.as_ref().is_some_and(|v| !v.password.is_empty() && !v.busy) {
            app.unlock_vault();
        } else if touch {
            app.touch_vault();
        }
        if skip {
            app.vault = None;
        }
        return;
    }
    let mut action: Option<ConnAction> = None;
    let mut search_start = false;
    let mut then: Option<Intent> = None;
    // Done while the window stays open.
    let mut keep: Option<Intent> = None;
    let names_here: Vec<String> = app.tab().entries.iter().map(|e| e.name.clone()).collect();
    let hotlist = app.hotlist.clone();
    let (side, here_local) = (app.side, app.tab().fs.is_local());
    let mut hot_remove: Option<usize> = None;
    let conns = app.conns.clone();
    let Some(modal) = app.modal.as_mut() else { return };
    let mut result: Option<bool> = None;
    let resp = egui::Modal::new(Id::unique("modal")).show(ctx, |ui| {
        ui.set_width(match modal {
            Modal::Trash { .. } => 760.0,
            Modal::Connections { .. } | Modal::Search { .. } => 640.0,
            _ => 440.0,
        });
        let enter = ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
        let buttons = |ui: &mut Ui, ok: egui::Button<'static>, submit: bool, result: &mut Option<bool>| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(ok).clicked() || submit {
                    *result = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    *result = Some(false);
                }
            });
        };
        let field = |ui: &mut Ui, label: &str| {
            ui.add_space(4.0);
            ui.label(RichText::new(label).size(12.5).color(pal.subtext1));
        };
        match modal {
            Modal::Confirm { title, body, then } => {
                ui.heading(title.as_str());
                ui.add_space(6.0);
                ui.label(body.as_str());
                let ok = if matches!(then, Intent::DeleteNow(true)) { primary("Move to the trash", pal) } else { egui::Button::new(RichText::new("Yes, delete").color(Color32::WHITE)).fill(pal.red) };
                buttons(ui, ok, enter, &mut result);
            }
            Modal::Trash { items, marked, query, confirm } => {
                ui.heading("\u{f014} Trash");
                let Some(items) = items else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Reading the trash…");
                    });
                    if ui.button("Close").clicked() {
                        result = Some(false);
                    }
                    return;
                };
                if let Some(doomed) = confirm.clone() {
                    ui.label(format!("Delete {} item(s) for good? They can't be brought back.", doomed.len()));
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Yes, delete for good").color(Color32::WHITE)).fill(pal.red)).clicked() {
                            keep = Some(Intent::TrashPurge(doomed));
                            *confirm = None;
                        }
                        if ui.button("No").clicked() {
                            *confirm = None;
                        }
                    });
                    return;
                }
                let total: u64 = items.iter().filter_map(|i| i.size).sum();
                ui.label(RichText::new(if items.is_empty() { "The trash is empty.".to_string() } else { format!("{} item(s), {}. Click to mark them, then restore or delete them for good.", items.len(), fs::human(total)) }).color(pal.subtext0));
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(query).hint_text("Filter by name or where it was").desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                let q = query.trim().to_lowercase();
                let shown: Vec<usize> = (0..items.len()).filter(|&k| q.is_empty() || items[k].orig.to_string_lossy().to_lowercase().contains(&q)).collect();
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for &k in &shown {
                        let it = &items[k];
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                        let p = ui.painter_at(rect);
                        let on = marked.contains(&k);
                        if on {
                            p.rect_filled(rect, CornerRadius::same(3), pal.mauve.gamma_multiply(0.22));
                        } else if resp.hovered() {
                            p.rect_filled(rect, CornerRadius::same(3), pal.surface0.gamma_multiply(0.8));
                        }
                        let w = rect.width();
                        let y = rect.center().y;
                        let icon = if it.is_dir { "\u{f07b}" } else { "\u{f15b}" };
                        p.text(Pos2::new(rect.left() + 14.0, y), Align2::CENTER_CENTER, icon, prop(12.5), if on { pal.mauve } else { pal.overlay1 });
                        let clip = |x0: f32, x1: f32| p.with_clip_rect(Rect::from_x_y_ranges(rect.left() + x0..=rect.left() + x1, rect.y_range()));
                        clip(26.0, w * 0.34).text(Pos2::new(rect.left() + 28.0, y), Align2::LEFT_CENTER, it.label(), medium(13.0), pal.text);
                        let from = it.orig.parent().map(|d| home_short(&d.to_string_lossy())).unwrap_or_default();
                        clip(w * 0.35, w - 238.0).text(Pos2::new(rect.left() + w * 0.35, y), Align2::LEFT_CENTER, from, mono(12.0), pal.subtext0);
                        let size = it.size.map(fs::human).unwrap_or_else(|| "<DIR>".into());
                        p.text(Pos2::new(rect.right() - 150.0, y), Align2::RIGHT_CENTER, size, mono(12.0), pal.subtext0);
                        p.text(Pos2::new(rect.right() - 8.0, y), Align2::RIGHT_CENTER, it.deleted.replace('T', " ").chars().take(16).collect::<String>(), mono(12.0), pal.overlay1);
                        if resp.on_hover_text(it.orig.to_string_lossy()).clicked() && !marked.remove(&k) {
                            marked.insert(k);
                        }
                    }
                });
                // The buttons act on the marked ones.
                let picked: Vec<TrashItem> = marked.iter().filter_map(|&k| items.get(k).cloned()).collect();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let n = picked.len();
                    if ui.add_enabled(n > 0, primary(&format!("Restore ({n})"), pal)).on_hover_text("Put them back where they were").clicked() {
                        keep = Some(Intent::TrashRestore(picked.clone()));
                    }
                    if ui.add_enabled(n > 0, egui::Button::new(RichText::new(format!("Delete for good ({n})")).color(pal.red))).clicked() {
                        *confirm = Some(picked.clone());
                    }
                    if ui.add_enabled(!shown.is_empty(), egui::Button::new(if q.is_empty() { "Mark all".to_string() } else { "Mark all shown".into() })).clicked() {
                        marked.extend(shown.iter().copied());
                    }
                    if ui.add_enabled(!items.is_empty(), egui::Button::new(RichText::new("Empty the trash").color(pal.red))).clicked() {
                        *confirm = Some(items.clone());
                    }
                    if ui.button("Close").clicked() {
                        result = Some(false);
                    }
                });
            }
            Modal::Transfer { op, items, dest, overwrite } => {
                let verb = if *op == Op::Copy { "Copy" } else { "Move" };
                ui.heading(format!("{} {verb}", if *op == Op::Copy { "\u{f0c5}" } else { "\u{f0c4}" }));
                let what = if items.len() == 1 { format!("“{}”", items[0].name) } else { format!("{} items", items.len()) };
                ui.label(RichText::new(format!("{verb} {what} to:")).color(pal.subtext0));
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(dest).font(mono(13.0)).desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                ui.label(RichText::new("A full path is in the other panel's place; a plain name puts it right here under that name.").size(11.5).color(pal.overlay1));
                ui.checkbox(overwrite, "Replace files that are already there");
                buttons(ui, primary(verb, pal), enter, &mut result);
            }
            Modal::OpenWith { side, entry, choices, query, sel, always } => {
                ui.heading("\u{f08e} Open with");
                ui.label(RichText::new(entry.name.as_str()).color(pal.subtext0));
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(query).hint_text("Find an app, or type a command").desired_width(f32::INFINITY));
                r.request_focus();
                if r.changed() {
                    *sel = 0;
                }
                let q = query.trim().to_lowercase();
                let mut rows: Vec<(String, &str, Launcher)> = choices
                    .apps
                    .iter()
                    .filter(|a| a.name.to_lowercase().contains(&q) || (!q.is_empty() && a.exec.to_lowercase().contains(&q)))
                    .map(|a| (a.name.clone(), if choices.current.as_ref() == Some(&a.id) { "default" } else if a.suits { "for this kind of file" } else { "" }, a.clone()))
                    .collect();
                // Only an installed app can be the default.
                if !q.is_empty() && !*always {
                    rows.push((format!("Run “{}”", query.trim()), "command", Launcher::typed(query)));
                }
                let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                if down {
                    *sel += 1;
                }
                if up {
                    *sel = sel.saturating_sub(1);
                }
                *sel = (*sel).min(rows.len().saturating_sub(1));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (n, (label, note, with)) in rows.into_iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                        let p = ui.painter_at(rect);
                        if n == *sel {
                            p.rect_filled(rect, CornerRadius::same(3), pal.mauve.gamma_multiply(0.22));
                            if down || up {
                                ui.scroll_to_rect(rect, None);
                            }
                        } else if resp.hovered() {
                            p.rect_filled(rect, CornerRadius::same(3), pal.surface0.gamma_multiply(0.8));
                        }
                        p.text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, label, prop(13.5), pal.text);
                        p.text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, note, prop(11.5), pal.overlay1);
                        let resp = resp.on_hover_text(&with.exec);
                        if resp.clicked() || (enter && n == *sel) {
                            let default = (*always || (enter && ui.input(|i| i.modifiers.command))) && !with.id.is_empty();
                            then = Some(Intent::Launch(*side, entry.clone(), with, choices.kind.clone().filter(|_| default)));
                        }
                    }
                });
                ui.add_space(8.0);
                match &choices.kind {
                    Some(kind) => {
                        ui.checkbox(always, format!("Always open this kind of file ({kind}) with it")).on_hover_text("Makes the app you pick the default (or press Ctrl+Enter on it)");
                    }
                    None => {
                        ui.label(RichText::new("What kind of file this is can't be told, so it can't have a default app.").size(11.5).color(pal.overlay1));
                    }
                }
                if ui.button("Cancel").clicked() {
                    result = Some(false);
                }
            }
            Modal::Pack { items, dest, overwrite } => {
                ui.heading("\u{f1c6} Pack");
                let what = if items.len() == 1 { format!("“{}”", items[0].name) } else { format!("{} items", items.len()) };
                ui.label(RichText::new(format!("Pack {what} into:")).color(pal.subtext0));
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(dest).font(mono(13.0)).desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                ui.horizontal_wrapped(|ui| {
                    let now = fs::split_archive(dest.trim()).map(|(a, x)| (a.to_string(), x));
                    for x in fs::PACK_FORMATS {
                        if ui.selectable_label(now.as_ref().is_some_and(|n| n.1 == x), x).clicked() {
                            *dest = format!("{}.{x}", now.as_ref().map_or(dest.trim(), |n| n.0.as_str()));
                        }
                    }
                });
                ui.checkbox(overwrite, "Replace the archive if it's already there");
                buttons(ui, primary("Pack", pal), enter, &mut result);
            }
            Modal::Unpack { items, dest, overwrite, separate } => {
                ui.heading("\u{f07c} Unpack");
                let what = if items.len() == 1 { format!("“{}”", items[0].name) } else { format!("{} archives", items.len()) };
                ui.label(RichText::new(format!("Unpack {what} to:")).color(pal.subtext0));
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(dest).font(mono(13.0)).desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                ui.checkbox(separate, "Each archive in a folder of its own");
                ui.checkbox(overwrite, "Replace files that are already there");
                buttons(ui, primary("Unpack", pal), enter, &mut result);
            }
            Modal::NewFolder { name } => {
                ui.heading("\u{f07b} New folder");
                let r = ui.add(egui::TextEdit::singleline(name).hint_text("name (a/b/c makes them all)").desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                buttons(ui, primary("Create", pal), enter, &mut result);
            }
            Modal::Rename { old, name } => {
                ui.heading("\u{f040} Rename");
                ui.label(RichText::new(old.as_str()).color(pal.subtext0));
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    r.request_focus();
                }
                let taken = name.trim() != old.as_str() && names_here.iter().any(|n| n == name.trim());
                if taken {
                    ui.colored_label(pal.yellow, "Something with that name is already here.");
                }
                buttons(ui, primary("Rename", pal), enter && !taken, &mut result);
            }
            Modal::SignIn { cfg, username, password, error, .. } => {
                ui.heading("\u{f023} Sign in to the server");
                ui.label(RichText::new(format!("{} asked for a login. It's kept for this session only and isn't saved.", cfg.url())).color(pal.subtext0));
                field(ui, "Username");
                let u = ui.add(egui::TextEdit::singleline(username).desired_width(f32::INFINITY));
                field(ui, "Password");
                let p = ui.add(egui::TextEdit::singleline(password).password(true).desired_width(f32::INFINITY));
                if !ui.ctx().text_edit_focused() {
                    if username.is_empty() { u.request_focus() } else { p.request_focus() }
                }
                if let Some(e) = error {
                    ui.colored_label(pal.red, e.as_str());
                }
                buttons(ui, primary("Sign in", pal), enter, &mut result);
                if ui.small_button("\u{f084}  Use a login from Oxivault instead…").clicked() {
                    let i = conns.iter().position(|c| c.name == cfg.name && c.host == cfg.host);
                    action = Some(ConnAction::Edit(i, cfg.clone()));
                }
            }
            Modal::Drives { side, sel, drives } => {
                let which = if *side == 0 { "left" } else { "right" };
                ui.heading(format!("\u{f0a0} Drives for the {which} panel"));
                ui.label(RichText::new("Arrows and Enter, or a number key. A drive that isn't open yet is opened first.").color(pal.subtext0));
                ui.add_space(6.0);
                ui.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                let n = drives.len();
                let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                if down && n > 0 {
                    *sel = (*sel + 1).min(n - 1);
                }
                if up {
                    *sel = sel.saturating_sub(1);
                }
                let mut pick = if enter && *sel < n { Some(*sel) } else { None };
                for (k, key) in DIGITS.iter().enumerate() {
                    if k < n && ui.input(|i| i.key_pressed(*key)) {
                        pick = Some(k);
                    }
                }
                egui::Frame::NONE.fill(pal.crust).corner_radius(3).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if drives.is_empty() {
                        ui.label(RichText::new("No drives found (this needs the lsblk program).").color(pal.overlay1));
                    }
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for (k, d) in drives.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                            let p = ui.painter_at(r);
                            if k == *sel {
                                p.rect_filled(r, CornerRadius::same(3), pal.mauve.gamma_multiply(0.24));
                            } else if resp.hovered() {
                                p.rect_filled(r, CornerRadius::same(3), pal.surface0);
                            }
                            let y = r.center().y;
                            if k < 9 {
                                p.text(Pos2::new(r.left() + 12.0, y), Align2::CENTER_CENTER, (k + 1).to_string(), medium(12.0), pal.mauve);
                            }
                            let (icon, col) = if d.removable { ("\u{f287}", pal.teal) } else { ("\u{f0a0}", pal.blue) };
                            p.text(Pos2::new(r.left() + 30.0, y), Align2::LEFT_CENTER, icon, prop(13.0), if d.mount.is_some() { col } else { pal.overlay0 });
                            p.text(Pos2::new(r.left() + 50.0, y - 7.0), Align2::LEFT_CENTER, &d.name, medium(13.0), if d.mount.is_some() { pal.text } else { pal.subtext0 });
                            let where_ = match &d.mount {
                                Some(m) => home_short(m),
                                None => format!("{} · not open yet", d.dev),
                            };
                            p.text(Pos2::new(r.left() + 50.0, y + 8.0), Align2::LEFT_CENTER, where_, mono(11.0), pal.overlay1);
                            let size = match d.free {
                                Some(f) => format!("{} free of {}", fs::human(f), fs::human(d.size)),
                                None => fs::human(d.size),
                            };
                            p.text(Pos2::new(r.right() - 10.0, y), Align2::RIGHT_CENTER, size, prop(11.5), pal.subtext0);
                            if resp.clicked() {
                                pick = Some(k);
                            }
                        }
                    });
                });
                if let Some(d) = pick.map(|k| &drives[k]) {
                    keep = Some(Intent::Activate(*side));
                    then = Some(match &d.mount {
                        Some(path) => Intent::Go { side: *side, fs: Some(Fs::Local), path: path.clone(), select: None },
                        None => Intent::Mount(*side, d.dev.clone()),
                    });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("\u{f021}  Look again").on_hover_text("For a drive you just plugged in").clicked() {
                        keep = Some(Intent::Drives(*side));
                    }
                    if ui.button("Close").clicked() {
                        result = Some(false);
                    }
                });
            }
            Modal::Hotlist { sel } => {
                ui.heading("\u{f005} Folder hotlist");
                ui.label(RichText::new("Your favourite folders (Ctrl+D). Arrows and Enter, or a number key.").color(pal.subtext0));
                ui.add_space(6.0);
                // The arrows pick a folder here, not a button.
                ui.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                let n = hotlist.len();
                let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                if down && n > 0 {
                    *sel = (*sel + 1).min(n - 1);
                }
                if up {
                    *sel = sel.saturating_sub(1);
                }
                let mut pick = if enter && *sel < n { Some(*sel) } else { None };
                for (k, key) in DIGITS.iter().enumerate() {
                    if k < n && ui.input(|i| i.key_pressed(*key)) {
                        pick = Some(k);
                    }
                }
                egui::Frame::NONE.fill(pal.crust).corner_radius(3).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if hotlist.is_empty() {
                        ui.label(RichText::new("Nothing here yet. Go to a folder and add it.").color(pal.overlay1));
                    }
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for (k, (name, path)) in hotlist.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                            let p = ui.painter_at(r);
                            if k == *sel {
                                p.rect_filled(r, CornerRadius::same(3), pal.mauve.gamma_multiply(0.24));
                            } else if resp.hovered() {
                                p.rect_filled(r, CornerRadius::same(3), pal.surface0);
                            }
                            let y = r.center().y;
                            if k < 9 {
                                p.text(Pos2::new(r.left() + 12.0, y), Align2::CENTER_CENTER, (k + 1).to_string(), medium(12.0), pal.mauve);
                            }
                            p.text(Pos2::new(r.left() + 28.0, y), Align2::LEFT_CENTER, "\u{f07b}", prop(12.5), pal.blue);
                            let nr = p.text(Pos2::new(r.left() + 46.0, y), Align2::LEFT_CENTER, name, medium(13.0), pal.text);
                            p.text(Pos2::new(nr.right() + 10.0, y), Align2::LEFT_CENTER, home_short(path), mono(11.5), pal.overlay1);
                            let x = Rect::from_center_size(Pos2::new(r.right() - 14.0, y), vec2(18.0, 18.0));
                            let xr = ui.interact(x, ui.scope_id().with(("hot-x", k)), Sense::click());
                            if resp.hovered() || xr.hovered() {
                                p.text(x.center(), Align2::CENTER_CENTER, "\u{f00d}", prop(11.0), if xr.hovered() { pal.red } else { pal.overlay1 });
                            }
                            if xr.on_hover_text("Take it off the hotlist").clicked() {
                                hot_remove = Some(k);
                            } else if resp.clicked() {
                                pick = Some(k);
                            }
                        }
                    });
                });
                if let Some(k) = pick {
                    then = Some(Intent::Go { side, fs: Some(Fs::Local), path: hotlist[k].1.clone(), select: None });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(here_local, primary("\u{f067}  Add this folder", pal)).clicked() {
                        out.push(Intent::HotlistAdd);
                    }
                    if ui.button("Close").clicked() {
                        result = Some(false);
                    }
                });
            }
            Modal::TrustHost { cfg, fingerprint, .. } => {
                ui.heading("\u{f132} New server");
                let ftps = cfg.is_ftp();
                ui.label(if ftps { format!("{}'s certificate isn't vouched for by an authority, or names another server (usual for a NAS). Its fingerprint is:", cfg.host) } else { format!("This is the first time you connect to {}. Its key fingerprint is:", cfg.host) });
                ui.add_space(4.0);
                ui.label(RichText::new(fingerprint.as_str()).font(mono(13.0)).color(pal.yellow));
                ui.add_space(4.0);
                let kept = if ftps { "It's remembered in Oxipane's config folder (ftps_hosts.txt)." } else { "It's added to ~/.ssh/known_hosts, as ssh does." };
                ui.label(RichText::new(format!("If it matches what the server's owner told you, trust it. {kept}")).size(12.0).color(pal.subtext0));
                buttons(ui, primary("Trust and connect", pal), false, &mut result);
            }
            Modal::Search { query, dir, side, found, job, done, fs: sfs } => {
                ui.heading("\u{f002} Find files");
                let place = match sfs {
                    Fs::Local => home_short(dir),
                    Fs::Remote(r) => format!("{}:{dir}", r.cfg.label()),
                };
                ui.label(RichText::new(format!("Below {place}. Part of a name, or a pattern like *.pdf.")).color(pal.subtext0));
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(query).desired_width(ui.available_width() - 90.0));
                    if !ui.ctx().text_edit_focused() && query.is_empty() {
                        r.request_focus();
                    }
                    if ui.add(primary("Find", pal)).clicked() || enter {
                        search_start = true;
                    }
                });
                if let Some(j) = job {
                    *done = j.files.load(Ordering::Relaxed) == u64::MAX;
                }
                let list = found.lock().unwrap().clone();
                if let Some(j) = job {
                    ui.horizontal(|ui| {
                        if *done {
                            ui.label(RichText::new(format!("{} found{}", list.len(), if list.len() >= 2000 { " (the first 2000)" } else { "" })).size(12.0).color(pal.subtext0));
                        } else {
                            ui.spinner();
                            let now = j.now.lock().map(|n| n.clone()).unwrap_or_default();
                            ui.label(RichText::new(format!("{} found · {}", list.len(), tail(&now, 60))).size(12.0).color(pal.subtext0));
                        }
                    });
                }
                egui::Frame::NONE.fill(pal.crust).corner_radius(3).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show_rows(ui, 22.0, list.len(), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for f in &list[range] {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(r, CornerRadius::same(3), pal.surface0);
                            }
                            let rel = f.strip_prefix(dir.as_str()).unwrap_or(f).trim_start_matches('/');
                            ui.painter_at(r).text(r.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, rel, mono(12.5), pal.text);
                            if resp.clicked() {
                                then = Some(Intent::Go { side: *side, fs: Some(sfs.clone()), path: fs::parent(f), select: Some(fs::file_name(f).to_string()) });
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                if ui.button("Close").clicked() {
                    result = Some(false);
                }
            }
            Modal::Connections { sel, edit, error } => {
                ui.heading("\u{f233} Remote connections");
                ui.label(RichText::new("SFTP, FTP, FTPS and SMB (Windows/Samba shares). No password is saved: name the server's login in Oxivault, as in Oxitrunk, and Oxipane asks Oxivault when it connects.").color(pal.subtext0));
                ui.add_space(6.0);
                ui.horizontal_top(|ui| {
                    egui::Frame::NONE.fill(pal.crust).corner_radius(4).inner_margin(Margin::same(4)).show(ui, |ui| {
                        ui.set_width(220.0);
                        ui.set_min_height(300.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if conns.is_empty() {
                            ui.label(RichText::new("No connections yet.").color(pal.overlay1));
                        }
                        for (i, c) in conns.iter().enumerate() {
                            let on = *sel == Some(i);
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                            let p = ui.painter_at(r);
                            if on {
                                p.rect_filled(r, CornerRadius::same(3), pal.mauve.gamma_multiply(0.24));
                            } else if resp.hovered() {
                                p.rect_filled(r, CornerRadius::same(3), pal.surface0);
                            }
                            p.text(Pos2::new(r.left() + 14.0, r.center().y), Align2::CENTER_CENTER, if c.is_smb() { "\u{f0a0}" } else { "\u{f233}" }, prop(13.0), if c.is_smb() { pal.blue } else if c.is_ftp() { pal.peach } else { pal.teal });
                            p.text(Pos2::new(r.left() + 30.0, r.top() + 13.0), Align2::LEFT_CENTER, c.label(), medium(13.0), pal.text);
                            let sub = format!("{}{}", c.url(), if c.credential_ref.is_empty() { "" } else { "  \u{f023}" });
                            p.text(Pos2::new(r.left() + 30.0, r.top() + 29.0), Align2::LEFT_CENTER, sub, prop(11.0), pal.overlay1);
                            if resp.double_clicked() {
                                action = Some(ConnAction::Connect(i));
                            } else if resp.clicked() {
                                *sel = Some(i);
                                *edit = None;
                            }
                        }
                        ui.add_space(6.0);
                        if ui.button("\u{f067}  New connection").clicked() {
                            *edit = Some((None, ConnConfig { protocol: "sftp".into(), ..Default::default() }));
                            *sel = None;
                        }
                    });
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        if edit.is_none() {
                            match sel.and_then(|i| conns.get(i).map(|c| (i, c))) {
                                Some((i, c)) => {
                                    ui.label(RichText::new(c.label()).font(medium(16.0)));
                                    ui.label(RichText::new(c.url()).font(mono(12.5)).color(pal.subtext0));
                                    let login = if c.credential_ref.is_empty() { "typed when you connect (or your ssh key)".to_string() } else { format!("the Oxivault login “{}”", c.credential_ref) };
                                    ui.label(RichText::new(format!("Password: {login}")).color(pal.subtext0));
                                    if !c.path.is_empty() {
                                        ui.label(RichText::new(format!("Starts in {}", c.path)).color(pal.subtext0));
                                    }
                                    ui.add_space(10.0);
                                    ui.horizontal(|ui| {
                                        if ui.add(primary("\u{f1e6}  Connect", pal)).clicked() || enter {
                                            action = Some(ConnAction::Connect(i));
                                        }
                                        if ui.button("\u{f040}  Edit").clicked() {
                                            *edit = Some((Some(i), c.clone()));
                                        }
                                        if ui.button(RichText::new("\u{f1f8}  Delete").color(pal.red)).clicked() {
                                            action = Some(ConnAction::Delete(i));
                                        }
                                    });
                                }
                                None => {
                                    ui.label(RichText::new("Pick a connection, or make a new one.").color(pal.overlay1));
                                }
                            }
                        }
                        if let Some((idx, c)) = edit {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Protocol").size(12.5).color(pal.subtext1));
                                ui.selectable_value(&mut c.protocol, "sftp".to_string(), "SFTP");
                                ui.selectable_value(&mut c.protocol, "ftp".to_string(), "FTP");
                                ui.selectable_value(&mut c.protocol, "ftps".to_string(), "FTPS");
                                ui.selectable_value(&mut c.protocol, "smb".to_string(), "SMB");
                            });
                            field(ui, "Name");
                            ui.add(egui::TextEdit::singleline(&mut c.name).hint_text("Work server").desired_width(f32::INFINITY));
                            ui.columns(2, |cols| {
                                field(&mut cols[0], "Host");
                                cols[0].add(egui::TextEdit::singleline(&mut c.host).hint_text("example.com").desired_width(f32::INFINITY));
                                field(&mut cols[1], "Port");
                                let mut port = if c.port == 0 { String::new() } else { c.port.to_string() };
                                let default_port = ConnConfig { port: 0, ..c.clone() }.port().to_string();
                                if cols[1].add(egui::TextEdit::singleline(&mut port).hint_text(default_port).desired_width(f32::INFINITY)).changed() {
                                    c.port = port.trim().parse().unwrap_or(0);
                                }
                            });
                            if c.is_smb() {
                                field(ui, "Share");
                                ui.add(egui::TextEdit::singleline(&mut c.share).hint_text("the shared folder, e.g. media").desired_width(f32::INFINITY));
                            }
                            field(ui, "Username");
                            let hint = if c.is_smb() { "DOMAIN\\user, or empty for guest / the one in Oxivault" } else { "empty: the one stored in Oxivault" };
                            ui.add(egui::TextEdit::singleline(&mut c.username).hint_text(hint).desired_width(f32::INFINITY));
                            field(ui, "Password from Oxivault (the login's name)");
                            ui.add(egui::TextEdit::singleline(&mut c.credential_ref).hint_text("its name, \"folder/name\" or its id").desired_width(f32::INFINITY));
                            field(ui, "Start folder (optional)");
                            ui.add(egui::TextEdit::singleline(&mut c.path).hint_text("/var/www").desired_width(f32::INFINITY));
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.add(primary("Save and connect", pal)).clicked() {
                                    action = Some(ConnAction::Save(*idx, c.clone(), true));
                                }
                                if ui.button("Save").clicked() {
                                    action = Some(ConnAction::Save(*idx, c.clone(), false));
                                }
                            });
                        }
                        if let Some(e) = error {
                            ui.add_space(6.0);
                            ui.colored_label(pal.red, e.as_str());
                        }
                    });
                });
                ui.add_space(6.0);
                if ui.button("Close").clicked() {
                    result = Some(false);
                }
            }
        }
    });
    if search_start {
        app.start_search();
    }
    if let Some(k) = hot_remove.filter(|&k| k < app.hotlist.len()) {
        app.hotlist.remove(k);
        if let Err(e) = crate::app::save_hotlist(&app.hotlist) {
            app.toast(format!("The hotlist couldn't be saved: {e}"), false);
        }
        if let Some(Modal::Hotlist { sel }) = &mut app.modal {
            *sel = (*sel).min(app.hotlist.len().saturating_sub(1));
        }
    }
    if let Some(a) = action {
        conn_action(app, a, out);
        return;
    }
    if let Some(it) = keep {
        out.push(it);
    }
    if let Some(next) = then {
        app.finish_modal(false);
        out.push(next);
        return;
    }
    if resp.should_close() && result.is_none() {
        result = Some(false);
    }
    if let Some(ok) = result {
        app.finish_modal(ok);
    }
}

fn conn_action(app: &mut App, a: ConnAction, out: &mut Vec<Intent>) {
    match a {
        ConnAction::Connect(i) => {
            app.modal = None;
            out.push(Intent::Connect(i));
        }
        ConnAction::Delete(i) => {
            if i < app.conns.len() {
                app.conns.remove(i);
            }
            let r = app.save_connections();
            app.modal = Some(Modal::Connections { sel: None, edit: None, error: r.err() });
        }
        ConnAction::Edit(i, c) => app.modal = Some(Modal::Connections { sel: i, edit: Some((i, c)), error: None }),
        ConnAction::Save(idx, mut c, connect) => {
            c.host = c.host.trim().to_string();
            if c.host.is_empty() {
                app.modal = Some(Modal::Connections { sel: idx, edit: Some((idx, c)), error: Some("Type the server's host name or address.".into()) });
                return;
            }
            // A changed Oxivault login means asking Oxivault again.
            let keep_pw = idx.and_then(|i| app.conns.get(i)).is_some_and(|o| o.credential_ref == c.credential_ref && o.host == c.host);
            if !keep_pw {
                c.password.clear();
            }
            let i = match idx.filter(|&i| i < app.conns.len()) {
                Some(i) => {
                    app.conns[i] = c;
                    i
                }
                None => {
                    app.conns.push(c);
                    app.conns.len() - 1
                }
            };
            match app.save_connections() {
                Ok(()) if connect => {
                    app.modal = None;
                    out.push(Intent::Connect(i));
                }
                r => app.modal = Some(Modal::Connections { sel: Some(i), edit: None, error: r.err() }),
            }
        }
    }
}

fn palette(app: &mut App, ctx: &egui::Context, pal: &Palette, out: &mut Vec<Intent>) {
    if !app.palette_open || app.vault.is_some() {
        return;
    }
    let cmds = app.commands();
    let words: Vec<String> = app.palette_query.to_lowercase().split_whitespace().map(String::from).collect();
    let hits: Vec<&(String, Intent)> = cmds.iter().filter(|(l, _)| words.iter().all(|w| l.to_lowercase().contains(w))).collect();
    let (up, down, enter) = ctx.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown), i.key_pressed(Key::Enter)));
    if down {
        app.palette_sel += 1;
    }
    if up {
        app.palette_sel = app.palette_sel.saturating_sub(1);
    }
    app.palette_sel = app.palette_sel.min(hits.len().saturating_sub(1));
    let mut chosen: Option<Intent> = None;
    let resp = egui::Modal::new(Id::unique("palette")).show(ctx, |ui| {
        ui.set_width(520.0);
        let r = ui.add(egui::TextEdit::singleline(&mut app.palette_query).hint_text("Type a command, place or server…").desired_width(f32::INFINITY));
        r.request_focus();
        if r.changed() {
            app.palette_sel = 0;
        }
        ui.add_space(4.0);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for (k, (label, intent)) in hits.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                let p = ui.painter_at(rect);
                if k == app.palette_sel {
                    p.rect_filled(rect, CornerRadius::same(3), pal.mauve.gamma_multiply(0.22));
                } else if resp.hovered() {
                    p.rect_filled(rect, CornerRadius::same(3), pal.surface0.gamma_multiply(0.8));
                }
                p.text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, label, prop(13.5), pal.text);
                if k == app.palette_sel && (down || up) {
                    ui.scroll_to_rect(rect, None);
                }
                if resp.clicked() || (enter && k == app.palette_sel) {
                    chosen = Some(intent.clone());
                }
            }
            if hits.is_empty() {
                ui.label(RichText::new("Nothing matches.").color(pal.overlay1));
            }
        });
    });
    if let Some(i) = chosen {
        app.palette_open = false;
        out.push(i);
    } else if resp.should_close() {
        app.palette_open = false;
    }
}

/// Running copies, moves and deletes, with Cancel.
fn jobs(app: &mut App, ctx: &egui::Context, pal: &Palette) {
    if app.jobs.is_empty() {
        return;
    }
    egui::Area::new(Id::unique("jobs")).anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -100.0)).order(egui::Order::Foreground).show(ctx, |ui| {
        egui::Frame::NONE.fill(pal.mantle).stroke(Stroke::new(1.0, pal.surface1)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            ui.set_width(360.0);
            for j in &app.jobs {
                let p = &j.progress;
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(&j.title).font(medium(13.0)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let cancelled = p.cancel.load(Ordering::Relaxed);
                        if ui.add_enabled(!cancelled, egui::Button::new("Cancel")).clicked() {
                            p.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                });
                let secs = j.started.elapsed().as_secs_f64().max(0.1);
                let bytes = p.bytes.load(Ordering::Relaxed);
                ui.label(RichText::new(format!("{} files · {} · {}/s", p.files.load(Ordering::Relaxed), fs::human(bytes), fs::human((bytes as f64 / secs) as u64))).size(12.0).color(pal.subtext0));
                let now = p.now.lock().map(|n| n.clone()).unwrap_or_default();
                if !now.is_empty() {
                    ui.label(RichText::new(tail(&now, 52)).font(mono(11.5)).color(pal.overlay1));
                }
                ui.add_space(4.0);
            }
        });
    });
}

fn toast(app: &mut App, ctx: &egui::Context, pal: &Palette) {
    let Some((text, ok, at)) = &app.toast else { return };
    if at.elapsed().as_secs_f32() > 6.0 {
        app.toast = None;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    egui::Area::new(Id::unique("toast")).anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -36.0)).order(egui::Order::Foreground).show(ctx, |ui| {
        egui::Frame::NONE
            .fill(pal.mantle)
            .stroke(Stroke::new(1.5, if *ok { pal.green } else { pal.red }))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_max_width(420.0);
                ui.label(RichText::new(format!("{}  {text}", if *ok { "\u{f00c}" } else { "\u{f00d}" })).color(pal.text));
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_with_dialog() {
        let dir = std::env::temp_dir().join(format!("oxipane-with-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a b.txt"), "x").unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), Some("unused.png".into()), vec![]);
        let tab = app.panes[0].tab_mut();
        tab.dir = dir.to_string_lossy().into_owned();
        tab.entries = Fs::Local.list(&tab.dir).unwrap();
        // The start-up listing of the home folder must not land here.
        tab.req = u64::MAX;
        tab.refilter(false);
        let frame = |app: &mut App, modifiers: Modifiers, events: Vec<egui::Event>| {
            let events = std::iter::once(egui::Event::ModifiersChanged(modifiers)).chain(events).collect();
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 860.0)));
            let mut out = vec![];
            let mut full = ctx.run_ui(egui::RawInput { events, screen_rect, ..Default::default() }, |ui| out = draw(app, ui));
            full.textures_delta.clear();
            out.into_iter().for_each(|i| app.apply(i));
        };
        let press = |key, modifiers| vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        frame(&mut app, Modifiers::NONE, vec![]);
        frame(&mut app, ctrl, press(Key::O, ctrl));
        assert!(matches!(app.modal, Some(Modal::OpenWith { .. })));
        frame(&mut app, Modifiers::NONE, vec![]);
        frame(&mut app, Modifiers::NONE, vec![egui::Event::Text("cp %f opened".into())]);
        frame(&mut app, Modifiers::NONE, press(Key::Enter, Modifiers::NONE));
        assert!(app.modal.is_none());
        let done = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::read(dir.join("opened")).is_ok_and(|b| b == b"x")
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(done);
    }

    #[test]
    fn tab_keys() {
        let ctx = egui::Context::default();
        // As for a picture: default settings, and nothing is saved.
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), Some("unused.png".into()), vec![]);
        let frame = |app: &mut App, modifiers: Modifiers, key: Option<Key>| {
            let mut events = vec![egui::Event::ModifiersChanged(modifiers)];
            events.extend(key.map(|key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }));
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 860.0)));
            let mut out = vec![];
            let mut full = ctx.run_ui(egui::RawInput { events, screen_rect, ..Default::default() }, |ui| out = draw(app, ui));
            full.textures_delta.clear();
            out.into_iter().for_each(|i| app.apply(i));
        };
        frame(&mut app, Modifiers::NONE, None);
        frame(&mut app, Modifiers::ALT, Some(Key::F2));
        assert!(matches!(app.modal, Some(Modal::Drives { side: 1, .. })), "Alt+F2 is the right panel's drives, not rename");
        app.modal = None;
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        for typing in [false, true] {
            app.focus_cmdline = typing;
            frame(&mut app, Modifiers::NONE, None);
            frame(&mut app, Modifiers::NONE, None);
            assert_eq!(ctx.text_edit_focused(), typing);
            while app.panes[0].tabs.len() < 3 {
                app.apply(Intent::NewTab(0));
            }
            for (m, key, want) in [
                (ctrl, Key::Num1, 0),
                (ctrl, Key::Num2, 1),
                (ctrl, Key::Num9, 1),
                (ctrl, Key::Tab, 2),
                (ctrl, Key::Tab, 0),
                (ctrl | Modifiers::SHIFT, Key::Tab, 2),
            ] {
                frame(&mut app, m, Some(key));
                assert_eq!(app.panes[0].active, want, "{key:?}, typing: {typing}");
            }
            assert_eq!(app.side, 0, "Ctrl+Tab stays in the panel");
        }
    }
}
