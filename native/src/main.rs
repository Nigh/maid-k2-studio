mod cache;
mod en;
mod engine;
mod ja;
mod zh;

use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use cache::{Cache, Speech};
use engine::Engine;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, mpsc};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::io::ReaderStream;

const VOICE: &str = "maid-k2-3481";
const NDJSON: &str = "application/x-ndjson";
struct Studio {
    admin: Mutex<[u8; 32]>,
    cache: Mutex<Cache>,
    engine: Arc<tokio::sync::Mutex<Engine>>,
    slots: Arc<Semaphore>,
}
type App = Arc<Studio>;
struct Failure(StatusCode, String);
impl Failure {
    fn bad(msg: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    fn missing(msg: &str) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(err: E) -> Self {
        eprintln!("{}", err.into());
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "服务内部错误，请查看容器日志。".into(),
        )
    }
}
type Api<T> = Result<T, Failure>;

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}
fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}
const ADMIN_FILE: &str = "/data/admin.token";

fn save_admin(token: &str) -> std::io::Result<()> {
    let tmp = format!("/data/.admin-{}", secret());
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = writeln!(file, "{token}")
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&tmp, ADMIN_FILE));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn load_admin() -> Result<[u8; 32]> {
    if !std::path::Path::new(ADMIN_FILE).try_exists()? {
        save_admin(&format!("admin_{}", secret()))?;
    }
    let value = fs::read_to_string(ADMIN_FILE)?;
    let value = value.trim();
    ensure!(
        value.len() >= 12 && value.is_ascii(),
        "管理员密钥文件损坏。"
    );
    Ok(digest(value))
}

// Bind sessions to the current login token, including changes made while offline.
fn session_digest(admin: &[u8; 32], key: &str) -> [u8; 32] {
    Sha256::new().chain_update(admin).chain_update(key).finalize().into()
}

fn session_key(headers: &HeaderMap) -> Option<&str> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .find_map(|s| s.trim().strip_prefix("k2_session="))
}

async fn login(
    State(app): State<App>,
    Extension(admin): Extension<[u8; 32]>,
    headers: HeaderMap,
) -> Api<Response> {
    let key = secret();
    let cache = app.cache.lock().unwrap();
    cache.db.execute("DELETE FROM sessions WHERE expires<=unixepoch()", [])?;
    cache.db.execute(
        "INSERT INTO sessions VALUES(?,unixepoch()+2592000)",
        [session_digest(&admin, &key)],
    )?;
    let secure = if headers.get("x-forwarded-proto").is_some_and(|v| v == "https") {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!("k2_session={key}; Path=/api/; Max-Age=2592000; HttpOnly; SameSite=Strict{secure}");
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

async fn logout(
    State(app): State<App>,
    Extension(admin): Extension<[u8; 32]>,
    headers: HeaderMap,
) -> Api<Response> {
    if let Some(key) = session_key(&headers) {
        app.cache.lock().unwrap().db.execute(
            "DELETE FROM sessions WHERE digest=?", [session_digest(&admin, key)],
        )?;
    }
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE,
        "k2_session=; Path=/api/; Max-Age=0; HttpOnly; SameSite=Strict")]).into_response())
}

