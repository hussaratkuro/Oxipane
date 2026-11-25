//! Installed apps (their desktop entries), for opening a file with one you pick.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct Launcher {
    pub name: String,
    /// Its desktop entry's file name; empty for a typed command.
    pub id: String,
    /// The command line, with %f and friends where the file goes.
    pub exec: String,
    terminal: bool,
    mimes: Vec<String>,
    /// It says it handles this kind of file.
    pub suits: bool,
}

impl Launcher {
    /// A command the user typed.
    pub fn typed(cmd: &str) -> Self {
        Self { name: cmd.trim().into(), id: String::new(), exec: cmd.trim().into(), terminal: false, mimes: vec![], suits: false }
    }

    /// None for entries that aren't apps, are hidden or don't take files.
    fn parse(text: &str) -> Option<Self> {
        let mut main = false;
        let mut v = HashMap::new();
        for l in text.lines().map(str::trim) {
            if l.starts_with('[') {
                main = l == "[Desktop Entry]";
            } else if let Some((k, x)) = l.split_once('=').filter(|_| main) {
                v.entry(k.trim()).or_insert(x.trim());
            }
        }
        let get = |k: &str| v.get(k).copied().unwrap_or_default();
        let takes_files = ["%f", "%F", "%u", "%U"].iter().any(|c| get("Exec").contains(c));
        if get("Type") != "Application" || get("NoDisplay") == "true" || get("Hidden") == "true" || get("Name").is_empty() || !takes_files {
            return None;
        }
        Some(Self {
            name: get("Name").into(),
            id: String::new(),
            exec: get("Exec").replace("\\\\", "\\"),
            terminal: get("Terminal") == "true",
            mimes: get("MimeType").split(';').filter(|m| !m.is_empty()).map(String::from).collect(),
            suits: false,
        })
    }

    /// The program and its arguments for one file.
    fn argv(&self, file: &str) -> Vec<String> {
        let mut given = false;
        let mut out = Vec::new();
        for word in words(&self.exec) {
            let mut arg = String::new();
            let mut dropped = false;
            let mut chars = word.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    arg.push(c);
                    continue;
                }
                match chars.next() {
                    Some('f' | 'F' | 'u' | 'U') => {
                        given = true;
                        arg += file;
                    }
                    Some('c') => arg += &self.name,
                    Some('%') => arg.push('%'),
                    _ => dropped = true,
                }
            }
            // An argument that was only a code without a value goes.
            if !(dropped && arg.is_empty()) {
                out.push(arg);
            }
        }
        if !given && !out.is_empty() {
            out.push(file.into());
        }
        out
    }

    pub fn open(&self, file: &Path) -> Result<(), String> {
        let mut argv = self.argv(&file.to_string_lossy());
        if argv.is_empty() {
            return Err("there's no command to run".into());
        }
        if self.terminal {
            let term = std::env::var("TERMINAL").ok().filter(|t| !t.is_empty()).unwrap_or_else(|| "kitty".into());
            argv.splice(0..0, [term, "-e".into()]);
        }
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        if let Some(d) = file.parent() {
            cmd.current_dir(d);
        }
        start(cmd)
    }
}

/// Finds a program: on PATH, beside this one, or in the user's own programs
/// (started from a launcher, PATH may lack those).
pub fn installed(name: &str) -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name)));
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(name))
        .chain(beside)
        .chain(std::iter::once(crate::home().join(".local/bin").join(name)))
        .find(|c| c.is_file())
}

/// Compares files or folders in Oximerge; with one path it asks for the other.
pub fn oximerge(paths: &[String]) -> Result<(), String> {
    let mut cmd = Command::new(installed("oximerge").ok_or("Oximerge isn't installed. Install Oximerge first.")?);
    cmd.args(paths);
    start(cmd)
}

fn start(mut cmd: Command) -> Result<(), String> {
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Splits a command line: spaces, and double quotes with backslash escapes.
fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut quoted = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.get_or_insert_default();
            }
            '\\' => cur.get_or_insert_default().extend(chars.next()),
            c if c.is_whitespace() && !quoted => out.extend(cur.take()),
            c => cur.get_or_insert_default().push(c),
        }
    }
    out.extend(cur);
    out
}

