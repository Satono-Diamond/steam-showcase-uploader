use crate::browser::{find_browser, launch_isolated_browser, ManagedBrowser};
use crate::cdp::{close_tab, create_tab, list_targets, CdpSession};
use crate::image_patch::{blank_showcase_title, prepare_for_showcase, PreparedImage};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::time::{sleep, Duration};

const BRIDGE_JS: &str = include_str!("../assets/bridge.js");
const STEAM_CHAT_URL: &str = "https://steamcommunity.com/chat/";
const STEAM_ARTWORK_UPLOAD_URL: &str = "https://steamcommunity.com/sharedfiles/edititem/767/3/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShowcaseMode {
    Artwork,
    Screenshot,
    Workshop,
}

impl ShowcaseMode {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "screenshot" => ShowcaseMode::Screenshot,
            "workshop" => ShowcaseMode::Workshop,
            _ => ShowcaseMode::Artwork,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ShowcaseMode::Artwork => "艺术作品展柜",
            ShowcaseMode::Screenshot => "截图展柜",
            ShowcaseMode::Workshop => "创意工坊展柜",
        }
    }
}

pub struct SteamUploader {
    browser_override: Option<PathBuf>,
    data_dir: PathBuf,
    browser: Option<ManagedBrowser>,
}

impl SteamUploader {
    pub fn new(browser_override: Option<PathBuf>, data_dir: PathBuf) -> Self {
        Self {
            browser_override,
            data_dir,
            browser: None,
        }
    }

    pub async fn debug_port(&mut self) -> Option<u16> {
        if let Some(b) = self.browser.as_ref() {
            if b.is_alive().await {
                return Some(b.debug_port);
            }
        }
        self.browser = None;
        crate::browser::try_reuse_saved_port(&self.data_dir).await
    }

    /// Ensure an isolated browser is running and navigated to steamcommunity.com/chat/.
    pub async fn ensure_login_browser(&mut self) -> Result<u16> {
        if let Some(port) = self.debug_port().await {
            return Ok(port);
        }
        let exe = find_browser(self.browser_override.as_deref())?;
        let managed = launch_isolated_browser(&exe, &self.data_dir, STEAM_CHAT_URL).await?;
        let port = managed.debug_port;
        self.browser = Some(managed);
        Ok(port)
    }

    /// Check whether the Steam chat page is connected and return the user's SteamID64 if logged in.
    pub async fn check_steam_session(&mut self) -> Result<Option<String>> {
        let port = match self.debug_port().await {
            Some(p) => p,
            None => return Ok(None),
        };
        let mut session = match self.connect_chat_tab(port).await {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let _ = session.eval_string(BRIDGE_JS, false, 10).await?;
        let raw = session
            .eval_string("window.__ssuBridge.ready()", false, 10)
            .await?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        if parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let sid = parsed
                .get("steamid")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            return Ok(sid);
        }
        Ok(None)
    }

    async fn connect_chat_tab(&self, port: u16) -> Result<CdpSession> {
        let targets = list_targets(port).await?;
        if let Some(t) = targets
            .iter()
            .find(|t| t.target_type == "page" && t.url.contains("steamcommunity.com/chat"))
        {
            if let Some(ws) = &t.ws_url {
                return CdpSession::connect(ws).await;
            }
        }
        // Fallback: open a chat tab if not already open
        let tab = create_tab(port, STEAM_CHAT_URL).await?;
        let ws = tab
            .ws_url
            .ok_or_else(|| anyhow!("new chat tab missing webSocketDebuggerUrl"))?;
        let mut session = CdpSession::connect(&ws).await?;
        sleep(Duration::from_secs(2)).await;
        session.navigate(STEAM_CHAT_URL).await?;
        Ok(session)
    }

    /// Upload a single image according to the selected showcase mode.
    pub async fn upload_image(
        &mut self,
        file_name: &str,
        raw_bytes: &[u8],
        mode: ShowcaseMode,
    ) -> Result<String> {
        let port = self.ensure_login_browser().await?;
        let prepared = prepare_for_showcase(raw_bytes, true);

        match mode {
            ShowcaseMode::Artwork => {
                self.upload_via_artwork_form(port, file_name, &prepared)
                    .await
            }
            ShowcaseMode::Screenshot => {
                self.upload_via_cm_bridge(port, &prepared, 760, 760, 0, 5, true)
                    .await
            }
            ShowcaseMode::Workshop => {
                self.upload_via_cm_bridge(port, &prepared, 480, 480, 1, 0, false)
                    .await
            }
        }
    }