async fn authorize(State(app): State<App>, mut req: Request, next: Next) -> Api<Response> {
    let invalid = || {
        Failure(
            StatusCode::UNAUTHORIZED,
            "请提供有效的 Bearer Token。".into(),
        )
    };
    let auth = req.headers().get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok()).ok_or_else(invalid)?;
    // Never accept ambient cookies alone: cross-origin forms cannot set Authorization.
    if auth == "Session" {
        if req.uri().path() == "/api/session" && req.method() == "POST" {
            return Err(invalid());
        }
        let key = session_key(req.headers()).ok_or_else(invalid)?;
        let admin = *app.admin.lock().unwrap();
        if !app.cache.lock().unwrap().db.prepare_cached(
            "SELECT 1 FROM sessions WHERE digest=? AND expires>unixepoch()",
        )?.exists([session_digest(&admin, key)])? {
            return Err(invalid());
        }
        req.extensions_mut().insert(admin);
        req.extensions_mut().insert(String::from("admin"));
        return Ok(next.run(req).await);
    }
    let (scheme, token) = auth.split_once(' ').ok_or_else(invalid)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(invalid());
    }
    let hash = digest(token);
    let scope = if bool::from(app.admin.lock().unwrap().ct_eq(&hash)) {
        req.extensions_mut().insert(hash);
        String::from("admin")
    } else {
        let id: String = app
            .cache
            .lock()
            .unwrap()
            .db
            .query_row(
                "SELECT id FROM tokens WHERE digest=?",
                [hash.as_slice()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(invalid)?;
        if !matches!(req.uri().path(), "/api/voices" | "/api/tts") {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                "此操作需要管理员 Token。".into(),
            ));
        }
        id
    };
    req.extensions_mut().insert(scope);
    Ok(next.run(req).await)
}
async fn security(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    if r.status() == StatusCode::UNAUTHORIZED {
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
    }
    for (header, value) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("permissions-policy", "microphone=(), camera=()"),
        (
            "content-security-policy",
            "default-src 'self'; media-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        ),
    ] {
        r.headers_mut().insert(header, value.parse().unwrap());
    }
    r
}
fn payload(headers: &HeaderMap, bytes: &[u8]) -> Api<Value> {
    let invalid = || Failure::bad("请求体必须为 JSON 或表单。");
    match headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
    {
        Some("application/json") => serde_json::from_slice(bytes).map_err(|_| invalid()),
        Some("application/x-www-form-urlencoded") => {
            serde_urlencoded::from_bytes(bytes).map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}
fn field<'a>(body: &'a Value, key: &str, limit: usize, default: &'a str) -> Api<&'a str> {
    let value = body.get(key).map_or(default, |v| v.as_str().unwrap_or(""));
    if value.trim().is_empty() || value.contains('\0') || value.chars().count() > limit {
        return Err(Failure::bad(&format!("{key} 必须为 1–{limit} 个字符。")));
    }
    Ok(value.trim())
}
async fn change_admin_token(
    State(app): State<App>,
    Extension(authenticated): Extension<[u8; 32]>,
    Json(body): Json<Value>,
) -> Api<StatusCode> {
    let current = body["current"].as_str().unwrap_or_default();
    if !bool::from(digest(current).ct_eq(&authenticated)) {
        return Err(Failure(
            StatusCode::FORBIDDEN,
            "当前登录 Token 不正确。".into(),
        ));
    }
    let new = body["new"].as_str().unwrap_or_default();
    if !(12..=128).contains(&new.len()) || !new.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Failure::bad(
            "新 Token 必须为 12–128 个可见 ASCII 字符，不能包含空格。",
        ));
    }
    let next = digest(new);
    if new.starts_with("tts_") || bool::from(next.ct_eq(&authenticated)) {
        return Err(Failure::bad(
            "新 Token 不能与当前 Token 相同，也不能以 tts_ 开头。",
        ));
    }
    let mut admin = app.admin.lock().unwrap();
    if !bool::from(admin.ct_eq(&authenticated)) {
        return Err(Failure(
            StatusCode::UNAUTHORIZED,
            "登录 Token 已更改，请重新登录。".into(),
        ));
    }
    let mut cache = app.cache.lock().unwrap();
    let tx = cache.db.transaction()?;
    tx.execute("DELETE FROM sessions", [])?;
    save_admin(new)?;
    *admin = next;
    tx.commit()?;
    Ok(StatusCode::NO_CONTENT)
}

