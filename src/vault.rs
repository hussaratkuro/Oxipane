//! Connection passwords from Oxivault, the same way
//! Oxitrunk gets its repository logins:
//!
//! ```text
//! oxivault credential get --ref <credential_ref> (--password-stdin | --fingerprint)
//!   stdin:  the Oxivault master password and a newline
//!   stdout: {"username": "...", "password": "...", ...}
//!   exit status ≠ 0 with the reason on stderr when it fails
//! ```
//!
//! `OXIPANE_VAULT` names another program with the same contract (tests).

use crate::fs::ConnConfig;
use serde::Deserialize;
use std::io::Write;
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Deserialize)]
pub struct Credential {
    #[serde(default)]
    pub username: String,
    pub password: String,
}

pub fn program() -> Result<PathBuf, String> {
    let name = std::env::var("OXIPANE_VAULT").unwrap_or_else(|_| "oxivault".into());
    let p = PathBuf::from(&name);
    if p.is_absolute() {
        return Ok(p);
    }
    crate::apps::installed(&name).ok_or_else(|| format!("Oxivault isn't installed ({name} not found). Install Oxivault first."))
}

/// Whether Oxivault takes a fingerprint (an older one, or none, doesn't).
pub fn fingerprint_on() -> bool {
    let Ok(exe) = program() else { return false };
    let null = Stdio::null;
    Command::new(exe).args(["credential", "fingerprint"]).stdin(null()).stdout(null()).stderr(null()).status().is_ok_and(|s| s.success())
}

#[derive(Default)]
struct Wait {
    off: bool,
    /// Oxivault waits for a finger while this stays open.
    pipe: Option<ChildStdin>,
}

/// Oxivault waiting for a finger; `call_off` ends that and frees the reader.
#[derive(Clone, Default)]
pub struct Touch(Arc<Mutex<Wait>>);

impl Touch {
    fn wait(&self) -> std::sync::MutexGuard<'_, Wait> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hold(&self, pipe: Option<ChildStdin>) {
        let mut w = self.wait();
        w.pipe = pipe.filter(|_| !w.off);
    }

    pub fn call_off(&self) {
        *self.wait() = Wait { off: true, pipe: None };
    }

    /// Called off: whatever comes of it no longer counts.
    pub fn is_off(&self) -> bool {
        self.wait().off
    }
}

/// The prompt's hold on a touch: closing the prompt calls it off.
pub struct Waiting(pub Touch);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.call_off();
    }
}

/// How Oxivault is unlocked.
pub enum Key {
    Master(String),
    Finger(Touch),
}

/// Fills username/password of every connection with a credential_ref. Each
/// gets `None` or its own error; `Err` when none could be read (no Oxivault,
/// or a wrong master password), so the prompt can say so.
pub fn resolve(conns: &mut [ConnConfig], key: &Key) -> Result<Vec<Option<String>>, String> {
    let exe = program()?;
    let mut errors = Vec::new();
    for c in conns.iter_mut() {
        if c.credential_ref.trim().is_empty() {
            errors.push(None);
            continue;
        }
        match fetch(&exe, c.credential_ref.trim(), key) {
            Ok(cred) => {
                if c.username.is_empty() {
                    c.username = cred.username;
                }
                c.password = cred.password;
                errors.push(None);
            }
            Err(e) => errors.push(Some(e)),
        }
    }
    let asked = conns.iter().filter(|c| !c.credential_ref.trim().is_empty()).count();
    let failed: Vec<&String> = errors.iter().flatten().collect();
    if asked > 0 && failed.len() == asked {
        return Err(failed[0].clone());
    }
    Ok(errors)
}

pub fn fetch(exe: &PathBuf, reference: &str, key: &Key) -> Result<Credential, String> {
    let mut child = Command::new(exe)
        .args(["credential", "get", "--ref", reference, if matches!(key, Key::Master(_)) { "--password-stdin" } else { "--fingerprint" }])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdin = child.stdin.take();
    match key {
        // Write and close stdin before waiting, so the vault never blocks on it.
        Key::Master(master) => {
            if let Some(mut stdin) = stdin {
                stdin.write_all(format!("{master}\n").as_bytes()).map_err(|e| e.to_string())?;
            }
        }
        Key::Finger(touch) => touch.hold(stdin),
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let msg = msg.trim_start_matches("oxivault: ").to_string();
        return Err(format!("Oxivault login {reference:?}: {}", if msg.is_empty() { out.status.to_string() } else { msg }));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Oxivault's answer for {reference:?} isn't valid: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_through_the_vault_contract() {
        let dir = std::env::temp_dir().join(format!("oxipane-vault-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fakevault");
        std::fs::write(&fake, "#!/bin/sh\nread pw\n[ \"$pw\" = secret ] || { echo 'oxivault: Wrong master password' >&2; exit 1; }\necho '{\"username\":\"bob\",\"password\":\"p-'\"$4\"'\",\"totp\":null,\"uri\":null}'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = fetch(&fake, "work", &Key::Master("nope".into())).err().unwrap();
        assert!(err.contains("Wrong master password"), "{err}");
        let c = fetch(&fake, "work", &Key::Master("secret".into())).unwrap();
        assert_eq!((c.username.as_str(), c.password.as_str()), ("bob", "p-work"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_touch_unlocks_or_is_called_off() {
        let dir = std::env::temp_dir().join(format!("oxipane-touch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fakevault");
        std::fs::write(&fake, "#!/bin/sh\n[ \"$5\" = --fingerprint ] || exit 1\n[ \"$4\" = now ] && { echo '{\"username\":\"bob\",\"password\":\"pw\"}'; exit 0; }\ncat >/dev/null\necho 'oxivault: Cancelled' >&2\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let get = |r: &str, t: &Touch| loop {
            match fetch(&fake, r, &Key::Finger(t.clone())) {
                Err(e) if e.contains("os error 26") => std::thread::sleep(std::time::Duration::from_millis(20)),
                r => break r,
            }
        };
        assert_eq!(get("now", &Touch::default()).ok().unwrap().password, "pw");
        let waiting = Waiting(Touch::default());
        let touch = waiting.0.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(waiting);
        });
        assert!(get("later", &touch).err().unwrap().contains("Cancelled") && touch.is_off());
        assert!(get("later", &touch).is_err(), "called off before it started");
        std::fs::remove_dir_all(dir).ok();
    }
}
