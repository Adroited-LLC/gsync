use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub remote: String,
    pub mount_point: String,
    pub cache_max_size: String,
    pub bwlimit: String,
    pub auto_mount: bool,
    pub offline_paths: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        Settings {
            remote: String::new(),
            mount_point: format!("{home}/GoogleDrive"),
            cache_max_size: "10G".into(),
            bwlimit: String::new(),
            auto_mount: true,
            offline_paths: Vec::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".config").join("gsync")
}

pub fn load_settings() -> Settings {
    let path = config_dir().join("settings.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_settings(s: &Settings) -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("settings.json"), json).map_err(|e| e.to_string())
}

struct RcEndpoint {
    port: u16,
    user: String,
    pass: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PinStatus {
    pub running: bool,
    pub current: Option<String>,
    pub files: u64,
    pub bytes: u64,
    pub last_completed: Option<u64>, // unix seconds
}

struct Inner {
    child: Mutex<Option<Child>>,
    rc: Mutex<Option<RcEndpoint>>,
    mount_point: Mutex<Option<String>>,
    pin_status: Mutex<PinStatus>,
    // Bumped on every mount; the pinner thread exits when it no longer matches.
    session: AtomicU64,
    // Bumped when offline_paths change; the pinner re-runs promptly.
    pin_generation: AtomicU64,
}

pub struct MountManager {
    inner: Arc<Inner>,
}

impl MountManager {
    pub fn new() -> Self {
        MountManager {
            inner: Arc::new(Inner {
                child: Mutex::new(None),
                rc: Mutex::new(None),
                mount_point: Mutex::new(None),
                pin_status: Mutex::new(PinStatus::default()),
                session: AtomicU64::new(0),
                pin_generation: AtomicU64::new(0),
            }),
        }
    }

    pub fn is_mounted(&self) -> bool {
        self.inner.is_mounted()
    }

    pub fn mount_point(&self) -> Option<String> {
        self.inner.mount_point.lock().unwrap().clone()
    }

    pub fn pin_status(&self) -> PinStatus {
        self.inner.pin_status.lock().unwrap().clone()
    }

    pub fn nudge_pinner(&self) {
        self.inner.pin_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn mount(&self, settings: &Settings) -> Result<(), String> {
        if self.is_mounted() {
            return Ok(());
        }
        if settings.remote.is_empty() {
            return Err("No remote selected".into());
        }
        std::fs::create_dir_all(&settings.mount_point)
            .map_err(|e| format!("Cannot create mount point: {e}"))?;

        // If a previous rclone died and left a stale FUSE mount, clear it.
        let _ = Command::new("fusermount3")
            .args(["-uz", &settings.mount_point])
            .stderr(Stdio::null())
            .status();

        let port = free_port()?;
        let pass: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(24)
            .map(char::from)
            .collect();

        let log_file = config_dir().join("mount.log");
        std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;

        let mut cmd = Command::new("rclone");
        cmd.arg("mount")
            .arg(&settings.remote)
            .arg(&settings.mount_point)
            .args([
                "--vfs-cache-mode",
                "full",
                "--vfs-cache-max-size",
                &settings.cache_max_size,
                "--vfs-cache-max-age",
                "720h",
                "--dir-cache-time",
                "1000h",
                "--poll-interval",
                "15s",
                "--rc",
                "--rc-addr",
            ])
            .arg(format!("127.0.0.1:{port}"))
            .args(["--rc-user", "gsync", "--rc-pass", &pass])
            .args(["--log-level", "INFO", "--log-file"])
            .arg(&log_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !settings.bwlimit.is_empty() {
            cmd.args(["--bwlimit", &settings.bwlimit]);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start rclone: {e}"))?;

        // Wait for the rc server to come up (also proves the mount didn't
        // die immediately, e.g. bad remote or busy mount point).
        let rc = RcEndpoint {
            port,
            user: "gsync".into(),
            pass,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                let tail = read_log_tail(&log_file);
                return Err(format!("rclone exited ({status}). {tail}"));
            }
            if rc_call(&rc, "core/pid", serde_json::json!({})).is_ok() {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                return Err("rclone did not become ready within 15s".into());
            }
            std::thread::sleep(Duration::from_millis(300));
        }

        *self.inner.child.lock().unwrap() = Some(child);
        *self.inner.rc.lock().unwrap() = Some(rc);
        *self.inner.mount_point.lock().unwrap() = Some(settings.mount_point.clone());
        let session = self.inner.session.fetch_add(1, Ordering::SeqCst) + 1;

        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || pinner_loop(inner, session));
        Ok(())
    }

    pub fn unmount(&self) -> Result<(), String> {
        // Invalidate the session so the pinner thread stops.
        self.inner.session.fetch_add(1, Ordering::SeqCst);
        let mount_point = self.inner.mount_point.lock().unwrap().clone();
        {
            let rc = self.inner.rc.lock().unwrap();
            if let Some(rc) = rc.as_ref() {
                let _ = rc_call(rc, "core/quit", serde_json::json!({}));
            }
        }
        let mut child_guard = self.inner.child.lock().unwrap();
        if let Some(mut child) = child_guard.take() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    _ if Instant::now() > deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    _ => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        }
        *self.inner.rc.lock().unwrap() = None;
        *self.inner.pin_status.lock().unwrap() = PinStatus::default();
        if let Some(mp) = mount_point {
            let _ = Command::new("fusermount3")
                .args(["-uz", &mp])
                .stderr(Stdio::null())
                .status();
        }
        Ok(())
    }

    pub fn rc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
        let rc = self.inner.rc.lock().unwrap();
        match rc.as_ref() {
            Some(rc) => rc_call(rc, method, params),
            None => Err("Not mounted".into()),
        }
    }
}

impl Inner {
    fn is_mounted(&self) -> bool {
        let mut child_guard = self.child.lock().unwrap();
        match child_guard.as_mut() {
            None => false,
            Some(child) => match child.try_wait() {
                Ok(Some(_)) => {
                    // process exited on its own; clean up state
                    *child_guard = None;
                    *self.rc.lock().unwrap() = None;
                    false
                }
                _ => true,
            },
        }
    }

    fn session_alive(&self, session: u64) -> bool {
        self.session.load(Ordering::SeqCst) == session && self.is_mounted()
    }
}

/// Background loop that keeps the user's "available offline" folders warm in
/// the VFS cache: refreshes their listings, then reads every file through the
/// mount so rclone caches the content locally.
fn pinner_loop(inner: Arc<Inner>, session: u64) {
    const INTERVAL: Duration = Duration::from_secs(15 * 60);
    loop {
        if !inner.session_alive(session) {
            return;
        }
        let gen_at_start = inner.pin_generation.load(Ordering::SeqCst);
        pin_pass(&inner, session);

        // Sleep until the next interval, waking early if the offline set
        // changed or the mount went away.
        let deadline = Instant::now() + INTERVAL;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(1));
            if !inner.session_alive(session) {
                return;
            }
            if inner.pin_generation.load(Ordering::SeqCst) != gen_at_start {
                break;
            }
        }
    }
}