    /// Artwork showcase path: opens official Steam artwork upload form in a temporary tab,
    /// injects patched temporary file, sets 1000x1 dimensions & blank title, checks terms, and submits.
    async fn upload_via_artwork_form(
        &self,
        port: u16,
        original_name: &str,
        prepared: &PreparedImage,
    ) -> Result<String> {
        // Write patched bytes to a temporary file inside data/tmp (original user file is untouched)
        let tmp_dir = self.data_dir.join("tmp");
        std::fs::create_dir_all(&tmp_dir)?;
        let safe_stem = Path::new(original_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("showcase");
        let tmp_file = tmp_dir.join(format!(
            "{}_{}.{}",
            safe_stem,
            uuid::Uuid::new_v4().simple(),
            prepared.format.as_ext()
        ));
        std::fs::write(&tmp_file, &prepared.bytes)?;

        let tab = create_tab(port, STEAM_ARTWORK_UPLOAD_URL).await?;
        let tab_id = tab.id.clone();
        let ws = tab
            .ws_url
            .ok_or_else(|| anyhow!("upload tab missing webSocketDebuggerUrl"))?;

        let result = async {
            let mut session = CdpSession::connect(&ws).await?;
            session.navigate(STEAM_ARTWORK_UPLOAD_URL).await?;

            // Wait until the file input appears
            let mut ready = false;
            for _ in 0..40 {
                let state = session
                    .eval_string(
                        "(function(){return !!(document.querySelector('#file_1')||document.querySelector('#file')) ? 'ready' : location.href;})()",
                        false,
                        10,
                    )
                    .await
                    .unwrap_or_default();
                if state == "ready" {
                    ready = true;
                    break;
                }
                if state.contains("/login") {
                    return Err(anyhow!("Steam 网页未登录，请先在弹出的浏览器窗口中登录 Steam"));
                }
                sleep(Duration::from_millis(500)).await;
            }
            if !ready {
                return Err(anyhow!("等待 Steam 艺术作品上传页超时，请确认加速器已加速 Steam"));
            }

            // Choose file input
            if session.set_file_input("#file_1", &tmp_file).await.is_err() {
                session.set_file_input("#file", &tmp_file).await?;
            }

            // Wait briefly for preview / form state
            sleep(Duration::from_secs(2)).await;

            // Inject 1000x1 long-image parameters, blank title, and check #agree_terms
            let inject_js = r#"
                (function() {
                    try { window.v_trim = function(s) { return s; }; } catch(e) {}
                    var w = document.querySelector('[name=image_width]');
                    var h = document.querySelector('[name=image_height]');
                    if (w) { w.value = '1000'; w.removeAttribute('id'); w.dispatchEvent(new Event('input', {bubbles:true})); }
                    if (h) { h.value = '1'; h.removeAttribute('id'); h.dispatchEvent(new Event('input', {bubbles:true})); }
                    var blank = ' \n' + '\t'.repeat(126);
                    var t = document.querySelector('#title');
                    if (t) { t.value = blank; }
                    var a = document.querySelector('#agree_terms');
                    if (a && !a.checked) { a.checked = true; a.dispatchEvent(new Event('change', {bubbles:true})); }
                    var form = document.querySelector('#SubmitItemForm') || document.querySelector('form');
                    if (form) { form.submit(); return 'submitted'; }
                    return 'no-form';
                })()
            "#;

            let submit_state = session.eval_string(inject_js, false, 15).await?;
            if submit_state != "submitted" {
                return Err(anyhow!("未找到 Steam 提交表单 ({})", submit_state));
            }

            // Wait for redirect to sharedfiles/filedetails/?id=...
            for _ in 0..90 {
                sleep(Duration::from_secs(1)).await;
                let href = session
                    .eval_string("location.href", false, 10)
                    .await
                    .unwrap_or_default();
                if href.contains("sharedfiles/filedetails/?id=") {
                    return Ok(href);
                }
                let err_text = session
                    .eval_string(
                        "(function(){var e=document.querySelector('.error,#error_display,.error_ctn,.formError');return e?(e.innerText||'').trim():'';})()",
                        false,
                        5,
                    )
                    .await
                    .unwrap_or_default();
                if !err_text.is_empty() {
                    return Err(anyhow!("Steam 页面返回错误: {}", err_text));
                }
            }

            Err(anyhow!("提交后等待 Steam 作品页跳转超时"))
        }
        .await;

        let _ = std::fs::remove_file(&tmp_file);
        close_tab(port, &tab_id).await;
        result
    }

    /// Screenshot / Workshop showcase path: reuses the authenticated Steam CM WebSocket inside
    /// steamcommunity.com/chat/ via bridge.js to upload directly to Steam Cloud and publish.
    #[allow(clippy::too_many_arguments)]
    async fn upload_via_cm_bridge(
        &self,
        port: u16,
        prepared: &PreparedImage,
        cloud_app_id: u32,
        consumer_app_id: u32,
        workshop_file: u32,
        file_type: u32,
        force_long_dims: bool,
    ) -> Result<String> {
        let mut session = self.connect_chat_tab(port).await?;
        session.eval_string(BRIDGE_JS, false, 10).await?;

        // Confirm CM WebSocket is connected
        let ready_raw = session
            .eval_string("window.__ssuBridge.ready()", false, 10)
            .await?;
        let ready_json: serde_json::Value = serde_json::from_str(&ready_raw)?;
        if ready_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!(
                "Steam 聊天会话尚未就绪（请先在浏览器窗口完成 Steam 登录）: {}",
                ready_raw
            ));
        }

