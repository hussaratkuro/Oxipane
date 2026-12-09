//! Where files live: this computer, or a remote server over SFTP or FTP.
//! Every operation (list, copy, move, delete…) works on an `Fs` and a
//! `/`-separated path, so the panels never care which one they show.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub type Res<T> = Result<T, String>;

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: Option<u32>,
}

impl Entry {
    pub fn up() -> Self {
        Self { name: "..".into(), is_dir: true, is_link: false, size: 0, modified: None, mode: None }
    }
    pub fn ext(&self) -> &str {
        if self.is_dir {
            return "";
        }
        match self.name.rfind('.') {
            Some(k) if k > 0 => &self.name[k + 1..],
            _ => "",
        }
    }
}

/// A saved remote connection (the connections file in the config folder). The
/// password is never written there: it comes from Oxivault (`credential_ref`)
/// or is typed for this session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnConfig {
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub credential_ref: String,
    pub path: String,
    /// SMB only: the shared folder on the server.
    pub share: String,
    /// In memory only: from Oxivault or the sign-in prompt.
    pub password: String,
}

impl ConnConfig {
    /// FTP or FTPS.
    pub fn is_ftp(&self) -> bool {
        matches!(self.protocol.as_str(), "ftp" | "ftps")
    }
    pub fn is_smb(&self) -> bool {
        self.protocol == "smb"
    }
    pub fn port(&self) -> u16 {
        if self.port != 0 {
            self.port
        } else if self.is_ftp() {
            21
        } else if self.is_smb() {
            445
        } else {
            22
        }
    }
    pub fn label(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        let user = if self.username.is_empty() { String::new() } else { format!("{}@", self.username) };
        format!("{user}{}", self.host)
    }
    pub fn url(&self) -> String {
        let user = if self.username.is_empty() { String::new() } else { format!("{}@", self.username) };
        let scheme = if self.protocol.is_empty() { "sftp" } else { self.protocol.as_str() };
        if self.is_smb() {
            return format!("smb://{user}{}/{}", self.host, self.share.trim_matches('/'));
        }
        format!("{scheme}://{user}{}:{}", self.host, self.port())
    }
}

pub fn parse_connections(text: &str) -> Vec<ConnConfig> {
    let mut out = Vec::new();
    let mut cur = ConnConfig::default();
    let flush = |cur: &mut ConnConfig, out: &mut Vec<ConnConfig>| {
        if !cur.host.trim().is_empty() {
            if cur.protocol.is_empty() {
                cur.protocol = "sftp".into();
            }
            out.push(std::mem::take(cur));
        }
        *cur = ConnConfig::default();
    };
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            flush(&mut cur, &mut out);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().to_string();
        match k.trim().to_lowercase().as_str() {
            "name" => {
                if !cur.host.is_empty() {
                    flush(&mut cur, &mut out);
                }
                cur.name = v
            }
            "protocol" | "type" => cur.protocol = v.to_lowercase(),
            "host" | "server" => cur.host = v,
            "port" => cur.port = v.parse().unwrap_or(0),
            "username" | "user" => cur.username = v,
            "credential_ref" | "credential" => cur.credential_ref = v,
            "path" | "dir" => cur.path = v,
            "share" => cur.share = v,
            _ => {}
        }
    }
    flush(&mut cur, &mut out);
    out
}

pub fn format_connections(list: &[ConnConfig]) -> String {
    let mut s = String::from("# Oxipane connections. Passwords are never stored here: set credential_ref\n# to the login's name in Oxivault (\"name\", \"folder/name\" or its id).\n");
    for c in list {
        s += "\n";
        for (k, v) in [("name", c.name.clone()), ("protocol", c.protocol.clone()), ("host", c.host.clone()), ("port", if c.port == 0 { String::new() } else { c.port.to_string() }), ("username", c.username.clone()), ("credential_ref", c.credential_ref.clone()), ("share", c.share.clone()), ("path", c.path.clone())] {
            if !v.trim().is_empty() {
                s += &format!("{k}={}\n", v.trim());
            }
        }
    }
    s
}

pub fn load_connections() -> Vec<ConnConfig> {
    std::fs::read_to_string(crate::config_file("connections.txt")).map(|t| parse_connections(&t)).unwrap_or_default()
}

pub fn save_connections(list: &[ConnConfig]) -> Res<()> {
    let file = crate::config_file("connections.txt");
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&file, format_connections(list)).map_err(|e| format!("{}: {e}", file.display()))
}

// ── remote sessions ─────────────────────────────────────────────────────────

pub enum Conn {
    Sftp { _sess: ssh2::Session, sftp: ssh2::Sftp },
    /// FTP, or FTPS once the control connection is secured.
    Ftp(suppaftp::NativeTlsFtpStream),
    Smb(pavao::SmbClient),
}

pub struct Remote {
    pub cfg: ConnConfig,
    pub home: String,
    conn: Mutex<Conn>,
}

/// Why a connection didn't open.
pub enum ConnectError {
    /// The server isn't one you trusted yet (SSH known hosts, or an FTPS certificate
    /// no authority vouches for): its SHA256 fingerprint.
    UnknownHost(String),
    /// The server refused the username and password.
    Auth(String),
    Other(String),
}

fn known_hosts_name(cfg: &ConnConfig) -> String {
    if cfg.port() == 22 { cfg.host.clone() } else { format!("[{}]:{}", cfg.host, cfg.port()) }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..c.len() + 1 {
            s.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
        }
    }
    s
}

/// FTPS with a certificate no authority vouches for: taken only if its fingerprint
/// is the pinned one. With no pin yet, the first one seen becomes it, so the data
/// connections that follow must show the same certificate.
#[derive(Debug)]
struct PinnedTls {
    tls: native_tls::TlsConnector,
    pin: Arc<Mutex<Option<String>>>,
}

