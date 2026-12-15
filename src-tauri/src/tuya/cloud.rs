//! Tuya IoT Cloud OpenAPI.
//!
//! Dipakai untuk dua hal:
//! 1. **Impor otomatis**: dengan Access ID/Secret sekali isi, ambil semua
//!    device di akun Smart Life yang ter-link (termasuk Local Key-nya),
//!    jadi user tidak perlu menyalin Device ID / Local Key satu per satu.
//! 2. **Fallback kontrol** kalau LAN gagal atau device v3.4/v3.5.

use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Kode region → host data center Tuya (sama dengan tinytuya).
pub const REGIONS: &[(&str, &str)] = &[
    ("sg", "https://openapi-sg.iotbing.com"),
    ("eu", "https://openapi.tuyaeu.com"),
    ("us", "https://openapi.tuyaus.com"),
    ("in", "https://openapi.tuyain.com"),
    ("cn", "https://openapi.tuyacn.com"),
    ("eu-w", "https://openapi-weaz.tuyaeu.com"),
    ("us-e", "https://openapi-ueaz.tuyaus.com"),
];

pub fn region_base_url(region: &str) -> &'static str {
    REGIONS
        .iter()
        .find(|(code, _)| *code == region)
        .map(|(_, url)| *url)
        .unwrap_or("https://openapi.tuyaeu.com")
}

fn sha256_hex(data: &str) -> String {
    hex::encode(Sha256::digest(data.as_bytes()))
}

fn sign(secret: &str, content: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("key HMAC valid");
    mac.update(content.as_bytes());
    hex::encode_upper(mac.finalize().into_bytes())
}

/// Tuya mewajibkan query diurutkan alfabetis saat ditandatangani.
fn path_with_sorted_query(path: &str, query: &[(&str, String)]) -> String {
    if query.is_empty() {
        return path.to_string();
    }
    let mut q: Vec<_> = query.iter().collect();
    q.sort_by(|a, b| a.0.cmp(b.0));
    let qs: Vec<String> = q.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{path}?{}", qs.join("&"))
}

/// Device hasil impor dari cloud.
#[derive(Serialize, Clone, Debug)]
pub struct CloudDevice {
    pub device_id: String,
    pub name: String,
    pub local_key: String,
    pub category: String,
    pub product_name: String,
    pub online: bool,
}

#[derive(Debug)]
pub struct CloudError {
    pub code: i64,
    pub msg: String,
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hint = match self.code {
            1004 => " (Access Secret salah)",
            1005 | 2009 => " (Access ID salah)",
            1106 => " (project belum punya izin ke device ini — link akun Smart Life di Tuya IoT)",
            28841105 | 28841101 => " (layanan IoT Core belum aktif/habis di project Tuya)",
            _ => "",
        };
        if self.code != 0 {
            write!(f, "Tuya Cloud error {}: {}{hint}", self.code, self.msg)
        } else {
            write!(f, "{}", self.msg)
        }
    }
}

impl CloudError {
    fn local(msg: impl Into<String>) -> Self {
        Self { code: 0, msg: msg.into() }
    }
    fn is_token_error(&self) -> bool {
        matches!(self.code, 1010 | 1011 | 1012)
    }
}

pub struct CloudClient {
    pub access_id: String,
    access_secret: String,
    pub region: String,
    base_url: String,
    http: reqwest::Client,
    access_token: Option<String>,
}

impl CloudClient {
    pub fn new(access_id: &str, access_secret: &str, region: &str) -> Self {
        Self {
            access_id: access_id.trim().to_string(),
            access_secret: access_secret.trim().to_string(),
            region: region.to_string(),
            base_url: region_base_url(region).to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            access_token: None,
        }
    }

    pub fn same_credentials(&self, access_id: &str, access_secret: &str, region: &str) -> bool {
        self.access_id == access_id.trim() && self.access_secret == access_secret.trim() && self.region == region
    }

