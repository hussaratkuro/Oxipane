//! The trash other file managers share (the freedesktop.org one): what's in
//! it, putting things back, and deleting them for good. Moving things in is
//! left to `gio trash`, which knows every disk's own trash folder.

use crate::fs::{Progress, Res};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Clone, Debug)]
pub struct TrashItem {
    /// The trash folder it's in.
    trash: PathBuf,
    /// Its name in there.
    name: OsString,
    /// Where it was.
    pub orig: PathBuf,
    /// When it was trashed, as written (YYYY-MM-DDThh:mm:ss).
    pub deleted: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

impl TrashItem {
    fn file(&self) -> PathBuf {
        self.trash.join("files").join(&self.name)
    }
    fn info(&self) -> PathBuf {
        let mut n = self.name.clone();
        n.push(".trashinfo");
        self.trash.join("info").join(n)
    }
    pub fn label(&self) -> String {
        self.orig.file_name().unwrap_or(self.name.as_os_str()).to_string_lossy().into_owned()
    }
}

/// "%2F" and friends back into bytes.
fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut k = 0;
    while k < b.len() {
        let hex = b.get(k + 1..k + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[k], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                k += 3;
            }
            (c, _) => {
                out.push(c);
                k += 1;
            }
        }
    }
    out
}

/// The trash folders on this computer, each with the folder its paths start from.
fn trash_dirs() -> Vec<(PathBuf, PathBuf)> {
    let home = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| crate::home().join(".local/share"));
    let mut v = vec![(home.join("Trash"), PathBuf::from("/"))];
    let uid = rustix::process::getuid().as_raw();
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    for top in mounts.lines().filter_map(|l| l.split(' ').nth(1)) {
        // Spaces and such are written as \040.
        let top = PathBuf::from(OsString::from_vec(unescape(&top.replace("\\040", "%20").replace("\\011", "%09").replace("\\134", "%5C"))));
        use std::os::unix::fs::PermissionsExt;
        let shared = top.join(".Trash");
        // A shared .Trash is only used when it's a real folder with the sticky bit.
        if std::fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0) {
            v.push((shared.join(uid.to_string()), top.clone()));
        }
        v.push((top.join(format!(".Trash-{uid}")), top));
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|(d, _)| d.join("info").is_dir() && std::fs::canonicalize(d).is_ok_and(|c| seen.insert(c)));
    v
}

/// What's in a trash folder, newest first.
fn list_in(trash: &Path, top: &Path) -> Vec<TrashItem> {
    let sizes = std::fs::read_to_string(trash.join("directorysizes")).unwrap_or_default();
    let dir_size = |name: &OsString| {
        sizes.lines().find_map(|l| {
            let mut p = l.splitn(3, ' ');
            let (size, _, n) = (p.next()?, p.next()?, p.next()?);
            (unescape(n) == name.as_bytes()).then(|| size.parse().ok()).flatten()
        })
    };
    let Ok(rd) = std::fs::read_dir(trash.join("info")) else { return vec![] };
    let mut v: Vec<TrashItem> = rd
        .flatten()
        .filter_map(|f| {
            let name = f.file_name();
            let name = OsString::from(name.to_str()?.strip_suffix(".trashinfo")?);
            let text = std::fs::read_to_string(f.path()).ok()?;
            let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim_start().strip_prefix('=').map(str::trim));
            let orig = top.join(OsString::from_vec(unescape(get("Path")?)));
            let meta = std::fs::symlink_metadata(trash.join("files").join(&name)).ok()?;
            let is_dir = meta.is_dir();
            let size = if is_dir { dir_size(&name) } else { Some(meta.len()) };
            Some(TrashItem { trash: trash.into(), name, orig, deleted: get("DeletionDate").unwrap_or_default().into(), is_dir, size })
        })
        .collect();
    v.sort_by(|a, b| b.deleted.cmp(&a.deleted));
    v
}

/// Everything in the trash, newest first.
pub fn list() -> Vec<TrashItem> {
    let mut v: Vec<TrashItem> = trash_dirs().iter().flat_map(|(d, top)| list_in(d, top)).collect();
    v.sort_by(|a, b| b.deleted.cmp(&a.deleted));
    v
}