/// The shared data folders, the user's own first.
fn data_dirs() -> Vec<PathBuf> {
    let set = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let own = set("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| crate::home().join(".local/share"));
    let all = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(own).chain(std::env::split_paths(&all)).collect()
}

/// What a file is, from its name: its type, then the broader ones it belongs to.
fn types(name: &str, globs: &str, subclasses: &str) -> Vec<String> {
    let low = name.to_lowercase();
    // "weight:type:*.ext"; the longest ending wins, then the weight.
    let best = globs
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, ':');
            let (w, t, g) = (p.next()?.parse::<u32>().ok()?, p.next()?, p.next()?.to_lowercase());
            let hit = match g.strip_prefix('*') {
                Some(end) => low.ends_with(end),
                None => low == g,
            };
            hit.then_some((g.len(), w, t))
        })
        .max_by_key(|&(n, w, _)| (n, w));
    let Some((_, _, t)) = best else { return vec![] };
    let mut v = vec![t.to_string()];
    let mut k = 0;
    while k < v.len() {
        let broader: Vec<&str> = subclasses.lines().filter_map(|l| l.split_once(' ')).filter(|(c, _)| *c == v[k]).map(|(_, p)| p).collect();
        for p in broader {
            if !v.iter().any(|x| x == p) {
                v.push(p.into());
            }
        }
        k += 1;
    }
    if t.starts_with("text/") && !v.iter().any(|x| x == "text/plain") {
        v.push("text/plain".into());
    }
    v
}

/// The file's types by its name, the closest first.
fn named_types(name: &str) -> Vec<String> {
    let dirs = data_dirs();
    let read = |f: &str| dirs.iter().filter_map(|d| std::fs::read_to_string(d.join("mime").join(f)).ok()).collect::<Vec<_>>().join("\n");
    types(name, &read("globs2"), &read("subclasses"))
}

/// Asks the system's xdg-mime.
fn query(what: &str, arg: &str) -> Option<String> {
    let o = Command::new("xdg-mime").args(["query", what, arg]).output().ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !s.is_empty()).then_some(s)
}

/// What xdg-open takes a local file for: it looks at the contents only.
fn content_type(file: &Path) -> Option<String> {
    query("filetype", &file.to_string_lossy()).filter(|t| !t.starts_with("inode/") && t != "application/octet-stream" && t != "application/x-zerosize")
}

/// Where the user's default apps are kept.
fn defaults_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| crate::home().join(".config")).join("mimeapps.list")
}

/// The default chosen for a type in the text of such a file.
fn chosen(list: &str, kind: &str) -> Option<String> {
    let mut here = false;
    list.lines().map(str::trim).find_map(|l| {
        if l.starts_with('[') {
            here = l == "[Default Applications]";
        }
        let (k, v) = l.split_once('=').filter(|_| here)?;
        (k.trim() == kind).then(|| v.split(';').map(str::trim).find(|id| !id.is_empty()).map(String::from)).flatten()
    })
}

fn chosen_default(kind: &str) -> Option<String> {
    chosen(&std::fs::read_to_string(defaults_file()).ok()?, kind)
}

/// Makes an app the default for a type, for every program that asks the system.
pub fn set_default(kind: &str, app: &Launcher) -> Result<(), String> {
    set_default_in(&defaults_file(), kind, &app.id)
}

fn set_default_in(list: &Path, kind: &str, id: &str) -> Result<(), String> {
    let dir = list.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let o = Command::new("xdg-mime").args(["default", id, kind]).env("XDG_CONFIG_HOME", dir).output().map_err(|e| format!("xdg-mime: {e}"))?;
    if std::fs::read_to_string(list).ok().and_then(|t| chosen(&t, kind)).as_deref() == Some(id) {
        return Ok(());
    }
    let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
    Err(if e.is_empty() { "the system didn't keep it".into() } else { e })
}

/// The app of a desktop entry.
fn find(id: &str) -> Option<Launcher> {
    if id.contains('/') {
        return None;
    }
    let text = data_dirs().iter().find_map(|d| std::fs::read_to_string(d.join("applications").join(id)).ok())?;
    Launcher::parse(&text).map(|a| Launcher { id: id.into(), ..a })
}

/// Opens a local file with its default app. xdg-open knows neither the types
/// that come from names nor apps that run in a terminal, so those start here.
pub fn open_default(file: &Path) -> Result<(), String> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let by_name = named_types(&name).first().and_then(|k| chosen_default(k)).and_then(|id| find(&id));
    let app = by_name.or_else(|| content_type(file).and_then(|t| query("default", &t)).and_then(|id| find(&id)).filter(|a| a.terminal));
    match app {
        Some(a) => a.open(file),
        None => {
            let mut cmd = Command::new("xdg-open");
            cmd.arg(file);
            start(cmd)
        }
    }
}

/// What the dialog offers for a file.
pub struct Choices {
    /// The type a default is set for; None when it can't be told.
    pub kind: Option<String>,
    /// The default app's desktop entry.
    pub current: Option<String>,
    /// The default first, then those made for its kind, then the others.
    pub apps: Vec<Launcher>,
}