    async fn raw_request(
        &self,
        method: reqwest::Method,
        path_with_query: &str,
        body: &Value,
        use_token: bool,
    ) -> Result<Value, CloudError> {
        let t = chrono::Utc::now().timestamp_millis().to_string();
        let body_str = if body.is_null() { String::new() } else { body.to_string() };
        let token = if use_token { self.access_token.as_deref().unwrap_or("") } else { "" };
        let string_to_sign = format!("{}\n{}\n\n{}", method.as_str(), sha256_hex(&body_str), path_with_query);
        let signature = sign(&self.access_secret, &format!("{}{}{}{}", self.access_id, token, t, string_to_sign));

        let mut req = self
            .http
            .request(method, format!("{}{}", self.base_url, path_with_query))
            .header("client_id", &self.access_id)
            .header("sign", signature)
            .header("t", &t)
            .header("sign_method", "HMAC-SHA256");
        if !token.is_empty() {
            req = req.header("access_token", token);
        }
        if !body_str.is_empty() {
            req = req.header("Content-Type", "application/json").body(body_str);
        }

        let resp = req.send().await.map_err(|e| CloudError::local(format!("request gagal: {e}")))?;
        let json: Value = resp.json().await.map_err(|e| CloudError::local(format!("respons bukan JSON: {e}")))?;
        if json.get("success").and_then(|v| v.as_bool()) != Some(true) {
            return Err(CloudError {
                code: json.get("code").and_then(|c| c.as_i64()).unwrap_or(-1),
                msg: json.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown").to_string(),
            });
        }
        Ok(json.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn authenticate(&mut self) -> Result<(), CloudError> {
        let result = self
            .raw_request(reqwest::Method::GET, "/v1.0/token?grant_type=1", &Value::Null, false)
            .await?;
        let token = result
            .get("access_token")
            .and_then(|t| t.as_str())
            .ok_or_else(|| CloudError::local("access_token tidak ada di respons"))?;
        self.access_token = Some(token.to_string());
        Ok(())
    }

    /// Request bertoken; otomatis login ulang sekali kalau token kedaluwarsa.
    async fn request(&mut self, method: reqwest::Method, path_with_query: &str, body: Value) -> Result<Value, CloudError> {
        if self.access_token.is_none() {
            self.authenticate().await?;
        }
        match self.raw_request(method.clone(), path_with_query, &body, true).await {
            Err(e) if e.is_token_error() => {
                self.authenticate().await?;
                self.raw_request(method, path_with_query, &body, true).await
            }
            other => other,
        }
    }

    pub async fn set_switch(&mut self, device_id: &str, dps_code: &str, value: bool) -> Result<(), CloudError> {
        let path = format!("/v1.0/iot-03/devices/{device_id}/commands");
        let body = json!({ "commands": [{ "code": dps_code, "value": value }] });
        self.request(reqwest::Method::POST, &path, body).await?;
        Ok(())
    }

    /// Status switch dari cloud (`switch_1` / `switch_led` / `switch`).
    pub async fn get_switch(&mut self, device_id: &str) -> Result<Option<bool>, CloudError> {
        let path = format!("/v1.0/iot-03/devices/{device_id}/status");
        let result = self.request(reqwest::Method::GET, &path, Value::Null).await?;
        let list = result.as_array().cloned().unwrap_or_default();
        for code in ["switch_1", "switch", "switch_led"] {
            if let Some(v) = list
                .iter()
                .find(|s| s.get("code").and_then(|c| c.as_str()) == Some(code))
                .and_then(|s| s.get("value"))
                .and_then(|v| v.as_bool())
            {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// Semua device di akun Smart Life yang di-link ke project ini.
    pub async fn list_devices(&mut self) -> Result<Vec<CloudDevice>, CloudError> {
        let mut out = Vec::new();
        let mut last_row_key: Option<String> = None;
        for _ in 0..20 {
            let mut query = vec![("size", "50".to_string())];
            if let Some(k) = &last_row_key {
                query.push(("last_row_key", k.clone()));
            }
            let path = path_with_sorted_query("/v1.0/iot-01/associated-users/devices", &query);
            let result = self.request(reqwest::Method::GET, &path, Value::Null).await?;
            for d in result.get("devices").and_then(|d| d.as_array()).cloned().unwrap_or_default() {
                let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                out.push(CloudDevice {
                    device_id: s("id"),
                    name: s("name"),
                    local_key: s("local_key"),
                    category: s("category"),
                    product_name: s("product_name"),
                    online: d.get("online").and_then(|v| v.as_bool()).unwrap_or(false),
                });
            }
            let has_more = result.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
            last_row_key = result.get("last_row_key").and_then(|v| v.as_str()).map(String::from);
            if !has_more || last_row_key.is_none() {
                break;
            }
        }
        Ok(out)
    }
}

/// Coba semua data center sampai ketemu yang berisi device. User tidak perlu
/// tahu region akunnya. Mengembalikan (region, devices).
pub async fn detect_region_and_list(access_id: &str, access_secret: &str) -> Result<(String, Vec<CloudDevice>), String> {
    let mut last_err = String::from("tidak ada data center yang merespons");
    let mut auth_ok_region: Option<String> = None;
    for (region, _) in REGIONS {
        let mut c = CloudClient::new(access_id, access_secret, region);
        if let Err(e) = c.authenticate().await {
            // Secret/ID salah akan gagal di semua region; berhenti cepat.
            if matches!(e.code, 1004 | 1005 | 2009) {
                return Err(e.to_string());
            }
            last_err = e.to_string();
            continue;
        }
        auth_ok_region.get_or_insert_with(|| region.to_string());
        match c.list_devices().await {
            Ok(list) if !list.is_empty() => return Ok((region.to_string(), list)),
            Ok(_) => continue,
            Err(e) => last_err = e.to_string(),
        }
    }
    if auth_ok_region.is_some() {
        Err("Login Tuya berhasil, tapi belum ada device. Pastikan akun Smart Life sudah di-link ke Cloud Project (Devices → Link App Account).".into())
    } else {
        Err(last_err)
    }
}

/// Kategori Tuya yang dianggap lampu (pakai DPS 20 / switch_led).
pub fn is_light_category(category: &str) -> bool {
    matches!(category, "dj" | "dd" | "fwd" | "dc" | "xdd" | "gyd" | "tgq" | "tgkg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_is_sorted_for_signing() {
        let p = path_with_sorted_query("/v1.0/x", &[("size", "50".into()), ("last_row_key", "abc".into())]);
        assert_eq!(p, "/v1.0/x?last_row_key=abc&size=50");
    }

    #[test]
    fn unknown_region_falls_back_to_eu() {
        assert_eq!(region_base_url("zz"), "https://openapi.tuyaeu.com");
        assert_eq!(region_base_url("sg"), "https://openapi-sg.iotbing.com");
    }
}
