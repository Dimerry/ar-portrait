//! 极简 API 客户端：与旧壳保持一致（同源 cookie 会话 + X-CSRF-Token 头）

use std::cell::RefCell;

use gloo_net::http::Request;
use web_sys::RequestCredentials;
use serde::de::DeserializeOwned;
use serde::Serialize;

thread_local! {
    static CSRF: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn set_csrf(token: &str) {
    CSRF.with(|c| *c.borrow_mut() = token.to_string());
}

fn csrf() -> String {
    CSRF.with(|c| c.borrow().clone())
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl ApiError {
    pub fn unauthorized(&self) -> bool {
        self.status == 401
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

async fn finish<T: DeserializeOwned>(resp: gloo_net::http::Response) -> Result<T, ApiError> {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        let msg = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| format!("请求失败 {status}"));
        return Err(ApiError { status, message: msg });
    }
    serde_json::from_str::<T>(&text).map_err(|e| ApiError {
        status,
        message: format!("响应解析失败：{e}"),
    })
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    let resp = Request::get(path)
        .credentials(RequestCredentials::SameOrigin)
        .send()
        .await
        .map_err(|e| ApiError { status: 0, message: format!("网络错误：{e}") })?;
    finish(resp).await
}

pub async fn send_json<B: Serialize, T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: &B,
) -> Result<T, ApiError> {
    let payload = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    let builder = match method {
        "PATCH" => Request::patch(path),
        "PUT" => Request::put(path),
        "DELETE" => Request::delete(path),
        _ => Request::post(path),
    };
    let req = builder
        .credentials(RequestCredentials::SameOrigin)
        .header("Content-Type", "application/json")
        .header("X-CSRF-Token", &csrf())
        .body(payload)
        .map_err(|e| ApiError { status: 0, message: format!("请求构造失败：{e}") })?;
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError { status: 0, message: format!("网络错误：{e}") })?;
    finish(resp).await
}

pub async fn post<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> Result<T, ApiError> {
    send_json("POST", path, body).await
}

pub async fn patch<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> Result<T, ApiError> {
    send_json("PATCH", path, body).await
}

pub async fn post_empty<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    send_json("POST", path, &serde_json::json!({})).await
}

pub async fn delete<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    let resp = Request::delete(path)
        .credentials(RequestCredentials::SameOrigin)
        .header("X-CSRF-Token", &csrf())
        .send()
        .await
        .map_err(|e| ApiError { status: 0, message: format!("网络错误：{e}") })?;
    finish(resp).await
}

/// 上传原文件：body 直接是文件流，文件名走 query（与后端 `/api/v1/media` 约定一致）
pub async fn upload(file: &web_sys::File) -> Result<super::models::UploadResp, ApiError> {
    let name = js_sys::encode_uri_component(&file.name()).as_string().unwrap_or_default();
    let mime = {
        let t = file.type_();
        if t.is_empty() {
            "application/octet-stream".to_string()
        } else {
            t
        }
    };
    let path = format!("/api/v1/media?name={name}");
    let req = Request::post(&path)
        .credentials(RequestCredentials::SameOrigin)
        .header("Content-Type", &mime)
        .header("X-CSRF-Token", &csrf())
        .header("X-AR-Client", "web")
        .body(file.clone())
        .map_err(|e| ApiError { status: 0, message: format!("请求构造失败：{e}") })?;
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError { status: 0, message: format!("网络错误：{e}") })?;
    finish(resp).await
}