impl suppaftp::TlsConnector for PinnedTls {
    type Stream = <suppaftp::NativeTlsConnector as suppaftp::TlsConnector>::Stream;
    fn connect(&self, domain: &str, stream: TcpStream) -> suppaftp::FtpResult<Self::Stream> {
        let sec = |e: String| suppaftp::FtpError::SecureError(e);
        let s = self.tls.connect(domain, stream).map_err(|e| sec(e.to_string()))?;
        let der = s.peer_certificate().ok().flatten().and_then(|c| c.to_der().ok()).ok_or_else(|| sec("the server sent no certificate".into()))?;
        let fp = format!("SHA256:{}", b64(&openssl::sha::sha256(&der)));
        let mut pin = self.pin.lock().unwrap();
        if pin.as_ref().is_some_and(|p| *p != fp) {
            return Err(sec("the server's certificate changed since you trusted it. That can mean someone is in between; check it, and remove its line from ftps_hosts.txt in Oxipane's config folder if it's expected.".into()));
        }
        *pin = Some(fp);
        Ok(s.into())
    }
}

pub fn connect(cfg: &ConnConfig, trust_new_host: bool) -> Result<Remote, ConnectError> {
    let other = |e: &dyn std::fmt::Display| ConnectError::Other(e.to_string());
    let addr = (cfg.host.as_str(), cfg.port()).to_socket_addrs().map_err(|e| other(&format!("{}: {e}", cfg.host)))?.next().ok_or_else(|| other(&"no address"))?;
    if cfg.is_smb() {
        return connect_smb(cfg);
    }
    if cfg.is_ftp() {
        let mut ftp = suppaftp::NativeTlsFtpStream::connect_timeout(addr, Duration::from_secs(15)).map_err(|e| other(&e))?;
        if cfg.protocol == "ftps" {
            // Explicit FTPS (AUTH TLS). A certificate an authority vouches for is taken like a browser
            // does; any other (a NAS's own, or one named differently) goes by fingerprint, like ssh.
            let strict = native_tls::TlsConnector::new().map_err(|e| other(&e))?;
            ftp = match ftp.into_secure(suppaftp::NativeTlsConnector::from(strict), &cfg.host) {
                Ok(f) => f,
                Err(_) => {
                    let id = format!("{}:{} ", cfg.host, cfg.port());
                    let file = crate::config_file("ftps_hosts.txt");
                    let known = std::fs::read_to_string(&file).unwrap_or_default();
                    let pinned = known.lines().find_map(|l| l.strip_prefix(&id).map(str::to_string));
                    let pin = Arc::new(Mutex::new(pinned.clone()));
                    let tls = native_tls::TlsConnector::builder().danger_accept_invalid_certs(true).danger_accept_invalid_hostnames(true).build().map_err(|e| other(&e))?;
                    let plain = suppaftp::NativeTlsFtpStream::connect_timeout(addr, Duration::from_secs(15)).map_err(|e| other(&e))?;
                    let f = plain.into_secure(PinnedTls { tls, pin: pin.clone() }, &cfg.host).map_err(|e| other(&format!("TLS: {e}")))?;
                    if pinned.is_none() {
                        // Nothing was sent to the server yet: the login waits for your word.
                        let fp = pin.lock().unwrap().clone().unwrap_or_default();
                        if !trust_new_host {
                            return Err(ConnectError::UnknownHost(fp));
                        }
                        if let Some(d) = file.parent() {
                            let _ = std::fs::create_dir_all(d);
                        }
                        std::fs::write(&file, format!("{known}{id}{fp}\n")).map_err(|e| other(&format!("{}: {e}", file.display())))?;
                    }
                    f
                }
            };
        }
        let user = if cfg.username.is_empty() { "anonymous" } else { cfg.username.as_str() };
        ftp.login(user, cfg.password.as_str()).map_err(|e| ConnectError::Auth(e.to_string()))?;
        ftp.transfer_type(suppaftp::types::FileType::Binary).map_err(|e| other(&e))?;
        let home = ftp.pwd().unwrap_or_else(|_| "/".into());
        return Ok(Remote { cfg: cfg.clone(), home, conn: Mutex::new(Conn::Ftp(ftp)) });
    }
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(15)).map_err(|e| other(&e))?;
    let mut sess = ssh2::Session::new().map_err(|e| other(&e))?;
    sess.set_tcp_stream(tcp);
    sess.handshake().map_err(|e| other(&e))?;
    // The server must be one you know: the SSH known hosts, like ssh itself.
    let (key, kind) = sess.host_key().ok_or_else(|| other(&"the server sent no host key"))?;
    let key = key.to_vec();
    let mut kh = sess.known_hosts().map_err(|e| other(&e))?;
    let kh_file = crate::home().join(".ssh/known_hosts");
    let _ = kh.read_file(&kh_file, ssh2::KnownHostFileKind::OpenSSH);
    match kh.check_port(&cfg.host, cfg.port(), &key) {
        ssh2::CheckResult::Match => {}
        ssh2::CheckResult::Mismatch => {
            return Err(other(&format!("{}'s host key changed since you last connected. That can mean someone is in between; check it, and fix ~/.ssh/known_hosts yourself if it's expected.", cfg.host)));
        }
        _ => {
            let fp = sess.host_key_hash(ssh2::HashType::Sha256).map(b64).unwrap_or_default();
            if !trust_new_host {
                return Err(ConnectError::UnknownHost(format!("SHA256:{fp}")));
            }
            kh.add(&known_hosts_name(cfg), &key, "added by Oxipane", kind.into()).map_err(|e| other(&e))?;
            if let Some(d) = kh_file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            kh.write_file(&kh_file, ssh2::KnownHostFileKind::OpenSSH).map_err(|e| other(&format!("known_hosts: {e}")))?;
        }
    }
    let user = if cfg.username.is_empty() { std::env::var("USER").unwrap_or_default() } else { cfg.username.clone() };
    if !cfg.password.is_empty() {
        sess.userauth_password(&user, &cfg.password).map_err(|e| ConnectError::Auth(e.to_string()))?;
    } else {
        // No password: your ssh agent, then your usual key files.
        if sess.userauth_agent(&user).is_err() {
            for k in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                let p = crate::home().join(".ssh").join(k);
                if p.exists() && sess.userauth_pubkey_file(&user, None, &p, None).is_ok() {
                    break;
                }
            }
        }
        if !sess.authenticated() {
            return Err(ConnectError::Auth("The server wants a password.".into()));
        }
    }
    let sftp = sess.sftp().map_err(|e| other(&e))?;
    let home = sftp.realpath(Path::new(".")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into());
    Ok(Remote { cfg: cfg.clone(), home, conn: Mutex::new(Conn::Sftp { _sess: sess, sftp }) })
}

