use crate::browser::{find_browser, launch_isolated_browser, ManagedBrowser};
use crate::cdp::{close_tab, create_tab, list_targets, CdpSession};
use crate::image_patch::{blank_showcase_title, prepare_for_showcase, PreparedImage};
use anyhow::{anyhow, Result};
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
                self.upload_via_cm_bridge(port, &prepared, 767, 480, 0, 5, true)
                    .await
            }
            ShowcaseMode::Workshop => {
                self.upload_via_cm_bridge(port, &prepared, 767, 480, 1, 0, true)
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

        // 2. HTTP PUT to Steam Cloud storage endpoint (use HTTP/1.1 + system proxy + retry)
        let mut client_builder = reqwest::Client::builder()
            .http1_only()
            .timeout(Duration::from_secs(120));
        if let Some(proxy_url) = detect_system_proxy() {
            if let Ok(proxy) = reqwest::Proxy::all(&proxy_url) {
                client_builder = client_builder.proxy(proxy);
            }
        }
        let http = client_builder.build()?;

        let mut last_err: Option<anyhow::Error> = None;
        let mut put_ok = false;
        for attempt in 1..=3 {
            let mut req = http
                .put(&upload_url)
                .header("Content-Length", prepared.bytes.len().to_string())
                .body(prepared.bytes.clone());
            if let Some(headers) = begin_json.get("headers").and_then(|v| v.as_array()) {
                for pair in headers {
                    if let (Some(k), Some(v)) = (
                        pair.get(0).and_then(|x| x.as_str()),
                        pair.get(1).and_then(|x| x.as_str()),
                    ) {
                        if !k.eq_ignore_ascii_case("content-length") {
                            req = req.header(k, v);
                        }
                    }
                }
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    put_ok = true;
                    break;
                }
                Ok(resp) => {
                    last_err = Some(anyhow!(
                        "Steam Cloud HTTP PUT 返回状态码 {} (第 {} 次尝试)",
                        resp.status(),
                        attempt
                    ));
                }
                Err(e) => {
                    last_err = Some(anyhow!(
                        "HTTP PUT to Steam Cloud failed (attempt {}): {:#}",
                        attempt,
                        e
                    ));
                }
            }
            sleep(Duration::from_secs(2)).await;
        }
        if !put_ok {
            return Err(last_err.unwrap_or_else(|| anyhow!("HTTP PUT to Steam Cloud failed")));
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

    /// Automatically open Steam's showcase editor (`https://steamcommunity.com/my/edit/showcases`),
    /// place the uploaded item IDs into a showcase without clobbering existing ones:
    /// 1. Prefer an empty showcase slot (`value === "0"`) if an unused option for `showcase_type`
    ///    is available (supports extra showcases purchased from the Steam Points Shop via `purchaseid`).
    /// 2. Otherwise, if an existing showcase of the same type still has empty item slots, append
    ///    into the remaining empty slots.
    /// 3. Only overwrite an existing full showcase when `allow_overwrite` is explicitly true.
    pub async fn apply_to_profile_showcase(
        &mut self,
        mode: ShowcaseMode,
        item_ids: &[String],
        allow_overwrite: bool,
    ) -> Result<String> {
        if item_ids.is_empty() {
            return Err(anyhow!("没有可配置的作品 ID"));
        }
        let port = self.ensure_login_browser().await?;

        // Map mode to Steam profile_showcase[] value:
        // 12 = My Workshop Showcase (up to 5 items)
        // 7  = Screenshot Showcase (up to 4 items)
        // 22 = Featured Artwork Showcase (1 item) / 13 = Artwork Showcase (up to 4 items)
        let (showcase_type, max_slots) = match mode {
            ShowcaseMode::Workshop => ("12", 5usize),
            ShowcaseMode::Screenshot => ("7", 4usize),
            ShowcaseMode::Artwork => {
                if item_ids.len() == 1 {
                    ("22", 1usize)
                } else {
                    ("13", 4usize)
                }
            }
        };

        let ids_slice: Vec<&str> = item_ids
            .iter()
            .take(max_slots)
            .map(|s| s.as_str())
            .collect();
        let ids_json = serde_json::to_string(&ids_slice)?;

        let edit_url = "https://steamcommunity.com/my/edit/showcases";
        let tab = create_tab(port, edit_url).await?;
        let tab_id = tab.id.clone();
        let ws = tab
            .ws_url
            .ok_or_else(|| anyhow!("showcase editor tab missing webSocketDebuggerUrl"))?;

        let result = async {
            let mut session = CdpSession::connect(&ws).await?;
            session.navigate(edit_url).await?;

            // Wait for showcase select elements to render
            let mut ready = false;
            for _ in 0..40 {
                let state = session
                    .eval_string(
                        r#"(function(){
                            if (location.href.includes('/login')) return 'login';
                            return document.querySelectorAll('select[name="profile_showcase[]"]').length > 0 ? 'ready' : 'wait';
                        })()"#,
                        false,
                        10,
                    )
                    .await
                    .unwrap_or_default();
                if state == "ready" {
                    ready = true;
                    break;
                }
                if state == "login" {
                    return Err(anyhow!("Steam 网页未登录，无法自动保存展柜"));
                }
                sleep(Duration::from_millis(500)).await;
            }
            if !ready {
                return Err(anyhow!("等待 Steam 个人资料展柜编辑页加载超时"));
            }

            // Step 1: Decide target showcase slot (prefer NEW empty slot with an unused option)
            let select_js = format!(
                r#"(function(){{
                    const selects = Array.from(document.querySelectorAll('select[name="profile_showcase[]"]'));
                    if (selects.length === 0) return JSON.stringify({{ok:false, reason:"未找到展柜槽位"}});
                    const form = selects[0].closest("form") || document;
                    const maxSlots = {max_slots};
                    const allowOverwrite = {allow_overwrite};

                    const getPurchaseId = (sel) => {{
                        const idxMatch = (sel.id || "").match(/showcase_(\d+)_select/);
                        if (idxMatch) {{
                            const p = document.querySelector('#showcase_' + idxMatch[1] + '_purchaseid');
                            if (p && p.value) return p.value;
                        }}
                        const chosen = sel.options[sel.selectedIndex];
                        const dp = chosen ? chosen.getAttribute("data-purchaseid") : null;
                        return dp || "0";
                    }};

                    const getOccupiedCount = (pid) => {{
                        let count = 0;
                        for (let i = 0; i < maxSlots; i++) {{
                            const inp = form.querySelector('input[name="rgShowcaseConfig[{st}_' + pid + '][' + i + '][publishedfileid]"]');
                            if (inp && inp.value && inp.value !== "0") count++;
                        }}
                        return count;
                    }};

                    // 1) Try to allocate a NEW empty showcase slot if an unused option of type {st} exists
                    const emptySlot = selects.find(s => s.value === "0");
                    if (emptySlot) {{
                        const opts = Array.from(emptySlot.options);
                        const unusedIdx = opts.findIndex(o => o.value === "{st}" && !o.disabled);
                        if (unusedIdx >= 0) {{
                            const chosenOpt = opts[unusedIdx];
                            const optPid = chosenOpt.getAttribute("data-purchaseid") || "0";
                            emptySlot.selectedIndex = unusedIdx;
                            emptySlot.dispatchEvent(new Event("change", {{ bubbles: true }}));
                            const idxMatch = (emptySlot.id || "").match(/showcase_(\d+)_select/);
                            if (idxMatch) {{
                                const p = document.querySelector('#showcase_' + idxMatch[1] + '_purchaseid');
                                if (p && (!p.value || p.value === "")) p.value = optPid;
                            }}
                            return JSON.stringify({{ ok: true, action: "new_slot", slot: emptySlot.id, purchaseId: optPid, startIndex: 0 }});
                        }}
                    }}

                    // 2) No unused showcase quota for a new slot — check existing showcases of type {st} for remaining empty item cells
                    const existingSlots = selects.filter(s => s.value === "{st}");
                    for (const sel of existingSlots) {{
                        const pid = getPurchaseId(sel);
                        const used = getOccupiedCount(pid);
                        if (used < maxSlots) {{
                            return JSON.stringify({{ ok: true, action: "append_existing", slot: sel.id, purchaseId: pid, startIndex: used }});
                        }}
                    }}

                    // 3) Existing showcases are all full
                    if (allowOverwrite && existingSlots.length > 0) {{
                        const last = existingSlots[existingSlots.length - 1];
                        const pid = getPurchaseId(last);
                        return JSON.stringify({{ ok: true, action: "overwrite", slot: last.id, purchaseId: pid, startIndex: 0 }});
                    }}

                    return JSON.stringify({{
                        ok: false,
                        reason: "当前已有同类展柜且已放满（" + existingSlots.length + " 个槽位均满），且账号暂无未使用的额外同类展柜额度（已保护原展柜未覆盖）。如需同时展示多组，可先在 Steam 点数商店购买额外的同类展柜，或勾选「无空位时允许覆盖」后重试。"
                    }});
                }})()"#,
                st = showcase_type,
                max_slots = max_slots,
                allow_overwrite = allow_overwrite
            );
            let sel_raw = session.eval_string(&select_js, false, 15).await?;
            let sel_json: serde_json::Value = serde_json::from_str(&sel_raw)?;
            if sel_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let reason = sel_json
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("选择展柜槽位失败");
                return Err(anyhow!("{}", reason));
            }
            let slot_id = sel_json
                .get("slot")
                .and_then(|v| v.as_str())
                .unwrap_or("showcase")
                .to_string();
            let action = sel_json
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("new_slot")
                .to_string();
            let start_index = sel_json
                .get("startIndex")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let fallback_pid = sel_json
                .get("purchaseId")
                .and_then(|v| v.as_str())
                .unwrap_or("0")
                .to_string();

            sleep(Duration::from_millis(800)).await;

            // Step 2: Re-read purchaseId, fill slots in the REAL showcase form, and click Save
            let fill_js = format!(
                r#"(function(){{
                    const ids = {ids};
                    const maxSlots = {max_slots};
                    const startIndex = {start_index};
                    const sel = document.getElementById("{slot_id}");
                    const form = (sel && sel.closest("form")) || document.querySelector('select[name="profile_showcase[]"]')?.closest("form");
                    if (!form) return JSON.stringify({{ok:false, reason:"未找到展柜表单"}});

                    let pid = "{fallback_pid}";
                    if (sel) {{
                        const m = (sel.id || "").match(/showcase_(\d+)_select/);
                        if (m) {{
                            const p = document.querySelector('#showcase_' + m[1] + '_purchaseid');
                            if (p && p.value) pid = p.value;
                        }}
                    }}

                    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
                    let written = 0;
                    for (let i = 0; i < ids.length && (startIndex + i) < maxSlots; i++) {{
                        const cell = startIndex + i;
                        const pfName = "rgShowcaseConfig[{st}_" + pid + "][" + cell + "][publishedfileid]";
                        let pfInput = form.querySelector('input[name="' + pfName + '"]');
                        if (!pfInput) {{
                            pfInput = document.createElement("input");
                            pfInput.type = "hidden";
                            pfInput.name = pfName;
                            form.appendChild(pfInput);
                        }}
                        setter.call(pfInput, ids[i]);
                        pfInput.dispatchEvent(new Event("input", {{ bubbles: true }}));
                        pfInput.dispatchEvent(new Event("change", {{ bubbles: true }}));

                        const appName = "rgShowcaseConfig[{st}_" + pid + "][" + cell + "][appid]";
                        const appInput = form.querySelector('input[name="' + appName + '"]');
                        if (appInput) {{
                            setter.call(appInput, "480");
                            appInput.dispatchEvent(new Event("change", {{ bubbles: true }}));
                        }}
                        written++;
                    }}
                    const saveBtn = Array.from(document.querySelectorAll("button")).find(b => {{
                        const t = (b.innerText || "").trim();
                        return t === "保存" || t === "Save";
                    }});
                    if (!saveBtn) return JSON.stringify({{ok:false, reason:"未找到保存按钮"}});
                    saveBtn.click();
                    return JSON.stringify({{ok:true, written, pid}});
                }})()"#,
                ids = ids_json,
                max_slots = max_slots,
                start_index = start_index,
                slot_id = slot_id,
                fallback_pid = fallback_pid,
                st = showcase_type
            );
            let fill_raw = session.eval_string(&fill_js, false, 15).await?;
            let fill_json: serde_json::Value = serde_json::from_str(&fill_raw)?;
            if fill_json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let reason = fill_json
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("写入展柜配置失败");
                return Err(anyhow!("{}", reason));
            }

            let written = fill_json
                .get("written")
                .and_then(|v| v.as_u64())
                .unwrap_or(ids_slice.len() as u64);
            let action_label = match action.as_str() {
                "new_slot" => "新增展柜槽位",
                "append_existing" => "顺延补齐空闲格子",
                _ => "覆盖更新已有展柜",
            };

            sleep(Duration::from_secs(2)).await;
            Ok(format!(
                "已自动{} ({})，写入 {} 个作品并保存！",
                action_label, slot_id, written
            ))
        }
        .await;

        close_tab(port, &tab_id).await;
        result
    }
}

/// Detect Windows system HTTP proxy from Internet Settings so Steam Cloud PUT works behind proxies/accelerators.
#[cfg(windows)]
fn detect_system_proxy() -> Option<String> {
    use winreg::enums::*;
    use winreg::RegKey;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
    if enabled == 0 {
        return None;
    }
    let raw: String = key.get_value("ProxyServer").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Handle both "127.0.0.1:10809" and "http=127.0.0.1:10809;https=127.0.0.1:10809"
    let addr = if trimmed.contains('=') {
        trimmed
            .split(';')
            .find_map(|part| {
                let (k, v) = part.split_once('=')?;
                if k.eq_ignore_ascii_case("https") || k.eq_ignore_ascii_case("http") {
                    Some(v.trim())
                } else {
                    None
                }
            })
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    if addr.contains("://") {
        Some(addr.to_string())
    } else {
        Some(format!("http://{}", addr))
    }
}

#[cfg(not(windows))]
fn detect_system_proxy() -> Option<String> {
    std::env::var("HTTPS_PROXY")
        .or_else(|_| std::env::var("HTTP_PROXY"))
        .ok()
}
