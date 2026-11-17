//! Connection passwords from Oxivault, the same way
//! Oxitrunk gets its repository logins:
//!
//! ```text
//! oxivault credential get --ref <credential_ref> --password-stdin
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
use std::process::{Command, Stdio};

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
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(&name)));
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(&name))
        .chain(beside)
        .chain(std::iter::once(crate::home().join(".local/bin").join(&name)))
        .find(|c| c.is_file())
        .ok_or_else(|| format!("Oxivault isn't installed ({name} not found). Install Oxivault first."))
}

/// Fills username/password of every connection with a credential_ref. Each
/// gets `None` or its own error; `Err` when none could be read (no Oxivault,
/// or a wrong master password), so the prompt can say so.
pub fn resolve(conns: &mut [ConnConfig], master: &str) -> Result<Vec<Option<String>>, String> {
    let exe = program()?;
    let mut errors = Vec::new();
    for c in conns.iter_mut() {
        if c.credential_ref.trim().is_empty() {
            errors.push(None);
            continue;
        }
        match fetch(&exe, c.credential_ref.trim(), master) {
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

pub fn fetch(exe: &PathBuf, reference: &str, master: &str) -> Result<Credential, String> {
    let mut child = Command::new(exe)
        .args(["credential", "get", "--ref", reference, "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Write and close stdin before waiting, so the vault never blocks on it.
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(format!("{master}\n").as_bytes()).map_err(|e| e.to_string())?;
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
        let err = fetch(&fake, "work", "nope").err().unwrap();
        assert!(err.contains("Wrong master password"), "{err}");
        let c = fetch(&fake, "work", "secret").unwrap();
        assert_eq!((c.username.as_str(), c.password.as_str()), ("bob", "p-work"));
        std::fs::remove_dir_all(dir).ok();
    }
}