/// SMB (Windows shares, Samba) through the system's libsmbclient.
fn connect_smb(cfg: &ConnConfig) -> Result<Remote, ConnectError> {
    let share = cfg.share.trim().trim_matches('/');
    if share.is_empty() {
        return Err(ConnectError::Other("Type the share's name (the shared folder on the server).".into()));
    }
    let server = if cfg.port() == 445 { format!("smb://{}", cfg.host) } else { format!("smb://{}:{}", cfg.host, cfg.port()) };
    // "DOMAIN\user" picks the domain (workgroup); no username means guest.
    let (workgroup, user) = match cfg.username.split_once('\\') {
        Some((d, u)) => (d.to_string(), u.to_string()),
        None => ("WORKGROUP".to_string(), if cfg.username.is_empty() { "guest".to_string() } else { cfg.username.clone() }),
    };
    let creds = pavao::SmbCredentials::default().server(server).share(format!("/{share}")).username(user).password(cfg.password.as_str()).workgroup(workgroup);
    let client = pavao::SmbClient::new(creds, pavao::SmbOptions::default().one_share_per_server(true)).map_err(|e| ConnectError::Other(e.to_string()))?;
    // Nothing is sent until the first request: list the share to find out.
    if let Err(e) = client.list_dir("/") {
        return Err(match &e {
            pavao::SmbError::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => ConnectError::Auth(e.to_string()),
            _ => ConnectError::Other(format!("smb://{}/{share}: {e}", cfg.host)),
        });
    }
    Ok(Remote { cfg: cfg.clone(), home: "/".into(), conn: Mutex::new(Conn::Smb(client)) })
}

// ── one interface for both ──────────────────────────────────────────────────

#[derive(Clone)]
pub enum Fs {
    Local,
    Remote(Arc<Remote>),
}

impl Fs {
    pub fn same(&self, o: &Fs) -> bool {
        match (self, o) {
            (Fs::Local, Fs::Local) => true,
            (Fs::Remote(a), Fs::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Fs::Local)
    }

    fn with<T>(&self, f: impl FnOnce(&mut Conn) -> Res<T>) -> Res<T> {
        let Fs::Remote(r) = self else { unreachable!() };
        let mut c = r.conn.lock().map_err(|_| "connection lost".to_string())?;
        // FTP servers hang up on an idle login: ask first, and sign in again if nobody answers.
        // One NOOP per operation; remember the last use and skip it when recent if that ever shows.
        if let Conn::Ftp(ftp) = &mut *c
            && ftp.noop().is_err()
        {
            let again = connect(&r.cfg, false).map_err(|e| match e {
                ConnectError::Auth(e) | ConnectError::Other(e) => format!("{} hung up, and signing in again failed: {e}", r.cfg.host),
                ConnectError::UnknownHost(_) => format!("{} hung up, and now shows a certificate you haven't trusted. Connect again to check it.", r.cfg.host),
            })?;
            *c = again.conn.into_inner().map_err(|_| "connection lost".to_string())?;
        }
        f(&mut c)
    }

    pub fn list(&self, dir: &str) -> Res<Vec<Entry>> {
        match self {
            Fs::Local => {
                let rd = std::fs::read_dir(dir).map_err(|e| format!("{dir}: {e}"))?;
                Ok(rd
                    .flatten()
                    .map(|d| {
                        let lmeta = d.metadata().ok();
                        let is_link = lmeta.as_ref().is_some_and(|m| m.file_type().is_symlink());
                        // Links show what they point at, like other file managers.
                        let meta = if is_link { std::fs::metadata(d.path()).ok().or(lmeta) } else { lmeta };
                        use std::os::unix::fs::PermissionsExt;
                        Entry {
                            name: d.file_name().to_string_lossy().into_owned(),
                            is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                            is_link,
                            size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                            modified: meta.as_ref().and_then(|m| m.modified().ok()),
                            mode: meta.as_ref().map(|m| m.permissions().mode()),
                        }
                    })
                    .collect())
            }
            Fs::Remote(_) => self.with(|c| match c {
                Conn::Sftp { sftp, .. } => Ok(sftp
                    .readdir(Path::new(dir))
                    .map_err(|e| format!("{dir}: {e}"))?
                    .into_iter()
                    .filter_map(|(p, st)| {
                        let name = p.file_name()?.to_string_lossy().into_owned();
                        let is_link = st.file_type().is_symlink();
                        let st = if is_link { sftp.stat(&p).unwrap_or(st) } else { st };
                        Some(Entry {
                            name,
                            is_dir: st.is_dir(),
                            is_link,
                            size: st.size.unwrap_or(0),
                            modified: st.mtime.map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(t)),
                            mode: st.perm,
                        })
                    })
                    .filter(|e| e.name != "." && e.name != "..")
                    .collect()),
                Conn::Smb(smb) => {
                    let err = |e: pavao::SmbError| format!("{dir}: {e}");
                    let kind = |t: pavao::SmbDirentType| (matches!(t, pavao::SmbDirentType::Dir | pavao::SmbDirentType::FileShare), t == pavao::SmbDirentType::Link);
                    Ok(match smb.list_dirplus(dir) {
                        Ok(list) => list
                            .iter()
                            .filter(|e| e.name() != "." && e.name() != "..")
                            .map(|e| {
                                let (is_dir, is_link) = kind(e.get_type());
                                Entry { name: e.name().to_string(), is_dir, is_link, size: if is_dir { 0 } else { e.size }, modified: Some(e.mtime), mode: None }
                            })
                            .collect(),
                        // Older servers: names first, then each one's details.
                        Err(_) => smb
                            .list_dir(dir)
                            .map_err(err)?
                            .iter()
                            .filter(|e| e.name() != "." && e.name() != "..")
                            .map(|e| {
                                let (is_dir, is_link) = kind(e.get_type());
                                let st = smb.stat(join(dir, e.name())).ok();
                                Entry { name: e.name().to_string(), is_dir, is_link, size: st.as_ref().filter(|_| !is_dir).map(|s| s.size).unwrap_or(0), modified: st.map(|s| s.modified), mode: None }
                            })
                            .collect(),
                    })
                }
                Conn::Ftp(ftp) => {
                    let lines = ftp.list(Some(dir)).map_err(|e| format!("{dir}: {e}"))?;
                    Ok(lines
                        .iter()
                        .filter_map(|l| suppaftp::list::File::try_from(l.as_str()).ok())
                        .filter(|f| f.name() != "." && f.name() != "..")
                        .map(|f| Entry {
                            name: f.name().to_string(),
                            is_dir: f.is_directory(),
                            is_link: f.is_symlink(),
                            size: f.size() as u64,
                            modified: Some(f.modified()),
                            mode: None,
                        })
                        .collect())
                }
            }),
        }
    }

