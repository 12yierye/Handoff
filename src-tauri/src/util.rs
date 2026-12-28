use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn new_token() -> String {
    let mut buf = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn new_id(prefix: &str) -> String {
    let mut buf = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut buf);
    let hex: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    format!("{}_{}", prefix, hex)
}

pub fn human_size(value: u64) -> String {
    let mut size = value as f64;
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut index = 0;
    while size >= 1024.0 && index < units.len() - 1 {
        size /= 1024.0;
        index += 1;
    }
    if index == 0 {
        format!("{} B", size.round() as u64)
    } else {
        format!("{:.1} {}", size, units[index])
    }
}

/// 去掉容易混淆的 I / O / 0 / 1，32 个字符，8 位约 40 bit。
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub fn normalize_short_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn format_short_code(raw: &str) -> String {
    let clean = normalize_short_code(raw);
    if clean.len() == 8 {
        format!("{}-{}", &clean[..4], &clean[4..])
    } else {
        clean
    }
}

pub fn is_valid_short_code(input: &str) -> bool {
    let clean = normalize_short_code(input);
    clean.len() == 8 && clean.bytes().all(|b| CODE_ALPHABET.contains(&b))
}

pub fn new_short_code() -> String {
    let mut code = String::with_capacity(8);
    let mut rng = rand::thread_rng();
    for _ in 0..8 {
        let idx = (rng.next_u32() as usize) % CODE_ALPHABET.len();
        code.push(CODE_ALPHABET[idx] as char);
    }
    format_short_code(&code)
}

pub fn short_code_matches(input: &str, stored: &str) -> bool {
    let a = normalize_short_code(input);
    let b = normalize_short_code(stored);
    !a.is_empty() && a.len() == b.len() && a.as_bytes().iter().zip(b.as_bytes()).fold(true, |acc, (x, y)| acc & (x == y))
}

pub fn address_rank(address: &str) -> f32 {
    if address.contains(':') {
        let lower = address.to_lowercase();
        if lower.starts_with("fc") || lower.starts_with("fd") {
            return 4.0;
        }
        return 5.0;
    }
    if let Some(second) = address.strip_prefix("100.").and_then(|s| s.split('.').next()).and_then(|s| s.parse::<u8>().ok()) {
        if (64..=127).contains(&second) {
            return 0.0;
        }
    }
    if address.starts_with("192.168.") {
        return 1.0;
    }
    if address.starts_with("10.") {
        return 2.0;
    }
    if let Some(second) = address.strip_prefix("172.").and_then(|s| s.split('.').next()).and_then(|s| s.parse::<u8>().ok()) {
        if (16..=31).contains(&second) {
            return 3.0;
        }
    }
    3.5
}

pub fn local_addresses() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for iface in list {
            if iface.is_loopback() {
                continue;
            }
            match iface.addr {
                if_addrs::IfAddr::V4(v4) => {
                    let addr = v4.ip.to_string();
                    if !addr.starts_with("169.254.") {
                        found.push(addr);
                    }
                }
                if_addrs::IfAddr::V6(v6) => {
                    let lower = v6.ip.to_string().to_lowercase();
                    if lower.starts_with("fe8") || lower.starts_with("fe9") || lower.starts_with("fea") || lower.starts_with("feb") {
                        continue;
                    }
                    found.push(v6.ip.to_string());
                }
            }
        }
    }
    found.sort_by(|a, b| {
        address_rank(a)
            .partial_cmp(&address_rank(b))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(b))
    });
    found.dedup();
    found
}

pub fn hostname_string() -> String {
    hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "handoff".to_string())
}

pub fn is_ipv6(host: &str) -> bool {
    host.contains(':')
}

pub fn strip_brackets(host: &str) -> String {
    let text = host.trim();
    if text.starts_with('[') && text.ends_with(']') && text.len() >= 2 {
        text[1..text.len() - 1].to_string()
    } else {
        text.to_string()
    }
}

pub fn format_host_port(host: &str, port: u16) -> String {
    let h = strip_brackets(host);
    if is_ipv6(&h) {
        format!("[{}]:{}", h, port)
    } else {
        format!("{}:{}", h, port)
    }
}

pub fn parse_host_input(text: &str) -> (String, Option<u16>) {
    let mut raw = text.trim().to_string();
    if raw.is_empty() {
        return (String::new(), None);
    }
    if let Some(idx) = raw.find("://") {
        raw = raw[idx + 3..].to_string();
    }
    raw = raw.trim_end_matches('/').to_string();
    if raw.starts_with('[') {
        if let Some(end) = raw.find(']') {
            let host = raw[1..end].to_string();
            let rest = &raw[end + 1..];
            if let Some(port_text) = rest.strip_prefix(':') {
                if let Ok(port) = port_text.parse::<u16>() {
                    return (host, Some(port));
                }
            }
            return (host, None);
        }
    }
    let colons = raw.matches(':').count();
    if colons == 1 {
        if let Some((host, port_text)) = raw.split_once(':') {
            if let Ok(port) = port_text.parse::<u16>() {
                return (host.to_string(), Some(port));
            }
        }
    }
    (raw, None)
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).fold(true, |acc, (x, y)| acc & (x == y))
}

pub fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] == 10)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

pub fn is_private_v6(ip: Ipv6Addr) -> bool {
    let s = ip.to_string().to_lowercase();
    s.starts_with("fc") || s.starts_with("fd") || s.starts_with("fe80")
}

pub fn is_ip(s: &str) -> bool {
    s.parse::<IpAddr>().is_ok()
}

pub fn resolve_json_error(value: Value) -> Result<Value, String> {
    Ok(value)
}

pub fn json_obj(entries: Vec<(&str, Value)>) -> Value {
    let mut map = serde_json::Map::new();
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    Value::Object(map)
}

pub fn default_share_code() -> String {
    new_short_code()
}

#[allow(dead_code)]
pub fn json_pair(hosts: &[String], port: u16, share_id: &str, token: &str) -> Value {
    json!({"hosts": hosts, "port": port, "shareId": share_id, "token": token})
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    use base64::engine::general_purpose::STANDARD;
    STANDARD.decode(input.trim()).map_err(|e| e.to_string())
}
