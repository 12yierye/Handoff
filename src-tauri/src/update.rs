use crate::service::Service;
use crate::util::sha256_file;
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const BUILTIN_MIRRORS: [&str; 3] = ["https://gh-proxy.com/", "https://gh-proxy.org/", "https://ghproxy.net/"];

fn update_settings(service: &Service) -> (Vec<String>, String) {
    let settings = service.state.settings_view();
    let update = settings.get("update").cloned().unwrap_or(json!({}));
    let mut mirrors: Vec<String> = Vec::new();
    for item in update.get("mirrors").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        if let Some(s) = item.as_str() {
            let m = s.trim().trim_end_matches('/').to_string();
            if !m.is_empty() && !mirrors.contains(&m) {
                mirrors.push(m);
            }
        }
    }
    let proxy = update.get("proxy").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    (mirrors, proxy)
}

fn build_client(proxy: &str) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(format!("Handoff-Updater/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(6));
    if !proxy.is_empty() {
        builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|e| format!("代理地址无效：{}", e))?);
    }
    builder.build().map_err(|e| e.to_string())
}

fn github_urls(url: &str, mirrors: &[String]) -> Vec<String> {
    let mut urls = vec![url.to_string()];
    for mirror in mirrors {
        urls.push(format!("{}/{}", mirror.trim_end_matches('/'), url));
    }
    for mirror in BUILTIN_MIRRORS {
        let candidate = format!("{}/{}", mirror.trim_end_matches('/'), url);
        if !urls.contains(&candidate) {
            urls.push(candidate);
        }
    }
    urls
}

async fn fetch_text(client: &Client, url: &str) -> Result<String, String> {
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    resp.text().await.map_err(|e| e.to_string())
}

fn parse_version(text: &str) -> semver::Version {
    let cleaned = text.trim().trim_start_matches('v').trim_start_matches('V');
    semver::Version::parse(cleaned).unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

pub async fn check_update(service: &Arc<Service>) -> Result<Value, String> {
    if service.repo.is_empty() {
        return Err("未配置更新仓库".to_string());
    }
    let (mirrors, proxy) = update_settings(service);
    let client = build_client(&proxy)?;
    let api = format!("https://api.github.com/repos/{}/releases/latest", service.repo);
    let mut last_error = String::new();
    for url in github_urls(&api, &mirrors) {
        let resp = match client.get(&url).header("Accept", "application/vnd.github+json").send().await {
            Ok(r) => r,
            Err(e) => {
                last_error = e.to_string();
                continue;
            }
        };
        if !resp.status().is_success() {
            last_error = format!("HTTP {}", resp.status().as_u16());
            continue;
        }
        let release: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                last_error = e.to_string();
                continue;
            }
        };
        let tag = release.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if tag.is_empty() {
            last_error = "返回内容缺少版本号".to_string();
            continue;
        }
        let latest = parse_version(&tag);
        let current = parse_version(&service.version);
        let has_update = latest > current;
        let assets = release.get("assets").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let asset_rows: Vec<Value> = assets
            .iter()
            .map(|a| {
                json!({
                    "name": a.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                    "url": a.get("browser_download_url").and_then(|v| v.as_str()).unwrap_or(""),
                    "size": a.get("size").and_then(|v| v.as_u64()).unwrap_or(0)
                })
            })
            .collect();
        let installer = asset_rows
            .iter()
            .find(|a| {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                name.ends_with(".exe") && (name.contains("setup") || name.contains("installer"))
            })
            .or_else(|| {
                asset_rows.iter().find(|a| {
                    let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                    name.ends_with(".exe")
                })
            })
            .cloned();
        let sha_asset = asset_rows
            .iter()
            .find(|a| a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase().ends_with(".sha256"))
            .cloned();
        return Ok(json!({
            "current": service.version,
            "latest": latest.to_string(),
            "tag": tag,
            "name": release.get("name").and_then(|v| v.as_str()).unwrap_or(&tag),
            "notes": release.get("body").and_then(|v| v.as_str()).unwrap_or(""),
            "htmlUrl": release.get("html_url").and_then(|v| v.as_str()).unwrap_or(""),
            "publishedAt": release.get("published_at").and_then(|v| v.as_str()).unwrap_or(""),
            "hasUpdate": has_update,
            "asset": installer,
            "shaAsset": sha_asset,
            "checkedVia": url.split("api.github.com").next().unwrap_or("")
        }));
    }
    Err(format!("检查更新失败：{}", if last_error.is_empty() { "网络不可用".to_string() } else { last_error }))
}