    pub fn is_dir(&self, path: &str) -> bool {
        match self {
            Fs::Local => Path::new(path).is_dir(),
            Fs::Remote(_) => self
                .with(|c| {
                    Ok(match c {
                        Conn::Sftp { sftp, .. } => sftp.stat(Path::new(path)).is_ok_and(|s| s.is_dir()),
                        Conn::Smb(smb) => smb.stat(path).is_ok_and(|s| s.mode.is_dir()),
                        Conn::Ftp(ftp) => {
                            let back = ftp.pwd().unwrap_or_default();
                            let ok = ftp.cwd(path).is_ok();
                            let _ = ftp.cwd(&back);
                            ok
                        }
                    })
                })
                .unwrap_or(false),
        }
    }

    pub fn mkdir(&self, path: &str) -> Res<()> {
        match self {
            Fs::Local => std::fs::create_dir(path).map_err(|e| format!("{path}: {e}")),
            Fs::Remote(_) => self.with(|c| match c {
                Conn::Sftp { sftp, .. } => sftp.mkdir(Path::new(path), 0o755).map_err(|e| format!("{path}: {e}")),
                Conn::Ftp(ftp) => ftp.mkdir(path).map_err(|e| format!("{path}: {e}")),
                Conn::Smb(smb) => smb.mkdir(path, pavao::SmbMode::from(0o755)).map_err(|e| format!("{path}: {e}")),
            }),
        }
    }

    pub fn rename(&self, from: &str, to: &str) -> Res<()> {
        match self {
            Fs::Local => std::fs::rename(from, to).map_err(|e| format!("{from}: {e}")),
            Fs::Remote(_) => self.with(|c| match c {
                Conn::Sftp { sftp, .. } => sftp.rename(Path::new(from), Path::new(to), None).map_err(|e| format!("{from}: {e}")),
                Conn::Ftp(ftp) => ftp.rename(from, to).map_err(|e| format!("{from}: {e}")),
                Conn::Smb(smb) => smb.rename(from, to).map_err(|e| format!("{from}: {e}")),
            }),
        }
    }

    /// Deletes a file, or a folder with everything in it.
    pub fn delete(&self, path: &str, is_dir: bool, job: &Progress) -> Res<()> {
        job.check()?;
        job.current(path);
        match self {
            Fs::Local => {
                let p = Path::new(path);
                let r = if is_dir && !p.is_symlink() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
                r.map_err(|e| format!("{path}: {e}"))?;
            }
            Fs::Remote(_) => {
                if is_dir {
                    for e in self.list(path)? {
                        self.delete(&join(path, &e.name), e.is_dir && !e.is_link, job)?;
                    }
                }
                self.with(|c| match c {
                    Conn::Sftp { sftp, .. } => if is_dir { sftp.rmdir(Path::new(path)) } else { sftp.unlink(Path::new(path)) }.map_err(|e| format!("{path}: {e}")),
                    Conn::Ftp(ftp) => if is_dir { ftp.rmdir(path) } else { ftp.rm(path) }.map_err(|e| format!("{path}: {e}")),
                    Conn::Smb(smb) => if is_dir { smb.rmdir(path) } else { smb.unlink(path) }.map_err(|e| format!("{path}: {e}")),
                })?;
            }
        }
        job.files.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Streams a file's bytes into `w`.
    pub fn read_into(&self, path: &str, w: &mut dyn Write) -> Res<()> {
        let err = |e: &dyn std::fmt::Display| format!("{path}: {e}");
        match self {
            Fs::Local => std::io::copy(&mut std::fs::File::open(path).map_err(|e| err(&e))?, w).map(|_| ()).map_err(|e| err(&e)),
            Fs::Remote(_) => self.with(|c| match c {
                Conn::Sftp { sftp, .. } => std::io::copy(&mut sftp.open(Path::new(path)).map_err(|e| err(&e))?, w).map(|_| ()).map_err(|e| err(&e)),
                Conn::Ftp(ftp) => ftp.retr(path, |r| std::io::copy(r, w).map(|_| ()).map_err(suppaftp::FtpError::ConnectionError)).map_err(|e| err(&e)),
                Conn::Smb(smb) => std::io::copy(&mut smb.open_with(path, pavao::SmbOpenOptions::default().read(true)).map_err(|e| err(&e))?, w).map(|_| ()).map_err(|e| err(&e)),
            }),
        }
    }

    /// Writes a file from `r`, replacing what's there.
    pub fn write_from(&self, path: &str, r: &mut dyn Read) -> Res<()> {
        let err = |e: &dyn std::fmt::Display| format!("{path}: {e}");
        match self {
            Fs::Local => std::io::copy(r, &mut std::fs::File::create(path).map_err(|e| err(&e))?).map(|_| ()).map_err(|e| err(&e)),
            Fs::Remote(_) => self.with(|c| match c {
                Conn::Sftp { sftp, .. } => std::io::copy(r, &mut sftp.create(Path::new(path)).map_err(|e| err(&e))?).map(|_| ()).map_err(|e| err(&e)),
                Conn::Ftp(ftp) => ftp.put_file(path, &mut &mut *r).map(|_| ()).map_err(|e| err(&e)),
                Conn::Smb(smb) => {
                    let mut f = smb.open_with(path, pavao::SmbOpenOptions::default().write(true).create(true).truncate(true)).map_err(|e| err(&e))?;
                    std::io::copy(r, &mut f).map(|_| ()).map_err(|e| err(&e))
                }
            }),
        }
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

pub fn parent(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => "/".into(),
        Some(k) => t[..k].to_string(),
    }
}

pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

// ── background jobs: copy, move, delete ────────────────────────────────────

/// Shared with the window while a job runs.
#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub cancel: AtomicBool,
    pub now: Mutex<String>,
    pub skipped: Mutex<Vec<String>>,
}

impl Progress {
    pub fn check(&self) -> Res<()> {
        if self.cancel.load(Ordering::Relaxed) { Err("Cancelled.".into()) } else { Ok(()) }
    }
    pub(crate) fn current(&self, p: &str) {
        if let Ok(mut n) = self.now.lock() {
            *n = p.to_string();
        }
    }
}

/// Counts bytes as they pass, and stops when the job is cancelled.
struct Counted<'a, T> {
    inner: T,
    job: &'a Progress,
}