fn pin_pass(inner: &Arc<Inner>, session: u64) {
    let settings = load_settings();
    if settings.offline_paths.is_empty() {
        return;
    }
    let mount_point = match inner.mount_point.lock().unwrap().clone() {
        Some(mp) => mp,
        None => return,
    };
    {
        let mut st = inner.pin_status.lock().unwrap();
        st.running = true;
        st.files = 0;
        st.bytes = 0;
    }
    for rel in &settings.offline_paths {
        if !inner.session_alive(session) {
            break;
        }
        // Refresh the directory tree metadata first so the walk sees
        // everything currently on Drive.
        {
            let rc = inner.rc.lock().unwrap();
            if let Some(rc) = rc.as_ref() {
                let _ = rc_call(
                    rc,
                    "vfs/refresh",
                    serde_json::json!({ "dir": rel, "recursive": "true" }),
                );
            }
        }
        let root = Path::new(&mount_point).join(rel.trim_start_matches('/'));
        warm_dir(inner, session, &root);
    }
    let mut st = inner.pin_status.lock().unwrap();
    st.running = false;
    st.current = None;
    st.last_completed = Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
}

fn warm_dir(inner: &Arc<Inner>, session: u64, dir: &Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if !inner.session_alive(session) {
            return;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            warm_dir(inner, session, &path);
        } else if ft.is_file() {
            {
                let mut st = inner.pin_status.lock().unwrap();
                st.current = Some(path.display().to_string());
            }
            // Reading through the FUSE mount pulls the file into rclone's
            // VFS cache, which is what makes it available offline.
            if let Ok(mut f) = std::fs::File::open(&path) {
                let mut buf = vec![0u8; 1 << 20];
                let mut total: u64 = 0;
                while let Ok(n) = f.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    total += n as u64;
                    if !inner.session_alive(session) {
                        return;
                    }
                }
                let mut st = inner.pin_status.lock().unwrap();
                st.files += 1;
                st.bytes += total;
            }
        }
    }
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