fn find_sha_for(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let lower = line.to_lowercase();
        let fields: Vec<&str> = line.split_whitespace().collect();
        let candidate_name = fields
            .iter()
            .rev()
            .find(|f| f.to_lowercase().ends_with(".exe"))
            .map(|s| s.trim_start_matches('*').to_lowercase());
        if let Some(name) = candidate_name {
            if name == asset_name.to_lowercase() {
                if let Some(first) = fields.first() {
                    let hash = first.trim().to_lowercase();
                    if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Some(hash);
                    }
                }
            }
        } else if lower.contains("  ") || lower.contains(" *") {
            // 没有文件名时，如果整份文件只包含一个哈希也接受
            let hash = fields.first().map(|s| s.trim().to_lowercase()).unwrap_or_default();
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(hash);
            }
        }
    }
    let trimmed = text.trim().to_lowercase();
    if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(trimmed);
    }
    None
}

async fn download_with_mirrors(client: &Client, url: &str, mirrors: &[String], target: &PathBuf) -> Result<(), String> {
    let mut last_error = String::new();
    for candidate in github_urls(url, mirrors) {
        let resp = match client.get(&candidate).send().await {
            Ok(r) => r,
            Err(e) => {
                last_error = e.to_string();
                continue;
            }
        };
        if !resp.status().is_success() {
            last_error = format!("HTTP {}", resp.status().as_u16());
            continue;
        }
        let _ = tokio::fs::remove_file(target).await;
        let mut file = match tokio::fs::File::create(target).await {
            Ok(f) => f,
            Err(e) => return Err(format!("写入失败：{}", e)),
        };
        let mut stream = resp.bytes_stream();
        let mut ok = true;
        while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
            match chunk {
                Ok(bytes) => {
                    if let Err(e) = file.write_all(&bytes).await {
                        last_error = e.to_string();
                        ok = false;
                        break;
                    }
                }
                Err(e) => {
                    last_error = e.to_string();
                    ok = false;
                    break;
                }
            }
        }
        let _ = file.flush().await;
        drop(file);
        if ok {
            return Ok(());
        }
        let _ = tokio::fs::remove_file(target).await;
    }
    Err(last_error)
}

pub async fn download_update(service: &Arc<Service>, asset_name: &str, asset_url: &str, sha_url: &str) -> Result<Value, String> {
    if asset_name.trim().is_empty() || asset_url.trim().is_empty() {
        return Err("缺少下载地址".to_string());
    }
    if !asset_name.to_lowercase().ends_with(".exe") {
        return Err("仅支持下载 Windows 安装包".to_string());
    }
    let (mirrors, proxy) = update_settings(service);
    let client = build_client(&proxy)?;
    let temp_dir = std::env::temp_dir().join(format!("{}-updates", service.repo.replace('/', "-")));
    let _ = std::fs::create_dir_all(&temp_dir);

    let mut expected = String::new();
    if !sha_url.trim().is_empty() {
        let mut last_error = String::new();
        for candidate in github_urls(sha_url, &mirrors) {
            match fetch_text(&client, &candidate).await {
                Ok(text) => {
                    if let Some(hash) = find_sha_for(&text, asset_name) {
                        expected = hash;
                        break;
                    }
                    last_error = "校验文件中没有该安装包的哈希".to_string();
                }
                Err(e) => last_error = e,
            }
        }
        if expected.is_empty() {
            return Err(format!("获取校验文件失败：{}", last_error));
        }
    } else {
        return Err("该版本没有提供 SHA-256 校验文件，已取消下载".to_string());
    }

    let part = temp_dir.join(format!("{}.part", asset_name));
    download_with_mirrors(&client, asset_url, &mirrors, &part).await?;
    let actual = sha256_file(&part).map_err(|e| format!("校验失败：{}", e))?;
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        return Err("SHA-256 校验不通过，安装包可能损坏，已删除".to_string());
    }
    let final_path = temp_dir.join(asset_name);
    let _ = std::fs::remove_file(&final_path);
    std::fs::rename(&part, &final_path).map_err(|e| format!("保存安装包失败：{}", e))?;
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", final_path.to_string_lossy())).spawn();
    let _ = Sha256::new();
    Ok(json!({ "path": final_path.to_string_lossy(), "sha256": actual }))
}

#[allow(dead_code)]
pub fn checksum_hint() -> String {
    "SHA-256".to_string()
}