/// Drops an item's note and its line in the folder sizes.
fn forget(item: &TrashItem) -> Res<()> {
    std::fs::remove_file(item.info()).map_err(|e| format!("{}: {e}", item.info().display()))?;
    let sizes = item.trash.join("directorysizes");
    if let Ok(text) = std::fs::read_to_string(&sizes) {
        let keep: String = text.lines().filter(|l| l.splitn(3, ' ').nth(2).is_none_or(|n| unescape(n) != item.name.as_bytes())).map(|l| format!("{l}\n")).collect();
        let part = item.trash.join(".directorysizes.oxipane");
        // Written beside it and renamed, so it's never half written.
        let _ = std::fs::write(&part, keep).and_then(|_| std::fs::rename(&part, &sizes));
    }
    Ok(())
}

/// Puts it back where it was, unless something is there now.
pub fn restore(item: &TrashItem) -> Res<()> {
    if std::fs::symlink_metadata(&item.orig).is_ok() {
        return Err(format!("{} is there already; move that away first.", item.orig.display()));
    }
    if let Some(d) = item.orig.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    std::fs::rename(item.file(), &item.orig).map_err(|e| format!("{}: {e}", item.orig.display()))?;
    forget(item)
}

/// Deletes it for good.
pub fn purge(item: &TrashItem, job: &Progress) -> Res<()> {
    job.check()?;
    let f = item.file();
    let r = if item.is_dir { std::fs::remove_dir_all(&f) } else { std::fs::remove_file(&f) };
    r.map_err(|e| format!("{}: {e}", item.label()))?;
    job.files.fetch_add(1, Ordering::Relaxed);
    forget(item)
}

/// Moves local files and folders to the trash.
pub fn put(paths: &[String], job: &Progress) -> Res<String> {
    let mut cmd = std::process::Command::new("gio");
    cmd.arg("trash").arg("--").args(paths);
    crate::fs::run_tool(&mut cmd, vec![], None, job, "Moving to the trash needs the gio program (the glib2 package); it isn't installed.")
        .map_err(|e| format!("{e}\nShift+Delete deletes them for good instead."))?;
    Ok(format!("Moved {} item(s) to the trash", paths.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_restore_and_purge() {
        let root = std::env::temp_dir().join(format!("oxipane-trash-{}", std::process::id()));
        let trash = root.join("Trash");
        for d in ["files/folder/inner", "info", "home"] {
            std::fs::create_dir_all(if d == "home" { root.join(d) } else { trash.join(d) }).unwrap();
        }
        std::fs::write(trash.join("files/a b.txt"), "hello").unwrap();
        std::fs::write(trash.join("files/folder/inner/x"), "x").unwrap();
        let home = root.join("home").to_string_lossy().into_owned();
        let note = |name: &str, path: &str, when: &str| std::fs::write(trash.join("info").join(format!("{name}.trashinfo")), format!("[Trash Info]\nPath={path}\nDeletionDate={when}\n")).unwrap();
        note("a b.txt", &format!("{home}/docs/a%20b.txt"), "2026-11-01T10:00:00");
        note("folder", &format!("{home}/folder"), "2026-11-02T10:00:00");
        note("gone", &format!("{home}/gone"), "2026-11-03T10:00:00");
        std::fs::write(trash.join("directorysizes"), "1 1 other\n4096 1 folder\n").unwrap();

        let v = list_in(&trash, Path::new("/"));
        assert_eq!(v.iter().map(|i| i.label()).collect::<Vec<_>>(), ["folder", "a b.txt"], "newest first; a note without its file is left out");
        assert_eq!((v[0].size, v[1].size, v[0].is_dir), (Some(4096), Some(5), true));
        assert_eq!(v[1].orig, Path::new(&home).join("docs/a b.txt"));

        restore(&v[1]).unwrap();
        assert_eq!(std::fs::read_to_string(Path::new(&home).join("docs/a b.txt")).unwrap(), "hello", "its folder is made again");
        std::fs::create_dir_all(Path::new(&home).join("folder")).unwrap();
        assert!(restore(&v[0]).is_err(), "never over something that's there now");
        purge(&v[0], &Progress::default()).unwrap();
        assert!(list_in(&trash, Path::new("/")).is_empty());
        assert!(!trash.join("files/folder").exists());
        assert_eq!(std::fs::read_to_string(trash.join("directorysizes")).unwrap(), "1 1 other\n");
        assert_eq!(unescape("a%2Fb%zz%4"), b"a/b%zz%4");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
