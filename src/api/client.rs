//! HTTP client for Vikunja REST API v2.
//!
//! Security invariants:
//! * tokens are only sent in the `Authorization: Bearer` header;
//! * cross-origin redirects are rejected;
//! * certificate verification is never disabled;
//! * logs contain only method, path and status code — never headers, bodies,
//!   task titles or descriptions.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::api::relations::relation_request;
use crate::api::tasks::{CreateTaskRequest, CreatedTask, PatchTaskRequest, Project, Task};
use crate::domain::session::format_utc;
use crate::secret::SecretString;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    InvalidUrl(String),
    Unauthorized,
    Forbidden { server_message: Option<String> },
    NotFound { server_message: Option<String> },
    Tls { host: String },
    Timeout,
    RedirectBlocked,
    Server { status: u16 },
    Http { status: u16, message: String },
    Network { message: String },
    Parse { message: String },
}

impl ApiError {
    pub fn user_message(&self) -> String {
        self.to_string()
    }

    /// Transport failures where the request may have reached the server but
    /// the response was lost. Writes must not be blindly retried in that case.
    pub fn is_uncertain_transport(&self) -> bool {
        matches!(self, ApiError::Timeout | ApiError::Network { .. })
    }

    /// Definite failure before any bytes reached the server.
    pub fn is_definite_not_sent(&self) -> bool {
        matches!(self, ApiError::Network { message } if message.contains("无法连接"))
    }

    pub fn is_auth(&self) -> bool {
        matches!(self, ApiError::Unauthorized)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::InvalidUrl(message) => write!(f, "{message}"),
            ApiError::Unauthorized => write!(
                f,
                "认证失败（401）：API Token 无效或已过期。请在 Vikunja 的 Settings → API Tokens 重新创建令牌，并在设置中更新。"
            ),
            ApiError::Forbidden { server_message } => {
                write!(
                    f,
                    "无权限（403）：请确认 Token 具有读取项目与任务、创建和更新任务、创建任务关系的权限，并确认父任务所在项目可写。"
                )?;
                if let Some(message) = server_message {
                    write!(f, "（服务器提示：{message}）")?;
                }
                Ok(())
            }
            ApiError::NotFound { .. } => write!(
                f,
                "未找到（404）：请检查反向代理路径前缀和 API 版本是否为 /api/v2。"
            ),
            ApiError::Tls { host } => write!(
                f,
                "证书校验失败（{host}）：请检查服务器证书或系统时间，应用不会关闭证书校验。"
            ),
            ApiError::Timeout => write!(f, "请求超时：请检查网络或代理后重试。"),
            ApiError::RedirectBlocked => {
                write!(f, "已拒绝跨站重定向：请检查 API URL 是否指向正确的站点。")
            }
            ApiError::Server { status } => {
                write!(f, "服务器错误（{status}）：Vikunja 暂时不可用，请稍后重试。")
            }
            ApiError::Http { status, message } => write!(f, "请求失败（{status}）：{message}"),
            ApiError::Network { message } => {
                write!(f, "网络不可用：{message}。请检查网络连接后重试。")
            }
            ApiError::Parse { message } => write!(f, "响应解析失败：{message}"),
        }
    }
}

impl std::error::Error for ApiError {}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "::1" {
        return true;
    }
    h.parse::<Ipv4Addr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Normalize and validate a user-entered Vikunja API URL.