impl<T: Write> Write for Counted<'_, T> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.job.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("Cancelled"));
        }
        let n = self.inner.write(b)?;
        self.job.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Read> Read for Counted<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.job.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("Cancelled"));
        }
        let n = self.inner.read(b)?;
        self.job.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

pub fn temp_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("oxipane-{}", std::process::id()))
}

/// Copies one file between any two places.
pub fn copy_file(src: &Fs, sp: &str, dst: &Fs, dp: &str, job: &Progress) -> Res<()> {
    job.check()?;
    job.current(sp);
    match (src, dst) {
        (_, Fs::Local) => {
            let f = std::fs::File::create(dp).map_err(|e| format!("{dp}: {e}"))?;
            let r = src.read_into(sp, &mut Counted { inner: f, job });
            if r.is_err() {
                let _ = std::fs::remove_file(dp);
            }
            r?;
            // Keep the executable bit and the like for local copies.
            if let (Fs::Local, Ok(m)) = (src, std::fs::metadata(sp)) {
                let _ = std::fs::set_permissions(dp, m.permissions());
            }
        }
        (Fs::Local, _) => {
            let f = std::fs::File::open(sp).map_err(|e| format!("{sp}: {e}"))?;
            dst.write_from(dp, &mut Counted { inner: f, job })?;
        }
        _ => {
            // Server to server goes through a temporary file here.
            let dir = temp_dir();
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let tmp = dir.join(format!("xfer-{}", job.files.load(Ordering::Relaxed)));
            let t = tmp.to_string_lossy().into_owned();
            let r = src.read_into(sp, &mut std::fs::File::create(&tmp).map_err(|e| e.to_string())?).and_then(|_| {
                let f = std::fs::File::open(&tmp).map_err(|e| format!("{t}: {e}"))?;
                dst.write_from(dp, &mut Counted { inner: f, job })
            });
            let _ = std::fs::remove_file(&tmp);
            r?;
        }
    }
    job.files.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Copies a file or a folder tree to `dp` (the new item's full path).
pub fn copy_tree(src: &Fs, sp: &str, is_dir: bool, dst: &Fs, dp: &str, overwrite: bool, job: &Progress, depth: u32) -> Res<()> {
    // a depth limit instead of tracking visited folders; 64 levels stops link loops.
    if depth > 64 {
        return Err(format!("{sp}: folders nested too deep (a link loop?)"));
    }
    if src.same(dst) && (dp == sp || dp.starts_with(&format!("{}/", sp.trim_end_matches('/')))) {
        return Err(format!("Can't copy {sp} into itself."));
    }
    if !is_dir {
        return copy_file(src, sp, dst, dp, job);
    }
    if !dst.is_dir(dp) {
        dst.mkdir(dp)?;
    }
    let have: std::collections::HashMap<String, bool> = dst.list(dp).unwrap_or_default().into_iter().map(|e| (e.name, e.is_dir)).collect();
    for e in src.list(sp)? {
        let (s, d) = (join(sp, &e.name), join(dp, &e.name));
        if !e.is_dir && have.contains_key(&e.name) && !overwrite {
            job.skipped.lock().unwrap().push(d);
            continue;
        }
        copy_tree(src, &s, e.is_dir, dst, &d, overwrite, job, depth + 1)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Op {
    Copy,
    Move,
}

/// Copies or moves `names` from `sdir` into `ddir` (or, for one item, to
/// `ddir` itself when that isn't a folder: a new name).
pub fn transfer(op: Op, src: &Fs, sdir: &str, items: &[Entry], dst: &Fs, dest: &str, overwrite: bool, job: &Progress) -> Res<String> {
    let into_dir = dst.is_dir(dest);
    if !into_dir && items.len() > 1 {
        dst.mkdir(dest)?;
    }
    let have: std::collections::HashSet<String> = if into_dir { dst.list(dest).unwrap_or_default().into_iter().map(|e| e.name).collect() } else { Default::default() };
    for e in items {
        let sp = join(sdir, &e.name);
        let dp = if into_dir || items.len() > 1 { join(dest, &e.name) } else { dest.to_string() };
        if !e.is_dir && have.contains(&e.name) && !overwrite {
            job.skipped.lock().unwrap().push(dp);
            continue;
        }
        if op == Op::Move && src.same(dst) && !(e.is_dir && have.contains(&e.name)) && src.rename(&sp, &dp).is_ok() {
            job.files.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        copy_tree(src, &sp, e.is_dir, dst, &dp, overwrite, job, 0)?;
        if op == Op::Move {
            src.delete(&sp, e.is_dir, job)?;
        }
    }
    let skipped = job.skipped.lock().unwrap();
    let verb = if op == Op::Copy { "Copied" } else { "Moved" };
    let mut msg = format!("{verb} {} file(s), {}", job.files.load(Ordering::Relaxed), human(job.bytes.load(Ordering::Relaxed)));
    if !skipped.is_empty() {
        msg += &format!("; {} already there and skipped:\n{}", skipped.len(), skipped.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
    }
    Ok(msg)
}

/// Finds names containing `query` (any case; `*` matches anything) below `dir`.
/// Bytes in a folder and everything below it (links aren't followed).
pub fn dir_size(fs: &Fs, dir: &str, depth: u32) -> Res<u64> {
    if depth > 64 {
        return Ok(0);
    }
    let mut total = 0;
    for e in fs.list(dir)? {
        total += if e.is_dir && !e.is_link { dir_size(fs, &join(dir, &e.name), depth + 1).unwrap_or(0) } else if e.is_link { 0 } else { e.size };
    }
    Ok(total)
}

pub fn search(fs: &Fs, dir: &str, query: &str, job: &Progress, out: &Mutex<Vec<String>>, depth: u32) -> Res<()> {
    if depth > 32 || out.lock().unwrap().len() >= 2000 {
        return Ok(());
    }
    job.check()?;
    job.current(dir);
    let Ok(list) = fs.list(dir) else { return Ok(()) };
    let q = query.to_lowercase();
    for e in &list {
        if glob_contains(&q, &e.name.to_lowercase()) {
            out.lock().unwrap().push(join(dir, &e.name));
        }
    }
    for e in list.iter().filter(|e| e.is_dir && !e.is_link) {
        search(fs, &join(dir, &e.name), query, job, out, depth + 1)?;
    }
    Ok(())
}

/// `*.rs` style when it has a `*`, otherwise "contains".
pub fn glob_contains(pat: &str, s: &str) -> bool {
    if !pat.contains('*') {
        return s.contains(pat);
    }
    let parts: Vec<&str> = pat.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(k) => rest = &rest[k + mid.len()..],
            None => return false,
        }
    }
    true
}

// ── archives ────────────────────────────────────────────────────────────────

/// What Alt+F5 can make.
pub const PACK_FORMATS: [&str; 7] = ["zip", "7z", "tar.gz", "tar.xz", "tar.zst", "tar.bz2", "tar"];
/// What else Alt+F6 can open.
const UNPACK_ONLY: [&str; 12] = ["tgz", "txz", "tzst", "tbz2", "tbz", "rar", "jar", "cab", "iso", "cpio", "deb", "rpm"];

/// "x.tar.gz" → ("x", "tar.gz"); None when it isn't an archive's name.
pub fn split_archive(name: &str) -> Option<(&str, &'static str)> {
    let low = name.to_ascii_lowercase();
    PACK_FORMATS.iter().chain(&UNPACK_ONLY).find_map(|x| {
        let stem = low.strip_suffix(x)?.strip_suffix('.')?;
        (!stem.is_empty() && !stem.ends_with('/')).then(|| (&name[..stem.len()], *x))
    })
}

/// Runs a helper program (bsdtar, gio) until it ends or the job is cancelled;
/// `missing` says what to install when it isn't there.
pub(crate) fn run_tool(cmd: &mut std::process::Command, names: Vec<u8>, out: Option<&Path>, job: &Progress, missing: &str) -> Res<()> {
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => missing.to_string(),
        _ => format!("{}: {e}", cmd.get_program().to_string_lossy()),
    })?;
    let (mut stdin, mut stderr) = (child.stdin.take().unwrap(), child.stderr.take().unwrap());
    std::thread::spawn(move || {
        let _ = stdin.write_all(&names);
    });
    let errors = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let status = loop {
        if let Err(e) = job.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if let Some(n) = out.and_then(|p| std::fs::metadata(p).ok()) {
            job.bytes.store(n.len(), Ordering::Relaxed);
        }
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if status.success() {
        return Ok(());
    }
    let e = errors.join().unwrap_or_default();
    if e.to_lowercase().contains("passphrase") {
        return Err("It's protected with a password, which Oxipane can't open yet.".into());
    }
    let e = e.lines().filter(|l| !l.contains("Error exit delayed")).take(20).collect::<Vec<_>>().join("\n");
    Err(if e.is_empty() { format!("{}: {status}", cmd.get_program().to_string_lossy()) } else { e })
}

fn bsdtar(cmd: &mut std::process::Command, names: Vec<u8>, out: Option<&Path>, job: &Progress) -> Res<()> {
    run_tool(cmd, names, out, job, "Archives need the bsdtar program (the libarchive package); it isn't installed.")
}

/// Packs entries of a local folder into a new archive; its name says the format.
pub fn pack(dir: &str, items: &[Entry], dest: &str, overwrite: bool, job: &Progress) -> Res<String> {
    let name = file_name(dest);
    if !split_archive(name).is_some_and(|(_, x)| PACK_FORMATS.contains(&x)) {
        return Err(format!("“{name}” has to end in one of: {}", PACK_FORMATS.map(|x| format!(".{x}")).join(" ")));
    }
    let to = Path::new(dest);
    if to.is_dir() || (to.exists() && !overwrite) {
        return Err(format!("{dest} is already there."));
    }
    let folder = parent(dest);
    std::fs::create_dir_all(&folder).map_err(|e| format!("{folder}: {e}"))?;
    // Made beside it and renamed, so a stopped job never leaves half an archive.
    let part = join(&folder, &format!(".oxipane-{}-{name}", std::process::id()));
    job.current(dest);
    let names: Vec<u8> = items.iter().flat_map(|e| e.name.bytes().chain([0])).collect();
    let mut cmd = std::process::Command::new("bsdtar");
    cmd.current_dir(dir).args(["-a", "-c", "-f", &part, "--null", "-T", "-"]);
    let r = bsdtar(&mut cmd, names, Some(Path::new(&part)), job).and_then(|()| std::fs::rename(&part, to).map_err(|e| format!("{dest}: {e}")));
    if let Err(e) = r {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(format!("Packed {} item(s) into {name}", items.len()))
}

/// Unpacks local archives into a folder, each into its own when `separate`.
pub fn unpack(dir: &str, items: &[Entry], dest: &str, overwrite: bool, separate: bool, job: &Progress) -> Res<String> {
    for e in items {
        let archive = join(dir, &e.name);
        let stem = split_archive(&e.name).map_or(e.name.as_str(), |(s, _)| s);
        let to = if separate { join(dest, stem) } else { dest.to_string() };
        std::fs::create_dir_all(&to).map_err(|e| format!("{to}: {e}"))?;
        job.current(&archive);
        let mut cmd = std::process::Command::new("bsdtar");
        // A passphrase is given so it never waits for one to be typed.
        cmd.args(["--passphrase", "-", if overwrite { "-x" } else { "-xk" }, "-f", &archive, "-C", &to]);
        bsdtar(&mut cmd, vec![], None, job).map_err(|m| format!("{}: {m}", e.name))?;
        job.files.fetch_add(1, Ordering::Relaxed);
    }
    Ok(format!("Unpacked {} archive(s) into {dest}", items.len()))
}

/// Free and total bytes of the disk a local folder is on (None for places
/// without storage, such as process listings).
pub fn disk_space(dir: &str) -> Option<(u64, u64)> {
    let s = rustix::fs::statvfs(dir).ok()?;
    let total = s.f_blocks.saturating_mul(s.f_frsize);
    (total > 0).then(|| (s.f_bavail.saturating_mul(s.f_frsize), total))
}

/// A disk or partition with files on it: the drive list (Alt+F1 / Alt+F2).
#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub dev: String,
    pub name: String,
    /// Where its files are; None until it's opened (mounted).
    pub mount: Option<String>,
    pub size: u64,
    /// USB sticks, card readers and other plug-in disks.
    pub removable: bool,
    pub free: Option<u64>,
}

/// The drives `lsblk -J -l -b` describes: ones with files on them, not swap,
/// encrypted containers or boot partitions.
pub fn parse_drives(json: &str) -> Vec<Drive> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let skip = ["swap", "crypto_LUKS", "LVM2_member", "linux_raid_member", "zfs_member", "squashfs"];
    let num = |x: &serde_json::Value| x.as_u64().or_else(|| x.as_str()?.parse().ok());
    let yes = |x: &serde_json::Value| x.as_bool().or_else(|| x.as_str().map(|s| s == "1")).unwrap_or(false);
    let mut out = vec![];
    for d in v["blockdevices"].as_array().into_iter().flatten() {
        let (Some(dev), Some(fstype)) = (d["path"].as_str(), d["fstype"].as_str()) else { continue };
        if skip.contains(&fstype) || d["type"] == "loop" {
            continue;
        }
        // One disk can show up in several places (btrfs subvolumes): the shortest is its top.
        let mount = d["mountpoints"].as_array().into_iter().flatten().filter_map(|m| m.as_str()).filter(|m| m.starts_with('/')).min_by_key(|m| m.len()).map(String::from);
        if mount.as_deref().is_some_and(|m| m.starts_with("/boot") || m == "/efi") {
            continue;
        }
        let name = match (mount.as_deref(), d["label"].as_str().filter(|l| !l.is_empty())) {
            (Some("/"), _) => "System".to_string(),
            (_, Some(l)) => l.to_string(),
            _ => file_name(dev).to_string(),
        };
        out.push(Drive { dev: dev.into(), name, mount, size: num(&d["size"]).unwrap_or(0), removable: yes(&d["hotplug"]) || yes(&d["rm"]), free: None });
    }
    out
}

/// The drives on this computer, open ones first.
pub fn drives() -> Vec<Drive> {
    let out = std::process::Command::new("lsblk").args(["-J", "-l", "-b", "-o", "PATH,LABEL,SIZE,FSTYPE,MOUNTPOINTS,RM,HOTPLUG,TYPE"]).output();
    let mut v = out.map(|o| parse_drives(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
    for d in &mut v {
        d.free = d.mount.as_deref().and_then(disk_space).map(|(f, _)| f);
    }
    v.sort_by_key(|d| (d.mount.is_none(), d.mount.as_deref() != Some("/"), !d.removable));
    v
}

/// Opens (mounts) a drive the way the desktop does, and says where its files are.
pub fn mount(dev: &str) -> Res<String> {
    let out = std::process::Command::new("udisksctl")
        .args(["mount", "-b", dev])
        .output()
        .map_err(|_| "Opening a drive needs the udisksctl program (the udisks2 package); it isn't installed.".to_string())?;
    // It may have been opened meanwhile, so the answer comes from the drive list either way.
    if let Some(p) = drives().into_iter().find(|d| d.dev == dev).and_then(|d| d.mount) {
        return Ok(p);
    }
    let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if e.is_empty() { format!("{dev} couldn't be opened") } else { e })
}

pub fn human(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{b} B") } else { format!("{v:.1} {}", units[u]) }
}

pub fn mode_string(m: u32) -> String {
    let bits = [(0o400, 'r'), (0o200, 'w'), (0o100, 'x'), (0o40, 'r'), (0o20, 'w'), (0o10, 'x'), (0o4, 'r'), (0o2, 'w'), (0o1, 'x')];
    bits.iter().map(|(b, c)| if m & b != 0 { *c } else { '-' }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_list() {
        let json = r#"{"blockdevices":[
            {"path":"/dev/sda","label":null,"size":500,"fstype":null,"mountpoints":[],"rm":false,"hotplug":true,"type":"disk"},
            {"path":"/dev/sda1","label":"T7","size":"400","fstype":"ext4","mountpoints":["/run/media/u/T7"],"rm":"0","hotplug":"1","type":"part"},
            {"path":"/dev/sdb1","label":"","size":64,"fstype":"vfat","mountpoints":[null],"rm":true,"hotplug":true,"type":"part"},
            {"path":"/dev/zram0","label":null,"size":8,"fstype":"swap","mountpoints":["[SWAP]"],"rm":false,"hotplug":false,"type":"disk"},
            {"path":"/dev/nvme0n1p1","label":"ESP","size":2,"fstype":"vfat","mountpoints":["/boot"],"rm":false,"hotplug":false,"type":"part"},
            {"path":"/dev/nvme0n1p2","label":"root","size":900,"fstype":"btrfs","mountpoints":["/home","/"],"rm":false,"hotplug":false,"type":"part"},
            {"path":"/dev/loop0","label":null,"size":1,"fstype":"ext4","mountpoints":["/snap/x"],"rm":false,"hotplug":false,"type":"loop"}]}"#;
        let d = parse_drives(json);
        let got: Vec<_> = d.iter().map(|d| (d.name.as_str(), d.mount.as_deref(), d.size, d.removable)).collect();
        assert_eq!(got, [("T7", Some("/run/media/u/T7"), 400, true), ("sdb1", None, 64, true), ("System", Some("/"), 900, false)]);
        assert!(parse_drives("not json").is_empty());
    }

    #[test]
    fn pack_and_unpack() {
        assert_eq!(split_archive("a.b.tar.gz"), Some(("a.b", "tar.gz")));
        assert_eq!(split_archive("É.ZIP"), Some(("É", "zip")));
        assert!(split_archive(".zip").is_none() && split_archive("gzip").is_none() && split_archive("a.txt").is_none());
        if std::process::Command::new("bsdtar").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("oxipane-pack-{}", std::process::id()));
        let at = |p: &str| root.join(p).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("in/sub")).unwrap();
        // Names bsdtar would take for options or other archives.
        std::fs::write(at("in/@x"), "one").unwrap();
        std::fs::write(at("in/-C"), "two").unwrap();
        std::fs::write(at("in/sub/é z"), "three").unwrap();
        let items = Fs::Local.list(&at("in")).unwrap();
        let job = Progress::default();
        for x in PACK_FORMATS {
            let file = at(&format!("out/a.{x}"));
            pack(&at("in"), &items, &file, false, &job).unwrap();
            assert!(pack(&at("in"), &items, &file, false, &job).is_err(), "never replaced unasked");
            let arc = Entry { name: format!("a.{x}"), ..items[0].clone() };
            let to = at(&format!("un-{x}"));
            unpack(&at("out"), &[arc.clone()], &to, false, true, &job).unwrap();
            let read = |p: &str| std::fs::read_to_string(format!("{to}/a/{p}")).unwrap();
            assert_eq!((read("@x"), read("-C"), read("sub/é z")), ("one".into(), "two".into(), "three".into()));
            std::fs::write(format!("{to}/a/@x"), "mine").unwrap();
            unpack(&at("out"), &[arc.clone()], &to, false, true, &job).unwrap();
            assert_eq!(read("@x"), "mine");
            unpack(&at("out"), &[arc], &to, true, true, &job).unwrap();
            assert_eq!(read("@x"), "one");
        }
        assert!(pack(&at("in"), &items, &at("out/a.txt"), false, &job).is_err());
        job.cancel.store(true, Ordering::Relaxed);
        assert!(pack(&at("in"), &items, &at("out/b.zip"), false, &job).is_err());
        assert_eq!(std::fs::read_dir(at("out")).unwrap().count(), PACK_FORMATS.len(), "nothing half-made stays");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn connections_paths_and_local_copy() {
        let list = parse_connections("# x\nname=Work\nhost=example.com\nusername=bob\ncredential_ref=Work/ssh\n\nname=Box\nprotocol=FTP\nhost=10.0.0.2\nport=2121\n\nname=Nas\nprotocol=smb\nhost=nas\nshare=media\n\nprotocol=ftps\nhost=f\n");
        assert_eq!(list.len(), 4);
        assert_eq!((list[2].port(), list[2].url().as_str()), (445, "smb://nas/media"));
        assert!(list[3].is_ftp() && list[3].port() == 21 && list[3].url().starts_with("ftps://"));
        assert_eq!((list[0].protocol.as_str(), list[0].port(), list[0].credential_ref.as_str()), ("sftp", 22, "Work/ssh"));
        assert!(list[1].is_ftp() && list[1].port() == 2121);
        assert_eq!(parse_connections(&format_connections(&list)), list);
        assert!(!format_connections(&[ConnConfig { host: "h".into(), password: "secret".into(), ..Default::default() }]).contains("secret"));
        assert_eq!((parent("/a/b"), parent("/a"), join("/", "x"), file_name("/a/b/")), ("/a".into(), "/".into(), "/x".into(), "b"));
        assert!(glob_contains("*.rs", "main.rs") && !glob_contains("*.rs", "main.rsx") && glob_contains("ain", "main.rs"));
        assert_eq!(b64(b"hello"), "aGVsbG8");

        let root = std::env::temp_dir().join(format!("oxipane-test-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("sub/f.txt"), "hi").unwrap();
        std::fs::write(a.join("g.txt"), "old").unwrap();
        std::fs::write(b.join("g.txt"), "keep").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let items = Fs::Local.list(&s(&a)).unwrap();
        let job = Progress::default();
        let msg = transfer(Op::Copy, &Fs::Local, &s(&a), &items, &Fs::Local, &s(&b), false, &job).unwrap();
        assert!(msg.contains("skipped"), "{msg}");
        assert_eq!(std::fs::read_to_string(b.join("sub/f.txt")).unwrap(), "hi");
        assert_eq!(std::fs::read_to_string(b.join("g.txt")).unwrap(), "keep");
        assert!(transfer(Op::Copy, &Fs::Local, &s(&root), &[Entry { name: "a".into(), ..Entry::up() }], &Fs::Local, &s(&a.join("sub")), false, &Progress::default()).is_err());
        let job = Progress::default();
        transfer(Op::Move, &Fs::Local, &s(&a), &[Entry { name: "g.txt".into(), is_dir: false, ..Entry::up() }], &Fs::Local, &s(&b.join("renamed.txt")), false, &job).unwrap();
        assert!(!a.join("g.txt").exists() && b.join("renamed.txt").exists());
        std::fs::write(b.join("sub/g.bin"), [0u8; 10]).unwrap();
        assert_eq!(dir_size(&Fs::Local, &s(&b.join("sub")), 0).unwrap(), 12);
        // Cancel stops a copy in the middle of a file (it used to spin forever).
        let job = Progress::default();
        job.cancel.store(true, Ordering::Relaxed);
        let mut sink = Counted { inner: Vec::new(), job: &job };
        assert!(Fs::Local.read_into(&s(&b.join("sub/f.txt")), &mut sink).is_err());
        Fs::Local.delete(&s(&b), true, &Progress::default()).unwrap();
        assert!(!b.exists());
        std::fs::remove_dir_all(root).ok();
    }
}
