//! Fallback Tuya IoT Cloud OpenAPI, dipakai kalau koneksi LAN gagal atau
//! device pakai protokol v3.4/v3.5 yang belum didukung modul LAN.
//! Lihat README untuk cara ambil Access ID/Secret dari Tuya IoT Platform.

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub struct CloudClient {
    pub access_id: String,
    pub access_secret: String,
    pub base_url: String,
    access_token: Option<String>,
}

fn region_base_url(region: &str) -> &'static str {
    match region {
        "us" => "https://openapi.tuyaus.com",
        "eu" => "https://openapi.tuyaeu.com",
        "in" => "https://openapi.tuyain.com",
        _ => "https://openapi.tuyacn.com",
    }
}

fn sha256_hex(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    hex::encode(hasher.finalize())
}

fn sign(secret: &str, content: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("key HMAC valid");
    mac.update(content.as_bytes());
    hex::encode_upper(mac.finalize().into_bytes())
}

fn now_ms() -> String {
    chrono::Utc::now().timestamp_millis().to_string()
}

impl CloudClient {
    pub fn new(access_id: &str, access_secret: &str, region: &str) -> Self {
        Self {
            access_id: access_id.to_string(),
            access_secret: access_secret.to_string(),
            base_url: region_base_url(region).to_string(),
            access_token: None,
        }
    }

    fn string_to_sign(&self, method: &str, path_with_query: &str, body: &str, token: Option<&str>, t: &str) -> String {
        let body_hash = sha256_hex(body);
        let headers_str = ""; // tanpa header signed tambahan
        let str_to_sign = format!("{method}\n{body_hash}\n{headers_str}\n{path_with_query}");
        let token_part = token.unwrap_or("");
        format!("{}{}{}{}", self.access_id, token_part, t, str_to_sign)
    }

    async fn request(&self, method: reqwest::Method, path_with_query: &str, body: Value) -> Result<Value, String> {
        let t = now_ms();
        let body_str = if body.is_null() { String::new() } else { body.to_string() };
        let token = self.access_token.as_deref();
        let content = self.string_to_sign(method.as_str(), path_with_query, &body_str, token, &t);
        let signature = sign(&self.access_secret, &content);

        let client = reqwest::Client::new();
        let url = format!("{}{}", self.base_url, path_with_query);
        let mut req = client
            .request(method.clone(), &url)
            .header("client_id", &self.access_id)
            .header("sign", signature)
            .header("t", &t)
            .header("sign_method", "HMAC-SHA256");

        if let Some(tok) = token {
            req = req.header("access_token", tok);
        }
        if !body_str.is_empty() {
            req = req.header("Content-Type", "application/json").body(body_str);
        }

        let resp = req.send().await.map_err(|e| format!("request gagal: {e}"))?;
        let json: Value = resp.json().await.map_err(|e| format!("respons bukan JSON: {e}"))?;

        if json.get("success").and_then(|v| v.as_bool()) == Some(false) {
            return Err(format!("Tuya API error: {}", json.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown")));
        }
        Ok(json)
    }

    pub async fn authenticate(&mut self) -> Result<(), String> {
        let resp = self.request(reqwest::Method::GET, "/v1.0/token?grant_type=1", Value::Null).await?;
        let token = resp
            .get("result")
            .and_then(|r| r.get("access_token"))
            .and_then(|t| t.as_str())
            .ok_or("access_token tidak ada di respons")?;
        self.access_token = Some(token.to_string());
        Ok(())
    }

    pub async fn set_switch(&mut self, device_id: &str, dps_code: &str, value: bool) -> Result<(), String> {
        if self.access_token.is_none() {
            self.authenticate().await?;
        }
        let path = format!("/v1.0/iot-03/devices/{device_id}/commands");
        let body = json!({ "commands": [{ "code": dps_code, "value": value }] });
        self.request(reqwest::Method::POST, &path, body).await?;
        Ok(())
    }

    pub async fn get_status(&mut self, device_id: &str) -> Result<Value, String> {
        if self.access_token.is_none() {
            self.authenticate().await?;
        }
        let path = format!("/v1.0/iot-03/devices/{device_id}/status");
        self.request(reqwest::Method::GET, &path, Value::Null).await
    }
}