fn rc_call(rc: &RcEndpoint, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let url = format!("http://127.0.0.1:{}/{}", rc.port, method);
    let auth = format!(
        "Basic {}",
        base64_encode(format!("{}:{}", rc.user, rc.pass).as_bytes())
    );
    let resp = ureq::post(&url)
        .set("Authorization", &auth)
        .timeout(Duration::from_secs(30))
        .send_json(params)
        .map_err(|e| e.to_string())?;
    resp.into_json().map_err(|e| e.to_string())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

fn read_log_tail(path: &PathBuf) -> String {
    let mut s = String::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        let _ = f.read_to_string(&mut s);
    }
    s.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuthStatus {
    pub running: bool,
    pub url: Option<String>,
    pub done: bool,
    pub error: Option<String>,
    pub remote: Option<String>,
}

#[derive(Default)]
struct AuthInner {
    child: Mutex<Option<Child>>,
    status: Mutex<AuthStatus>,
}

#[derive(Default)]
pub struct AuthManager {
    inner: Arc<AuthInner>,
}

impl AuthManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> AuthStatus {
        self.inner.status.lock().unwrap().clone()
    }

    pub fn cancel(&self) {
        if let Some(mut child) = self.inner.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let mut st = self.inner.status.lock().unwrap();
        if st.running {
            *st = AuthStatus::default();
        }
    }

    /// Start `rclone config create <name> drive`, which opens the user's
    /// browser for Google sign-in and blocks until authorization finishes.
    pub fn start(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Account name may only contain letters, numbers, - and _".into());
        }
        if list_remotes()?.contains(&format!("{name}:")) {
            return Err(format!("An account named \"{name}\" already exists"));
        }
        {
            let st = self.inner.status.lock().unwrap();
            if st.running {
                return Err("A sign-in is already in progress".into());
            }
        }

        let mut child = Command::new("rclone")
            .args(["config", "create", name, "drive"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to start rclone: {e}"))?;
        let stderr = child.stderr.take().ok_or("Failed to capture rclone output")?;

        *self.inner.status.lock().unwrap() = AuthStatus {
            running: true,
            remote: Some(format!("{name}:")),
            ..Default::default()
        };
        *self.inner.child.lock().unwrap() = Some(child);

        let inner = Arc::clone(&self.inner);
        let name = name.to_string();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut tail: Vec<String> = Vec::new();
            for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(pos) = line.find("http://127.0.0.1:") {
                    let url = line[pos..]
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(['"', '\'', ')', '.'])
                        .to_string();
                    // rclone also logs its bare webserver root; only the
                    // /auth URL is the sign-in link.
                    if url.contains("/auth") {
                        inner.status.lock().unwrap().url = Some(url);
                    }
                }
                tail.push(line);
                if tail.len() > 10 {
                    tail.remove(0);
                }
            }
            // stderr closed → process is exiting
            let exit_ok = inner
                .child
                .lock()
                .unwrap()
                .take()
                .and_then(|mut c| c.wait().ok())
                .map(|s| s.success())
                .unwrap_or(false);
            let created = list_remotes()
                .map(|r| r.contains(&format!("{name}:")))
                .unwrap_or(false);
            let mut st = inner.status.lock().unwrap();
            if st.remote.as_deref() != Some(format!("{name}:").as_str()) {
                // This session was cancelled (and possibly replaced by a new
                // one); don't clobber the current status.
                return;
            }
            st.running = false;
            st.url = None;
            if exit_ok && created {
                st.done = true;
            } else {
                st.error = Some(if tail.is_empty() {
                    "Sign-in was cancelled or failed".into()
                } else {
                    tail.join(" | ")
                });
            }
        });
        Ok(())
    }
}

pub fn list_remotes() -> Result<Vec<String>, String> {
    let out = Command::new("rclone")
        .arg("listremotes")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

#[derive(Debug, Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
}

pub fn list_dirs(remote: &str, path: &str) -> Result<Vec<DirEntry>, String> {
    let target = format!("{remote}{path}");
    let out = Command::new("rclone")
        .args(["lsjson", "--dirs-only", &target])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    let items: Vec<serde_json::Value> =
        serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{}/", path.trim_end_matches('/'))
    };
    let mut dirs: Vec<DirEntry> = items
        .iter()
        .filter_map(|i| {
            let name = i.get("Name")?.as_str()?.to_string();
            Some(DirEntry {
                path: format!("{prefix}{name}"),
                name,
            })
        })
        .collect();
    dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(dirs)
}

/// Remove an account from this computer: revoke the OAuth token, delete the
/// rclone remote, and drop its local VFS cache. Cloud files are untouched.
pub fn delete_remote(remote: &str) -> Result<(), String> {
    let name = remote.trim_end_matches(':');
    if name.is_empty() {
        return Err("No account given".into());
    }
    // Best effort: ask Google to revoke the token so the grant disappears
    // from the user's account permissions page.
    let _ = Command::new("rclone")
        .args(["config", "disconnect", &format!("{name}:")])
        .output();
    let out = Command::new("rclone")
        .args(["config", "delete", name])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    // Drop cached file content for this remote.
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    for sub in ["vfs", "vfsMeta"] {
        let _ = std::fs::remove_dir_all(
            PathBuf::from(&home)
                .join(".cache/rclone")
                .join(sub)
                .join(name),
        );
    }
    Ok(())
}

pub fn about(remote: &str) -> Result<serde_json::Value, String> {
    let out = Command::new("rclone")
        .args(["about", remote, "--json"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}
