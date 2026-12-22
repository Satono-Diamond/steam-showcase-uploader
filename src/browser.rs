use anyhow::{anyhow, Context, Result};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use tokio::time::{sleep, Duration};

pub struct ManagedBrowser {
    pub debug_port: u16,
    child: Option<Child>,
}

impl ManagedBrowser {
    pub async fn is_alive(&self) -> bool {
        is_cdp_alive(self.debug_port).await
    }

    pub fn shutdown(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Check whether a local CDP debugging port is responding to `/json/version`.
pub async fn is_cdp_alive(port: u16) -> bool {
    let url = format!("http://127.0.0.1:{}/json/version", port);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(800))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    matches!(client.get(&url).send().await, Ok(r) if r.status().is_success())
}

/// Read a previously saved CDP port if it is still alive.
pub async fn try_reuse_saved_port(data_dir: &Path) -> Option<u16> {
    // 1. Check our saved cdp-port.txt
    let port_file = data_dir.join("cdp-port.txt");
    if let Ok(text) = std::fs::read_to_string(&port_file) {
        if let Ok(port) = text.trim().parse::<u16>() {
            if is_cdp_alive(port).await {
                return Some(port);
            }
        }
    }
    // 2. Check Chromium's DevToolsActivePort inside browser-profile
    let active_file = data_dir.join("browser-profile").join("DevToolsActivePort");
    if let Ok(text) = std::fs::read_to_string(&active_file) {
        if let Some(first_line) = text.lines().next() {
            if let Ok(port) = first_line.trim().parse::<u16>() {
                if is_cdp_alive(port).await {
                    return Some(port);
                }
            }
        }
    }
    None
}

fn save_port(data_dir: &Path, port: u16) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("cdp-port.txt"), port.to_string());
}

/// Find an available local ephemeral TCP port on 127.0.0.1.
pub fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("failed to bind ephemeral port")?;
    Ok(listener.local_addr()?.port())
}

/// Locate a Chromium-based browser (Edge / Chrome / Brave) on the system.
pub fn find_browser(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(anyhow!(
            "specified browser path does not exist: {}",
            p.display()
        ));
    }

    if let Some(custom) = read_browser_txt() {
        if custom.is_file() {
            return Ok(custom);
        }
    }

    for candidate in candidate_paths() {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    #[cfg(windows)]
    if let Some(reg_path) = find_windows_registry_browser() {
        if reg_path.is_file() {
            return Ok(reg_path);
        }
    }

    Err(anyhow!(
        "未找到 Chrome 或 Edge 浏览器。请通过 --browser 参数指定路径，或在 data/browser.txt 中写入浏览器 exe 路径。"
    ))
}

fn read_browser_txt() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("data/browser.txt"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("data").join("browser.txt")))
            .unwrap_or_default(),
    ];
    for file in candidates {
        if let Ok(content) = std::fs::read_to_string(&file) {
            let trimmed = content.trim().trim_matches('"');
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn candidate_paths() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut list = vec![
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            list.push(base.join(r"Google\Chrome\Application\chrome.exe"));
            list.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
        }
        list
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/google-chrome-stable"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
            PathBuf::from("/usr/bin/microsoft-edge"),
        ]
    }
}

#[cfg(windows)]
fn find_windows_registry_browser() -> Option<PathBuf> {
    use winreg::enums::*;
    use winreg::RegKey;

    let keys = [
        (
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe",
        ),
        (
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe",
        ),
    ];
    for (root, subkey) in keys {
        if let Ok(key) = RegKey::predef(root).open_subkey(subkey) {
            if let Ok(val) = key.get_value::<String, _>("") {
                let p = PathBuf::from(val.trim().trim_matches('"'));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Launch an isolated browser instance with a dedicated user-data-dir and local CDP debugging port.
/// If a previous isolated browser is still alive on a saved port, reuse it directly.
pub async fn launch_isolated_browser(
    executable: &Path,
    data_dir: &Path,
    initial_url: &str,
) -> Result<ManagedBrowser> {
    if let Some(existing_port) = try_reuse_saved_port(data_dir).await {
        return Ok(ManagedBrowser {
            debug_port: existing_port,
            child: None,
        });
    }

    let profile_dir = data_dir.join("browser-profile");
    std::fs::create_dir_all(&profile_dir).with_context(|| {
        format!(
            "failed to create browser profile dir {}",
            profile_dir.display()
        )
    })?;

    let port = pick_free_port()?;
    let child = Command::new(executable)
        .arg(format!("--remote-debugging-port={}", port))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-session-crashed-bubble")
        .arg("--hide-crash-restore-bubble")
        .arg("--disable-background-mode")
        .arg("--edge-skip-compat-layer-relaunch")
        .arg("--disable-features=Translate,MediaRouter")
        .arg("--window-size=1180,820")
        .arg(initial_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn browser {}", executable.display()))?;

    let mut managed = ManagedBrowser {
        debug_port: port,
        child: Some(child),
    };

    // Wait for CDP HTTP endpoint to come up.
    // Note: Do NOT fail early if the initial child exits — Edge/Chrome on Windows often
    // re-execs a new browser process or delegates to an existing instance sharing user-data-dir.
    for _ in 0..48 {
        if is_cdp_alive(port).await {
            save_port(data_dir, port);
            return Ok(managed);
        }
        // Also check if Chromium wrote a different active port (existing profile instance)
        if let Some(reused) = try_reuse_saved_port(data_dir).await {
            managed.debug_port = reused;
            save_port(data_dir, reused);
            return Ok(managed);
        }
        sleep(Duration::from_millis(250)).await;
    }

    managed.shutdown();
    Err(anyhow!(
        "等待浏览器 CDP 调试端口超时 (port {})。如果已有本工具打开的旧浏览器窗口，请先将其关闭后重试。",
        port
    ))
}