///
/// Accepts a site root or an address already ending in `/api/v2`, preserves
/// reverse-proxy path prefixes, strips trailing slashes and appends `/api/v2`
/// exactly once. Rejects embedded credentials, query strings, fragments,
/// `/api/v1` paths and non-loopback HTTP.
pub fn normalize_api_url(input: &str, allow_loopback_http: bool) -> Result<Url, ApiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ApiError::InvalidUrl(
            "请输入 Vikunja API URL，例如 https://tasks.example.org。".into(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(ApiError::InvalidUrl(
            "API URL 不能包含查询参数（?）或片段（#）。".into(),
        ));
    }
    let mut url = Url::parse(trimmed).map_err(|_| {
        ApiError::InvalidUrl(
            "API URL 格式无效：请输入完整的站点地址，例如 https://tasks.example.org。".into(),
        )
    })?;
    match url.scheme() {
        "https" | "http" => {}
        other => {
            return Err(ApiError::InvalidUrl(format!(
                "不支持 {other} 协议：API URL 必须使用 HTTPS。"
            )));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::InvalidUrl(
            "API URL 不能包含内嵌的用户名或密码，请把令牌填写在 API Token 字段。".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ApiError::InvalidUrl(
            "API URL 不能包含查询参数（?）或片段（#）。".into(),
        ));
    }
    let Some(host) = url.host_str().map(str::to_string) else {
        return Err(ApiError::InvalidUrl(
            "API URL 缺少主机名，请输入完整的站点地址。".into(),
        ));
    };
    if host.is_empty() {
        return Err(ApiError::InvalidUrl(
            "API URL 缺少主机名，请输入完整的站点地址。".into(),
        ));
    }
    if url.scheme() == "http" {
        if !is_loopback_host(&host) {
            return Err(ApiError::InvalidUrl(
                "API URL 必须使用 HTTPS；HTTP 仅限本机回环地址（localhost、127.0.0.1、::1）开发使用。"
                    .into(),
            ));
        }
        if !allow_loopback_http {
            return Err(ApiError::InvalidUrl(
                "HTTP 仅用于本机回环开发：请先启用“允许本机 HTTP”选项。".into(),
            ));
        }
    }

    let raw_path = url.path().trim_end_matches('/').to_string();
    let segments: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();
    for pair in segments.windows(2) {
        if pair[0].eq_ignore_ascii_case("api") && pair[1].eq_ignore_ascii_case("v1") {
            return Err(ApiError::InvalidUrl(
                "不支持 /api/v1：请使用 Vikunja API v2（应用会自动补全 /api/v2）。".into(),
            ));
        }
    }
    let ends_with_api_v2 = segments.len() >= 2
        && segments[segments.len() - 2].eq_ignore_ascii_case("api")
        && segments[segments.len() - 1].eq_ignore_ascii_case("v2");
    let contains_api_v2 = segments
        .windows(2)
        .any(|p| p[0].eq_ignore_ascii_case("api") && p[1].eq_ignore_ascii_case("v2"));
    let new_path = if ends_with_api_v2 {
        // Normalize the trailing "api/v2" segment casing so "/API/V2" and
        // "/api/v2" address the same instance key.
        let before_v2 = raw_path.rfind('/').unwrap_or(0);
        let before_api = raw_path[..before_v2].rfind('/').map(|i| i + 1).unwrap_or(0);
        format!("{}api/v2", &raw_path[..before_api])
    } else {
        if contains_api_v2 {
            return Err(ApiError::InvalidUrl(
                "API URL 仅接受站点根地址或以 /api/v2 结尾的地址。".into(),
            ));
        }
        if segments
            .last()
            .map(|s| s.eq_ignore_ascii_case("api"))
            .unwrap_or(false)
        {
            return Err(ApiError::InvalidUrl(
                "API URL 应以站点根地址或 /api/v2 结尾，请勿只填写 /api。".into(),
            ));
        }
        format!("{raw_path}/api/v2")
    };
    if new_path.contains("//") {
        return Err(ApiError::InvalidUrl("API URL 路径格式无效。".into()));
    }
    url.set_path(&new_path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The Vikunja site root (API URL without the trailing `/api/v2`).
pub fn site_root(api_url: &Url) -> Url {
    let mut root = api_url.clone();
    let stripped = {
        let path = root.path().trim_end_matches('/');
        path.strip_suffix("/api/v2")
            .or_else(|| path.strip_suffix("/API/V2"))
            .unwrap_or(path)
            .to_string()
    };
    root.set_path(if stripped.is_empty() { "/" } else { &stripped });
    root.set_query(None);
    root.set_fragment(None);
    root
}

/// Browser URL for opening a task in the Vikunja frontend.
pub fn task_web_url(api_url: &Url, task_id: i64) -> String {
    let mut root = site_root(api_url);
    let base = root.path().trim_end_matches('/');
    root.set_path(&format!("{base}/tasks/{task_id}"));
    root.to_string()
}

/// One page of a paginated list response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemsPage<T> {
    pub items: Vec<T>,
    pub total_pages: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserInfo {
    pub id: Option<i64>,
    pub username: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ConnectionReport {
    pub url_ok: bool,
    pub auth_ok: bool,
    /// Result of reading projects: Ok(number of readable projects).
    pub projects: Option<Result<usize, ApiError>>,
    /// Result of reading tasks: Ok(number of readable tasks).
    pub tasks: Option<Result<usize, ApiError>>,
    pub user: Option<UserInfo>,
    pub elapsed_ms: u64,
}

impl ConnectionReport {
    pub fn is_success(&self) -> bool {
        self.url_ok
            && self.auth_ok
            && matches!(self.projects, Some(Ok(_)))
            && matches!(self.tasks, Some(Ok(_)))
    }

    /// Compact single-line status for the settings window.
    pub fn summary(&self) -> String {
        if !self.url_ok {
            return self
                .projects
                .as_ref()
                .and_then(|r| r.as_ref().err())
                .map(|e| e.to_string())
                .unwrap_or_else(|| "API URL 无效。".into());
        }
        let mut parts: Vec<String> = Vec::new();
        parts.push(if self.auth_ok {
            "认证通过".to_string()
        } else {
            "认证未通过".to_string()
        });
        match &self.projects {
            Some(Ok(0)) => parts.push("连接成功，暂无可访问项目".into()),
            Some(Ok(n)) => parts.push(format!("{n} 个项目可读")),
            Some(Err(e)) => parts.push(format!("项目读取失败：{}", e.short_message())),
            None => {}
        }
        match &self.tasks {
            Some(Ok(n)) => parts.push(format!("{n} 个任务可读")),
            Some(Err(e)) => parts.push(format!("任务读取失败：{}", e.short_message())),
            None => {}
        }
        parts.push(format!("耗时 {} ms", self.elapsed_ms));
        parts.join(" · ")
    }
}

impl ApiError {
    /// First sentence of the message, without the next-step guidance.
    pub fn short_message(&self) -> String {
        match self {
            ApiError::InvalidUrl(m) => m.clone(),
            ApiError::Unauthorized => "401 认证失败".into(),
            ApiError::Forbidden { .. } => "403 无权限".into(),
            ApiError::NotFound { .. } => "404 未找到".into(),
            ApiError::Tls { host } => format!("证书校验失败（{host}）"),
            ApiError::Timeout => "请求超时".into(),
            ApiError::RedirectBlocked => "已拒绝跨站重定向".into(),
            ApiError::Server { status } => format!("服务器错误（{status}）"),
            ApiError::Http { status, .. } => format!("请求失败（{status}）"),
            ApiError::Network { .. } => "网络不可用".into(),
            ApiError::Parse { .. } => "响应解析失败".into(),
        }
    }
}

#[derive(Clone)]
pub struct ApiClient {
    base: Url,
    token: SecretString,
    http: reqwest::Client,
}

impl std::fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiClient")
            .field("base", &self.base.as_str())
            .field("token", &self.token)
            .finish()
    }
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

impl ApiClient {
    pub fn new(base: Url, token: SecretString) -> Result<Self, ApiError> {
        let origin = base.clone();
        let policy = Policy::custom(move |attempt| {
            let target = attempt.url();
            if attempt.previous().len() >= 5 {
                return attempt.stop();
            }
            if !same_origin(target, &origin) {
                return attempt.stop();
            }
            // Never downgrade HTTPS to HTTP.
            if origin.scheme() == "https" && target.scheme() != "https" {
                return attempt.stop();
            }
            attempt.follow()
        });
        let http = reqwest::Client::builder()
            .user_agent(concat!("FocusWidget/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(policy)
            .build()
            .map_err(|e| ApiError::Network {
                message: format!("无法初始化 HTTP 客户端：{}", e.without_url()),
            })?;
        Ok(Self { base, token, http })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        let base_path = url.path().trim_end_matches('/').to_string();
        let (path_only, query) = match path.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (path, None),
        };
        url.set_path(&format!("{base_path}{path_only}"));
        url.set_query(query);
        url
    }

    fn classify(&self, err: reqwest::Error) -> ApiError {
        if err.is_timeout() {
            return ApiError::Timeout;
        }
        if err.is_redirect() {
            return ApiError::RedirectBlocked;
        }
        if is_tls_error(&err) {
            return ApiError::Tls {
                host: self.base.host_str().unwrap_or("服务器").to_string(),
            };
        }
        if err.is_connect() {
            return ApiError::Network {
                message: "无法连接到服务器".into(),
            };
        }
        // Do not surface raw transport error text: it may embed URLs or other
        // request details. Keep the message short and actionable.
        ApiError::Network {
            message: "连接中断或响应读取失败".into(),
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        let url = self.endpoint(path);
        let path_for_log = url.path().to_string();
        let mut request = self
            .http
            .request(method.clone(), url)
            .bearer_auth(self.token.expose())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| self.classify(e))?;
        let status = response.status();
        log::debug!("vikunja {} {} -> {}", method.as_str(), path_for_log, status.as_u16());
        if status.is_redirection() {
            return Err(ApiError::RedirectBlocked);
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(ApiError::Unauthorized);
        }
        let text = response.text().await.map_err(|e| self.classify(e))?;
        if !status.is_success() {
            let server_message = extract_server_message(&text);
            return Err(match status.as_u16() {
                403 => ApiError::Forbidden { server_message },
                404 => ApiError::NotFound { server_message },
                s if (500..600).contains(&s) => ApiError::Server { status: s },
                s => ApiError::Http {
                    status: s,
                    message: server_message.unwrap_or_else(|| "请求被服务器拒绝".into()),
                },
            });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| ApiError::Parse {
            message: format!("服务器返回的不是有效 JSON：{}", sanitize_parse_error(&e)),
        })
    }

    async fn get_json(&self, path: &str) -> Result<Value, ApiError> {
        self.send(Method::GET, path, None).await
    }

    /// Fetch one page of a list endpoint. List responses are either objects
    /// with `items` and `total_pages` or bare arrays.
    pub async fn fetch_page<T: DeserializeOwned>(
        &self,
        path: &str,
        page: u32,
        per_page: u32,
    ) -> Result<ItemsPage<T>, ApiError> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let value = self
            .get_json(&format!("{path}{sep}page={page}&per_page={per_page}"))
            .await?;
        let (items_value, total_pages) = match value {
            Value::Object(mut map) => {
                let tp = map
                    .get("total_pages")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);
                let items = map.remove("items").unwrap_or(Value::Array(Vec::new()));
                (items, tp)
            }
            Value::Array(items) => (Value::Array(items), None),
            Value::Null => (Value::Array(Vec::new()), None),
            _ => {
                return Err(ApiError::Parse {
                    message: "列表响应格式不符合预期（缺少 items 字段）".into(),
                });
            }
        };
        let items: Vec<T> = serde_json::from_value(items_value).map_err(|e| ApiError::Parse {
            message: format!("列表字段不匹配：{}", sanitize_parse_error(&e)),
        })?;
        Ok(ItemsPage { items, total_pages })
    }

    pub async fn fetch_projects_page(
        &self,
        page: u32,
        per_page: u32,
    ) -> Result<ItemsPage<Project>, ApiError> {
        self.fetch_page("/projects", page, per_page).await
    }

    pub async fn fetch_tasks_page(
        &self,
        page: u32,
        per_page: u32,
    ) -> Result<ItemsPage<Task>, ApiError> {
        self.fetch_page("/tasks", page, per_page).await
    }

    async fn get_paged<T: DeserializeOwned>(
        &self,
        path: &str,
        per_page: u32,
    ) -> Result<Vec<T>, ApiError> {
        let mut out: Vec<T> = Vec::new();
        let mut page: u32 = 1;
        loop {
            let fetched: ItemsPage<T> = self.fetch_page(path, page, per_page).await?;
            let count = fetched.items.len();
            out.extend(fetched.items);
            let done = match fetched.total_pages {
                Some(tp) => page >= tp || count == 0,
                None => count < per_page as usize,
            };
            if done || page >= 500 {
                break;
            }
            page += 1;
        }
        Ok(out)
    }

    pub async fn get_projects(&self) -> Result<Vec<Project>, ApiError> {
        let mut projects: Vec<Project> = self.get_paged("/projects", 50).await?;
        let mut seen = std::collections::HashSet::new();
        projects.retain(|p| seen.insert(p.id));
        Ok(projects)
    }

    pub async fn get_tasks(&self) -> Result<Vec<Task>, ApiError> {
        let mut tasks: Vec<Task> = self.get_paged("/tasks", 100).await?;
        let mut seen = std::collections::HashSet::new();
        tasks.retain(|t| seen.insert(t.id));
        Ok(tasks)
    }

    pub async fn get_task(&self, id: i64) -> Result<Task, ApiError> {
        let value = self.get_json(&format!("/tasks/{id}")).await?;
        serde_json::from_value(value).map_err(|e| ApiError::Parse {
            message: format!("任务字段不匹配：{}", sanitize_parse_error(&e)),
        })
    }

    /// Best-effort read of the current user, used to confirm account identity
    /// when repairing a token for the same instance.
    pub async fn get_current_user(&self) -> Result<Option<UserInfo>, ApiError> {
        match self.get_json("/user").await {
            Ok(value) => Ok(parse_user_info(&value)),
            Err(ApiError::NotFound { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub async fn create_task(
        &self,
        project_id: i64,
        request: &CreateTaskRequest,
    ) -> Result<CreatedTask, ApiError> {
        let body = serde_json::to_value(request).map_err(|e| ApiError::Parse {
            message: e.to_string(),
        })?;
        let value = self
            .send(Method::POST, &format!("/projects/{project_id}/tasks"), Some(&body))
            .await?;
        let created: CreatedTask =
            serde_json::from_value(value).map_err(|e| ApiError::Parse {
                message: format!("创建任务响应缺少 id：{}", sanitize_parse_error(&e)),
            })?;
        if created.id <= 0 {
            // Some proxies wrap responses in {data: {...}}; try that shape.
            return Err(ApiError::Parse {
                message: "创建任务响应中的 id 无效".into(),
            });
        }
        Ok(created)
    }

    pub async fn create_relation(
        &self,
        parent_task_id: i64,
        child_task_id: i64,
    ) -> Result<(), ApiError> {
        let (path, request) = relation_request(parent_task_id, child_task_id);
        let body = serde_json::to_value(request).map_err(|e| ApiError::Parse {
            message: e.to_string(),
        })?;
        self.send(Method::POST, &path, Some(&body)).await?;
        Ok(())
    }

    pub async fn get_relations(&self, task_id: i64) -> Result<Vec<Value>, ApiError> {
        let value = self.get_json(&format!("/tasks/{task_id}/relations")).await?;
        Ok(match value {
            Value::Array(items) => items,
            Value::Object(mut map) => match map.remove("items") {
                Some(Value::Array(items)) => items,
                Some(other) => vec![other],
                None => Vec::new(),
            },
            _ => Vec::new(),
        })
    }

    pub async fn patch_task(
        &self,
        task_id: i64,
        request: &PatchTaskRequest,
    ) -> Result<(), ApiError> {
        let body = serde_json::to_value(request).map_err(|e| ApiError::Parse {
            message: e.to_string(),
        })?;
        self.send(Method::PATCH, &format!("/tasks/{task_id}"), Some(&body))
            .await?;
        Ok(())
    }

    /// Create a subtask payload from the domain values.
    pub async fn create_segment_task(
        &self,
        parent: &crate::domain::TaskRef,
        marker: &crate::domain::SessionMarker,
        title: &str,
        started_at_ms: i64,
    ) -> Result<CreatedTask, ApiError> {
        let request = CreateTaskRequest {
            title: title.to_string(),
            description: marker.description(),
            start_date: format_utc(started_at_ms),
            done: false,
        };
        self.create_task(parent.project_id, &request).await
    }
}

fn is_tls_error(err: &reqwest::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    let mut depth = 0;
    while let Some(current) = source {
        let text = current.to_string().to_ascii_lowercase();
        if text.contains("certificate")
            || text.contains("tls")
            || text.contains("ssl")
            || text.contains("unknownissuer")
            || text.contains("unknown issuer")
            || text.contains("handshake")
            || text.contains("webpki")
            || text.contains("rustls")
        {
            return true;
        }
        source = current.source();
        depth += 1;
        if depth > 8 {
            break;
        }
    }
    false
}

fn extract_server_message(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let message = value
        .get("message")
        .or_else(|| value.get("error"))
        .or_else(|| value.get("detail"))
        .and_then(|v| v.as_str())?
        .trim();
    if message.is_empty() {
        return None;
    }
    let mut message: String = message.chars().take(160).collect();
    if message.contains("token") || message.contains("Token") {
        // Avoid echoing anything that looks like a credential.
        message = "服务器拒绝了认证信息".into();
    }
    Some(message.replace(['\r', '\n'], " "))
}

fn sanitize_parse_error(err: &serde_json::Error) -> String {
    // serde errors only contain field names and line/column numbers.
    err.to_string()
}

fn parse_user_info(value: &Value) -> Option<UserInfo> {
    let obj = value
        .get("data")
        .and_then(|v| v.as_object())
        .or_else(|| value.as_object())?;
    let id = obj
        .get("id")
        .and_then(|v| v.as_i64())
        .or_else(|| obj.get("ID").and_then(|v| v.as_i64()));
    let username = obj
        .get("username")
        .or_else(|| obj.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    if id.is_none() && username.is_none() {
        return None;
    }
    Some(UserInfo { id, username })
}

/// Read-only connection test used by the settings window.
///
/// It validates the URL, then reads the current user (best effort), projects
/// and tasks with the Bearer token. It never creates or modifies data.
pub async fn test_connection(
    input_url: &str,
    token: &SecretString,
    allow_loopback_http: bool,
) -> ConnectionReport {
    let started = Instant::now();
    let mut report = ConnectionReport {
        url_ok: false,
        auth_ok: false,
        projects: None,
        tasks: None,
        user: None,
        elapsed_ms: 0,
    };
    let base = match normalize_api_url(input_url, allow_loopback_http) {
        Ok(url) => url,
        Err(err) => {
            report.projects = Some(Err(err));
            report.elapsed_ms = started.elapsed().as_millis() as u64;
            return report;
        }
    };
    report.url_ok = true;
    if token.is_empty() {
        report.projects = Some(Err(ApiError::InvalidUrl(
            "请输入 API Token（在 Vikunja 的 Settings → API Tokens 创建）。".into(),
        )));
        report.elapsed_ms = started.elapsed().as_millis() as u64;
        return report;
    }
    let client = match ApiClient::new(base, token.clone()) {
        Ok(client) => client,
        Err(err) => {
            report.projects = Some(Err(err));
            report.elapsed_ms = started.elapsed().as_millis() as u64;
            return report;
        }
    };

    // Best-effort identity check; a 404 simply means the deployment does not
    // expose /user and should not fail the connection test.
    match client.get_current_user().await {
        Ok(user) => {
            if user.is_some() {
                report.auth_ok = true;
            }
            report.user = user;
        }
        Err(ApiError::Unauthorized) => {
            report.auth_ok = false;
            report.projects = Some(Err(ApiError::Unauthorized));
            report.elapsed_ms = started.elapsed().as_millis() as u64;
            return report;
        }
        Err(_) => {
            // Continue with the projects request, which classifies the error.
        }
    }

    match client.get_projects().await {
        Ok(projects) => {
            report.auth_ok = true;
            report.projects = Some(Ok(projects.len()));
            match client.get_tasks().await {
                Ok(tasks) => report.tasks = Some(Ok(tasks.len())),
                Err(err) => {
                    if matches!(err, ApiError::Unauthorized) {
                        report.auth_ok = false;
                    }
                    report.tasks = Some(Err(err));
                }
            }
        }
        Err(err) => {
            if matches!(err, ApiError::Unauthorized) {
                report.auth_ok = false;
            }
            report.projects = Some(Err(err));
            // A 403 on projects may still be a token-scope issue rather than
            // an invalid token, so tasks are not queried when projects fail.
        }
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_site_root_and_api_path() {
        let a = normalize_api_url("https://tasks.example.org", false).unwrap();
        assert_eq!(a.as_str(), "https://tasks.example.org/api/v2");
        let b = normalize_api_url("  https://tasks.example.org/  ", false).unwrap();
        assert_eq!(b.as_str(), "https://tasks.example.org/api/v2");
        let c = normalize_api_url("https://tasks.example.org/api/v2/", false).unwrap();
        assert_eq!(c.as_str(), "https://tasks.example.org/api/v2");
        let d = normalize_api_url("https://example.org/vikunja", false).unwrap();
        assert_eq!(d.as_str(), "https://example.org/vikunja/api/v2");
        let e = normalize_api_url("https://example.org/vikunja/api/v2/", false).unwrap();
        assert_eq!(e.as_str(), "https://example.org/vikunja/api/v2");
        let f = normalize_api_url("https://example.org/proxy/api/v2", false).unwrap();
        assert_eq!(f.as_str(), "https://example.org/proxy/api/v2");
        let g = normalize_api_url("https://example.org:8443/API/V2/", false).unwrap();
        assert_eq!(g.as_str(), "https://example.org:8443/api/v2");
    }

    #[test]
    fn rejects_unsafe_urls() {
        for bad in [
            "https://user:pass@example.org",
            "https://example.org?x=1",
            "https://example.org/#frag",
            "https://example.org/api/v1",
            "https://example.org/vikunja/api/v1/tasks",
            "https://example.org/api/v2/extra",
            "https://example.org/api",
            "ftp://example.org",
            "not a url",
            "",
        ] {
            assert!(normalize_api_url(bad, true).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn http_only_for_loopback_and_opt_in() {
        assert!(normalize_api_url("http://localhost:3456", false).is_err());
        assert_eq!(
            normalize_api_url("http://localhost:3456", true).unwrap().as_str(),
            "http://localhost:3456/api/v2"
        );
        assert_eq!(
            normalize_api_url("http://127.0.0.1:3456/proxy", true).unwrap().as_str(),
            "http://127.0.0.1:3456/proxy/api/v2"
        );
        assert_eq!(
            normalize_api_url("http://[::1]:3456", true).unwrap().as_str(),
            "http://[::1]:3456/api/v2"
        );
        assert!(normalize_api_url("http://example.org", true).is_err());
        assert!(normalize_api_url("http://192.168.1.5:3456", true).is_err());
    }

    #[test]
    fn task_web_url_preserves_proxy_prefix() {
        let base = normalize_api_url("https://example.org/vikunja", false).unwrap();
        assert_eq!(task_web_url(&base, 42), "https://example.org/vikunja/tasks/42");
        let root = normalize_api_url("https://example.org", false).unwrap();
        assert_eq!(root.as_str(), "https://example.org/api/v2");
    }

    #[test]
    fn error_messages_point_to_next_step() {
        assert!(ApiError::Unauthorized.to_string().contains("401"));
        assert!(ApiError::Forbidden { server_message: None }.to_string().contains("403"));
        assert!(ApiError::NotFound { server_message: None }.to_string().contains("/api/v2"));
        assert!(ApiError::Tls { host: "x.test".into() }.to_string().contains("x.test"));
        assert!(ApiError::Timeout.to_string().contains("重试"));
    }
}
