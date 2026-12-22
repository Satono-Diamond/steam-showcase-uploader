use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use tokio::time::{timeout, Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[derive(Debug, Clone, Deserialize)]
pub struct CdpTarget {
    pub id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    pub url: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    pub ws_url: Option<String>,
}

/// List all open targets on a local CDP debugging port.
pub async fn list_targets(port: u16) -> Result<Vec<CdpTarget>> {
    let url = format!("http://127.0.0.1:{}/json/list", port);
    let resp = reqwest::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context("failed to query CDP /json/list")?;
    let targets: Vec<CdpTarget> = resp.json().await.context("failed to decode CDP targets")?;
    Ok(targets)
}

/// Create a new tab pointing at `target_url` and return its CDP target info.
pub async fn create_tab(port: u16, target_url: &str) -> Result<CdpTarget> {
    let encoded: String = target_url
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{:02X}", b),
        })
        .collect();
    let url = format!("http://127.0.0.1:{}/json/new?{}", port, encoded);
    let client = reqwest::Client::new();
    let resp = match client.put(&url).timeout(Duration::from_secs(5)).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => client
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("failed to create CDP tab")?,
    };
    let target: CdpTarget = resp.json().await.context("failed to parse new CDP tab")?;
    Ok(target)
}

/// Close a tab by its target id.
pub async fn close_tab(port: u16, target_id: &str) {
    let url = format!("http://127.0.0.1:{}/json/close/{}", port, target_id);
    let _ = reqwest::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(3))
        .send()
        .await;
}

pub struct CdpSession {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
}

impl CdpSession {
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let (ws, _) = connect_async(ws_url)
            .await
            .with_context(|| format!("failed to connect CDP WebSocket {}", ws_url))?;
        Ok(Self { ws, next_id: 1 })
    }

    pub async fn call(&mut self, method: &str, params: Value, timeout_secs: u64) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;

        let req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        self.ws
            .send(Message::Text(req.to_string().into()))
            .await
            .with_context(|| format!("failed to send CDP {}", method))?;

        let deadline = Duration::from_secs(timeout_secs);
        timeout(deadline, async {
            while let Some(msg) = self.ws.next().await {
                let msg = msg.context("CDP WebSocket read error")?;
                if let Message::Text(txt) = msg {
                    let v: Value = match serde_json::from_str(&txt) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                        if let Some(err) = v.get("error") {
                            return Err(anyhow!("CDP {} error: {}", method, err));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
            Err(anyhow!("CDP WebSocket closed before response for {}", method))
        })
        .await
        .with_context(|| format!("CDP {} timed out after {}s", method, timeout_secs))?
    }

    pub async fn navigate(&mut self, url: &str) -> Result<()> {
        self.call("Page.enable", json!({}), 10).await?;
        self.call("Page.navigate", json!({ "url": url }), 30).await?;
        Ok(())
    }

    pub async fn eval(&mut self, expression: &str, await_promise: bool, timeout_secs: u64) -> Result<Value> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": await_promise
                }),
                timeout_secs,
            )
            .await?;

        if let Some(exc) = res.get("exceptionDetails") {
            return Err(anyhow!("JS exception: {}", exc));
        }
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn eval_string(&mut self, expression: &str, await_promise: bool, timeout_secs: u64) -> Result<String> {
        let v = self.eval(expression, await_promise, timeout_secs).await?;
        Ok(match v {
            Value::String(s) => s,
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    /// Set a local file on an `<input type="file">` matched by CSS selector.
    pub async fn set_file_input(&mut self, selector: &str, file_path: &Path) -> Result<()> {
        self.call("DOM.enable", json!({}), 10).await?;
        let doc = self.call("DOM.getDocument", json!({ "depth": 1 }), 10).await?;
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("missing root nodeId"))?;

        let query = self
            .call(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": selector }),
                10,
            )
            .await?;
        let node_id = query
            .get("nodeId")
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
            .ok_or_else(|| anyhow!("file input selector '{}' not found on page", selector))?;

        let abs = file_path
            .canonicalize()
            .unwrap_or_else(|_| file_path.to_path_buf());
        let path_str = abs.to_string_lossy().to_string();
        // Strip Windows extended path prefix \\?\ if present, as Chromium dislikes it
        let clean_path = path_str.strip_prefix(r"\\?\").unwrap_or(&path_str);

        self.call(
            "DOM.setFileInputFiles",
            json!({
                "nodeId": node_id,
                "files": [clean_path]
            }),
            15,
        )
        .await?;
        Ok(())
    }
}