        // 1. Cloud.BeginHTTPUpload#1
        let begin_expr = format!(
            "window.__ssuBridge.beginUpload({}, {:?}, {:?}, {})",
            prepared.bytes.len(),
            prepared.sha1_hex,
            prepared.format.as_ext(),
            cloud_app_id
        );
        let begin_raw = session.eval_string(&begin_expr, true, 50).await?;
        let begin_json: serde_json::Value = serde_json::from_str(&begin_raw)?;
        if begin_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!("BeginHTTPUpload 失败: {}", begin_raw));
        }

        let filename = begin_json
            .get("filename")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing filename"))?
            .to_string();
        let upload_url = begin_json
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing upload url"))?
            .to_string();

        // 2. HTTP PUT to Steam Cloud storage endpoint
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;
        let mut req = http.put(&upload_url).body(prepared.bytes.clone());
        if let Some(headers) = begin_json.get("headers").and_then(|v| v.as_array()) {
            for pair in headers {
                if let (Some(k), Some(v)) = (
                    pair.get(0).and_then(|x| x.as_str()),
                    pair.get(1).and_then(|x| x.as_str()),
                ) {
                    req = req.header(k, v);
                }
            }
        }
        let put_resp = req
            .send()
            .await
            .context("HTTP PUT to Steam Cloud failed")?;
        if !put_resp.status().is_success() {
            return Err(anyhow!(
                "Steam Cloud 上传失败，HTTP 状态码: {}",
                put_resp.status()
            ));
        }

        // 3. Cloud.CommitHTTPUpload#1
        let commit_expr = format!(
            "window.__ssuBridge.commitUpload({}, {:?}, {:?})",
            cloud_app_id, prepared.sha1_hex, filename
        );
        let commit_raw = session.eval_string(&commit_expr, true, 50).await?;
        let commit_json: serde_json::Value = serde_json::from_str(&commit_raw)?;
        if commit_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!("CommitHTTPUpload 失败: {}", commit_raw));
        }

        // 4. Publish file (EMsg 7311)
        let title = blank_showcase_title();
        let publish_expr = format!(
            "window.__ssuBridge.publishFile({}, {:?}, {}, {:?}, {}, {})",
            cloud_app_id, filename, consumer_app_id, title, workshop_file, file_type
        );
        let publish_raw = session.eval_string(&publish_expr, true, 50).await?;
        let publish_json: serde_json::Value = serde_json::from_str(&publish_raw)?;
        if publish_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!("发布展柜作品失败: {}", publish_raw));
        }

        let item_id = publish_json
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing published file id"))?
            .to_string();

        // 5. Optionally set 1000x1 dimensions for screenshot showcase
        if force_long_dims {
            let dims_expr = format!(
                "window.__ssuBridge.updateDimensions({}, {:?}, 1000, 1)",
                consumer_app_id, item_id
            );
            let _ = session.eval_string(&dims_expr, true, 25).await;
        }

        Ok(format!(
            "https://steamcommunity.com/sharedfiles/filedetails/?id={}",
            item_id
        ))
    }
}
