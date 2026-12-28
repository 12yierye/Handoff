use crate::util::{format_host_port, normalize_short_code};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Clone)]
pub struct Peer {
    pub host: String,
    pub port: u16,
    pub share_id: String,
    pub token: String,
    pub node: String,
    pub timeout: Duration,
    pub client: Client,
}

#[derive(Debug)]
pub struct PeerError {
    pub message: String,
    pub status: u16,
}

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl Peer {
    pub fn new(host: &str, port: u16, share_id: &str, token: &str, timeout_ms: u64, node: &str) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .connect_timeout(Duration::from_millis(timeout_ms.min(8000)))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            host: host.to_string(),
            port,
            share_id: share_id.to_string(),
            token: token.to_string(),
            node: node.to_string(),
            timeout: Duration::from_millis(timeout_ms),
            client,
        }
    }

    fn base(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("http://{}:{}", host, self.port)
    }

    fn url(&self, action: &str) -> String {
        format!("{}/api/v1/shares/{}/{}", self.base(), self.share_id, action)
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut req = req.bearer_auth(&self.token);
        if !self.node.is_empty() {
            req = req.header("x-handoff-node", &self.node);
        }
        req
    }

    async fn parse_json(resp: reqwest::Response) -> Result<Value, PeerError> {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        if status >= 400 {
            let message = data
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("HTTP {}", status));
            return Err(PeerError { message, status });
        }
        Ok(data)
    }

    fn map_req_err(err: reqwest::Error) -> PeerError {
        let message = if err.is_timeout() {
            "连接超时".to_string()
        } else if err.is_connect() {
            "无法连接".to_string()
        } else {
            err.to_string()
        };
        PeerError { message, status: 0 }
    }

    pub async fn ping(&self) -> Result<Value, PeerError> {
        let req = self.auth(self.client.get(self.url("ping")));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }

    pub async fn manifest(&self) -> Result<(HashMap<String, (u64, i64)>, bool), PeerError> {
        let req = self.auth(self.client.get(self.url("manifest")));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.text().await.unwrap_or_default();
            let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
            let message = data.get("error").and_then(|v| v.as_str()).unwrap_or("读取清单失败").to_string();
            return Err(PeerError { message, status });
        }
        let data = Self::parse_json(resp).await?;
        let mut files = HashMap::new();
        if let Some(map) = data.get("files").and_then(|v| v.as_object()) {
            for (rel, meta) in map {
                if let Some(arr) = meta.as_array() {
                    let size = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
                    let mtime = arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
                    files.insert(rel.clone(), (size, mtime));
                }
            }
        }
        let truncated = data.get("truncated").and_then(|v| v.as_bool()).unwrap_or(false);
        Ok((files, truncated))
    }

    pub async fn mkdir(&self, rel: &str) -> Result<Value, PeerError> {
        let req = self.auth(self.client.post(self.url("mkdir"))).json(&json!({ "path": rel }));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }

    pub async fn rmdir(&self, rel: &str) -> Result<Value, PeerError> {
        let req = self.auth(self.client.post(self.url("rmdir"))).json(&json!({ "path": rel }));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<Value, PeerError> {
        let req = self.auth(self.client.post(self.url("rename"))).json(&json!({ "from": from, "to": to }));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }

    pub async fn delete_file(&self, rel: &str) -> Result<Value, PeerError> {
        let url = format!("{}?path={}", self.url("file"), urlencoding(rel));
        let req = self.auth(self.client.delete(url));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }

    pub async fn download(&self, rel: &str) -> Result<Option<Vec<u8>>, PeerError> {
        let url = format!("{}?path={}", self.url("file"), urlencoding(rel));
        let req = self.auth(self.client.get(url));
        let resp = req.send().await.map_err(Self::map_req_err)?;
        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if status >= 400 {
            let text = resp.text().await.unwrap_or_default();
            let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
            let message = data.get("error").and_then(|v| v.as_str()).unwrap_or("读取失败").to_string();
            return Err(PeerError { message, status });
        }
        let bytes = resp.bytes().await.map_err(Self::map_req_err)?;
        Ok(Some(bytes.to_vec()))
    }

    pub async fn upload(&self, remote_rel: &str, local_file: &Path) -> Result<Value, PeerError> {
        let meta = tokio::fs::metadata(local_file)
            .await
            .map_err(|e| PeerError { message: format!("读取文件失败：{}", e), status: 0 })?;
        let size = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let file = tokio::fs::File::open(local_file)
            .await
            .map_err(|e| PeerError { message: format!("打开文件失败：{}", e), status: 0 })?;
        let stream = tokio_util::io::ReaderStream::new(file);
        let body = reqwest::Body::wrap_stream(stream);
        let url = format!("{}?path={}", self.url("file"), urlencoding(remote_rel));
        let req = self
            .auth(self.client.put(url))
            .header("Content-Length", size.to_string())
            .header("x-handoff-mtime", mtime.to_string())
            .body(body);
        let resp = req.send().await.map_err(Self::map_req_err)?;
        Self::parse_json(resp).await
    }
}

pub fn urlencoding(input: &str) -> String {
    let mut out = String::new();
    for b in input.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 新协议：向指定设备提交短码，换取 shareId / token / 共享信息。
pub async fn resolve_share(host: &str, port: u16, code: &str, timeout_ms: u64) -> Result<Value, String> {
    let client = Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .connect_timeout(Duration::from_millis(timeout_ms.min(6000)))
        .build()
        .map_err(|e| e.to_string())?;
    let host_part = if host.contains(':') && !host.starts_with('[') {
        format!("[{}]", host)
    } else {
        host.to_string()
    };
    let url = format!("http://{}:{}/api/v1/resolve", host_part, port);
    let resp = client
        .post(url)
        .json(&json!({ "code": normalize_short_code(code) }))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "连接超时".to_string()
            } else if e.is_connect() {
                "无法连接".to_string()
            } else {
                e.to_string()
            }
        })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    if status >= 400 {
        let message = data.get("error").and_then(|v| v.as_str()).unwrap_or("共享码无效").to_string();
        return Err(message);
    }
    Ok(data)
}

pub fn query_suffix(rel: &str) -> String {
    format!("/{}", rel.trim_start_matches('/'))
}

#[allow(dead_code)]
pub fn display_target(host: &str, port: u16) -> String {
    format_host_port(host, port)
}