/// Apps that can open a file; `local` is its path when it's on this computer.
pub fn for_file(name: &str, local: Option<&Path>) -> Choices {
    let mut kinds = named_types(name);
    let content = || local.and_then(content_type);
    if kinds.is_empty() {
        kinds.extend(content());
    }
    let kind = kinds.first().cloned();
    let current = kind.as_deref().and_then(chosen_default).or_else(|| content().or(kind.clone()).and_then(|t| query("default", &t)));
    let mut seen = HashSet::new();
    let mut apps: Vec<Launcher> = Vec::new();
    for d in &data_dirs() {
        let Ok(rd) = std::fs::read_dir(d.join("applications")) else { continue };
        for f in rd.flatten().filter(|f| f.path().extension().is_some_and(|x| x == "desktop")) {
            // The user's own entry replaces (or hides) the system's.
            if !seen.insert(f.file_name()) {
                continue;
            }
            if let Some(mut a) = std::fs::read_to_string(f.path()).ok().and_then(|t| Launcher::parse(&t)) {
                a.id = f.file_name().to_string_lossy().into_owned();
                a.suits = a.mimes.iter().any(|m| kinds.contains(m));
                apps.push(a);
            }
        }
    }
    apps.sort_by_key(|a| (current.as_ref() != Some(&a.id), !a.suits, a.name.to_lowercase()));
    Choices { kind, current, apps }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entries_and_types() {
        let a = Launcher::parse("[Desktop Entry]\nType=Application\nName=Ed\nName[hu]=X\nExec=env A=1 \"my ed\" --at=%f --icon %i 100%%\nMimeType=text/plain;\n[Desktop Action new]\nName=New\nExec=other\n").unwrap();
        assert_eq!(a.argv("/x/a \"b\" %f.txt"), ["env", "A=1", "my ed", "--at=/x/a \"b\" %f.txt", "--icon", "100%"]);
        assert!(!a.terminal && a.name == "Ed");
        for bad in ["NoDisplay=true\nExec=x %f", "Hidden=true\nExec=x %f", "Exec=x"] {
            assert!(Launcher::parse(&format!("[Desktop Entry]\nType=Application\nName=N\n{bad}\n")).is_none(), "{bad}");
        }
        // A typed command gets the file at its end; no shell reads it.
        assert_eq!(Launcher::typed(" mpv --loop ").argv("/a;ls b"), ["mpv", "--loop", "/a;ls b"]);
        assert!(Launcher::typed("  ").open(Path::new("/x")).is_err());
        let globs = "50:application/gzip:*.gz\n50:application/x-compressed-tar:*.tar.gz\n50:text/rust:*.rs\n50:image/png:*.png";
        let sub = "application/x-compressed-tar application/gzip";
        assert_eq!(types("A.TAR.GZ", globs, sub), ["application/x-compressed-tar", "application/gzip"]);
        assert_eq!(types("m.rs", globs, sub), ["text/rust", "text/plain"]);
        assert!(types("README", globs, sub).is_empty());
    }

    #[test]
    fn default_apps() {
        let list = "[Added Associations]\ntext/rust=no.desktop;\n[Default Applications]\ntext/rust=;ed.desktop;vi.desktop;\n";
        assert_eq!(chosen(list, "text/rust").as_deref(), Some("ed.desktop"));
        assert_eq!(chosen(list, "text/plain"), None);
        assert!(find("../x.desktop").is_none());
        if Command::new("xdg-mime").arg("--version").output().is_err() {
            return;
        }
        // In a folder of its own, never the user's settings.
        let dir = std::env::temp_dir().join(format!("oxipane-mime-{}", std::process::id()));
        let file = dir.join("mimeapps.list");
        for id in ["one.desktop", "two.desktop"] {
            set_default_in(&file, "text/rust", id).unwrap();
            set_default_in(&file, "image/png", "pic.desktop").unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert_eq!((chosen(&text, "text/rust").as_deref(), chosen(&text, "image/png").as_deref()), (Some(id), Some("pic.desktop")));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn picked_app_gets_the_file() {
        let dir = std::env::temp_dir().join(format!("oxipane-apps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.txt");
        std::fs::write(&file, "x").unwrap();
        Launcher::typed("cp -- %f copied").open(&file).unwrap();
        let done = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::read(dir.join("copied")).is_ok_and(|b| b == b"x")
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(done);
        assert!(Launcher::typed("no-such-program-here").open(&file).is_err());
    }
}