async fn tokens(State(app): State<App>) -> Api<Json<Vec<Value>>> {
    let cache = app.cache.lock().unwrap();
    let mut stmt = cache
        .db
        .prepare("SELECT id,name,prefix,created_at FROM tokens ORDER BY rowid DESC")?;
    Ok(Json(stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"prefix":r.get::<_,String>(2)?,"created_at":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<_>>()?))
}
async fn create_token(State(app): State<App>, headers: HeaderMap, bytes: Bytes) -> Api<Response> {
    let body = payload(&headers, &bytes)?;
    let name = field(&body, "name", 48, "")?;
    let token = format!("tts_{}", secret());
    let id = secret();
    app.cache.lock().unwrap().db.execute(
        "INSERT INTO tokens(id,name,digest,prefix) VALUES(?,?,?,?)",
        params![id, name, digest(&token).as_slice(), &token[..12]],
    )?;
    Ok((StatusCode::CREATED, Json(json!({"id":id,"token":token}))).into_response())
}
async fn revoke(State(app): State<App>, Path(id): Path<String>) -> Api<StatusCode> {
    if !app.cache.lock().unwrap().revoke(&id)? {
        return Err(Failure::missing("Token 不存在。"));
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn history(
    State(app): State<App>,
    Query(q): Query<HashMap<String, usize>>,
) -> Api<Json<Value>> {
    let limit = q.get("limit").copied().unwrap_or(30).clamp(1, 5000);
    Ok(Json(app.cache.lock().unwrap().history(limit)?))
}
fn wav(file: File, id: Option<i64>) -> Api<Response> {
    let size = file.metadata()?.len();
    let mut r = Response::builder()
        .header(header::CONTENT_TYPE, "audio/wav")
        .header(header::CONTENT_LENGTH, size);
    if let Some(id) = id {
        r = r.header("X-Speech-Id", id);
    }
    Ok(r.body(Body::from_stream(ReaderStream::new(
        tokio::fs::File::from_std(file),
    )))?)
}
async fn replay(
    State(app): State<App>,
    Path(id): Path<i64>,
    method: axum::http::Method,
) -> Api<Response> {
    let file = app
        .cache
        .lock()
        .unwrap()
        .replay(id, method == axum::http::Method::POST)?
        .ok_or_else(|| Failure::missing("合成结果不存在或已过期。"))?;
    wav(file, Some(id))
}

type Stream = mpsc::UnboundedSender<Result<String, std::io::Error>>;
async fn synthesize(
    State(app): State<App>,
    Extension(scope): Extension<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> Api<Response> {
    let body = payload(&headers, &bytes)?;
    let text = field(&body, "text", 300, "")?;
    if field(&body, "voice", 48, VOICE)? != VOICE {
        return Err(Failure::missing("音色不存在。"));
    }
    let language = field(&body, "language", 8, "zh")?;
    if !matches!(language, "zh" | "en" | "ja") {
        return Err(Failure::bad("不支持该语言。"));
    }
    let studio = uri.path() == "/api/speech";
    let key = Speech {
        scope: if studio { "studio".into() } else { scope },
        language: language.into(),
        text: text.into(),
    };
    if let Some((id, file)) = app.cache.lock().unwrap().hit(&key)? {
        return wav(file, studio.then_some(id));
    }
    let permit = app.slots.clone().try_acquire_owned().map_err(|_| {
        Failure(
            StatusCode::TOO_MANY_REQUESTS,
            "合成队列已满，请稍后重试。".into(),
        )
    })?;
    let mut engine = app.engine.clone().lock_owned().await;
    if let Some((id, file)) = app.cache.lock().unwrap().hit(&key)? {
        return wav(file, studio.then_some(id));
    }
    let run = move |stream: Option<&Stream>| -> Api<(i64, Vec<u8>)> {
        let _permit = permit;
        let audio = engine
            .synthesize(&key.language, &key.text, |chunk| {
                if let Some(tx) = stream {
                    tx.send(Ok(format!("{{\"pcm\":\"{}\"}}\n", STANDARD.encode(chunk))))
                        .context("客户端已断开。")?;
                }
                Ok(())
            })
            .map_err(|e| Failure::bad(&e.to_string()))?;
        let id = app.cache.lock().unwrap().store(&key, &audio)?;
        Ok((id, audio))
    };
    if studio && headers.get(header::ACCEPT).is_some_and(|h| h == NDJSON) {
        // A request produces at most 30 s of PCM. Never block the engine on socket backpressure.
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::task::spawn_blocking(move || {
            let event = match run(Some(&tx)) {
                Ok((id, _)) => json!({"done":id}),
                Err(e) => json!({"error":e.1}),
            };
            let _ = tx.send(Ok(format!("{event}\n")));
        });
        return Ok((
            [(header::CONTENT_TYPE, NDJSON)],
            Body::from_stream(UnboundedReceiverStream::new(rx)),
        )
            .into_response());
    }
    let (id, audio) = tokio::task::spawn_blocking(move || run(None)).await??;
    let mut r = Response::builder().header(header::CONTENT_TYPE, "audio/wav");
    if studio {
        r = r.header("X-Speech-Id", id);
    }
    Ok(r.body(Body::from(audio))?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cache = Cache::open("/data".as_ref())?;
    let app = Arc::new(Studio {
        admin: Mutex::new(load_admin()?),
        cache: Mutex::new(cache),
        engine: Arc::new(tokio::sync::Mutex::new(Engine::new("/models".as_ref())?)),
        slots: Arc::new(Semaphore::new(8)),
    });
    let cleanup = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Err(err) = cleanup.cache.lock().unwrap().purge(cache::now()) {
                eprintln!("缓存清理失败: {err}");
            }
        }
    });
    let router = Router::new()
        .route("/api/voices",get(async || Json(json!([{"id":VOICE,"name":"K2-3481","language":"zh","languages":["zh","en","ja"],"builtin":true}]))))
        .route("/api/session", post(login).delete(logout))
        .route("/api/admin/token", put(change_admin_token))
        .route("/api/tokens",get(tokens).post(create_token)).route("/api/tokens/{id}",delete(revoke))
        .route("/api/tts",post(synthesize)).route("/api/speech",post(synthesize))
        .route("/api/history",get(history)).route("/api/history/{id}/play",post(replay)).route("/api/history/{id}/wav",get(replay))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize))
        .route("/health",get(async || Json(json!({"status":"ok"}))))
        .route("/",get(async || Html(include_str!("../../templates/index.html"))))
        .route("/static/app.js",get(async || ([(header::CONTENT_TYPE,"text/javascript")],include_str!("../../static/app.js"))))
        .route("/static/style.css",get(async || ([(header::CONTENT_TYPE,"text/css")],include_str!("../../static/style.css"))))
        .route("/static/mark.svg",get(async || ([(header::CONTENT_TYPE,"image/svg+xml")],include_str!("../../static/mark.svg"))))
        .route("/static/k2.webp",get(async || ([(header::CONTENT_TYPE,"image/webp")],include_bytes!("../../static/k2.webp").as_slice())))
        .layer(DefaultBodyLimit::max(16384)).layer(middleware::from_fn(security)).with_state(app);
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8000").await?;
    eprintln!("K2 Studio ready: zh/en/ja, CPU, 24 kHz");
    axum::serve(listener, router).await?;
    Ok(())
}
