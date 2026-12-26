//! RunlyServer's standalone waitlist profile. No billing DB or service role key.
mod downloads;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use uuid::Uuid;

type Shared = Arc<App>;
type Result<T> = std::result::Result<T, Problem>;
const COOKIE: &str = "__Host-runly-waitlist";
const MAX_SESSIONS: usize = 20000;
const HOUR: Duration = Duration::from_secs(3600);
const POLICY: &str = "2026-12-25";

struct Session {
    token: String,
    expires: Instant,
    name: String,
    invite: String,
}

struct App {
    downloads: downloads::Catalog,
    http: Client,
    base: String,
    key: String,
    origin: String,
    sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
    rates: Mutex<HashMap<String, (Instant, u32)>>,
    state: AsyncMutex<Option<(Instant, Value)>>,
    slots: Semaphore,
}

struct Problem(StatusCode, &'static str);
const INVALID: Problem = Problem(StatusCode::BAD_REQUEST, "invalid");
const UNAUTH: Problem = Problem(StatusCode::UNAUTHORIZED, "session");
const DENIED: Problem = Problem(StatusCode::FORBIDDEN, "denied");
const LIMITED: Problem = Problem(StatusCode::TOO_MANY_REQUESTS, "slow_down");
const OFFLINE: Problem = Problem(StatusCode::SERVICE_UNAVAILABLE, "unavailable");

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

fn session_id(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == COOKIE).then(|| Uuid::parse_str(v).ok()).flatten()
        })
}

fn with_cookie(id: Option<Uuid>, seconds: u64) -> Response {
    let value = id.map(|s| s.to_string()).unwrap_or_default();
    let cookie =
        format!("{COOKIE}={value}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={seconds}");
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok":true}))).into_response()
}

impl App {
    fn limit(&self, key: String, count: u32, period: Duration) -> Result<()> {
        let mut rates = self.rates.lock().unwrap();
        if rates.len() >= 50000 && !rates.contains_key(&key) {
            return Err(LIMITED);
        }
        let now = Instant::now();
        let item = rates.entry(key).or_insert((now + period, 0));
        if item.0 <= now {
            *item = (now + period, 0);
        }
        if item.1 >= count {
            return Err(LIMITED);
        }
        item.1 += 1;
        Ok(())
    }
    fn session(&self, id: Option<Uuid>) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(&id?)
            .filter(|s| s.expires > Instant::now())
            .cloned()
    }
    fn post(&self, path: &str, body: Value) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .header("apikey", &self.key)
            .json(&body)
    }
    async fn rpc(&self, session: &Session, name: &'static str, body: Value) -> Result<Value> {
        upstream(
            self.post(&format!("/rest/v1/rpc/waitlist_{name}"), body)
                .bearer_auth(&session.token),
        )
        .await
    }
    async fn current(&self) -> Result<Value> {
        let mut cache = self.state.lock().await;
        if let Some((at, data)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(2) {
                return Ok(data.clone());
            }
        }
        let rows = upstream(
            self.http
                .get(format!(
                    "{}/rest/v1/waitlist_state?select=active,joined,access_revision&limit=1",
                    self.base
                ))
                .header("apikey", &self.key),
        )
        .await?;
        let row = &rows[0];
        let data = json!({"active":row["active"].as_bool().ok_or(OFFLINE)?,
            "joined":row["joined"].as_u64().ok_or(OFFLINE)?,
            "revision":row["access_revision"].as_u64().ok_or(OFFLINE)?});
        *cache = Some((Instant::now(), data.clone()));
        Ok(data)
    }
}

// Never surface provider response bodies, auth tokens or network errors to visitors.
async fn upstream(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await.map_err(|_| OFFLINE)?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(LIMITED);
    }
    if status.is_server_error() {
        return Err(OFFLINE);
    }
    let bytes = response.bytes().await.map_err(|_| OFFLINE)?;
    if status.is_success() && bytes.is_empty() {
        return Ok(Value::Null);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| OFFLINE)?;
    if status.is_success() {
        return Ok(value);
    }
    Err(
        match value["error_code"].as_str().or(value["code"].as_str()) {
            Some("otp_expired" | "otp_disabled" | "invalid_otp") => {
                Problem(StatusCode::BAD_REQUEST, "code")
            }
            Some("email_address_invalid" | "validation_failed") => {
                Problem(StatusCode::BAD_REQUEST, "email")
            }
            Some("42501") => DENIED,
            Some("22023") => INVALID,
            _ if status == StatusCode::UNAUTHORIZED => UNAUTH,
            _ if status == StatusCode::FORBIDDEN => DENIED,
            _ => OFFLINE,
        },
    )
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    State,

    Pending,
    SignOut,
    SendCode {
        email: String,
        name: Option<String>,
        invite: Option<String>,
    },
    CheckCode {
        email: String,
        code: String,
    },
    Me,
    Join {
        name: String,
        version: String,
        invite: String,
    },
    Rename {
        name: String,
    },
    Leave,
    Overview,
    People {
        find: String,
        show: String,
        skip: u32,
    },
    SetAccess {
        numbers: Vec<u64>,
        approve: bool,
    },
    LetInNext {
        amount: u16,
    },
    SetActive {
        active: bool,
        send: bool,
    },
    RetryMail,
    Deliver,
}

fn valid_name(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    !name.is_empty()
        && name.chars().count() <= 60
        && !name.chars().any(|c| c.is_control() || "<>@".contains(c))
        && !["http:", "https:", "www."].iter().any(|s| name.contains(s))
}
fn email_address(email: &str) -> Result<String> {
    let value = email.trim().to_lowercase();
    let (local, host) = value.split_once('@').ok_or(INVALID)?;
    if value.len() > 254
        || local.is_empty()
        || host.contains('@')
        || !host.contains('.')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(INVALID);
    }
    Ok(value)
}

async fn handle(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Result<Response> {
    // Caddy supplies the single client address. No CORS routes or cross-site forms.
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(app.origin.as_str())
        || headers
            .get("x-runly-request")
            .is_none_or(|v| v != "waitlist")
        || headers
            .get("sec-fetch-site")
            .is_some_and(|v| v != "same-origin")
    {
        return Err(DENIED);
    }
    let _permit = app.slots.try_acquire().map_err(|_| LIMITED)?;
    let ip = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok()?.parse::<IpAddr>().ok())
        .ok_or(DENIED)?;
    app.limit(format!("request:{ip}"), 240, Duration::from_secs(60))?;
    let id = session_id(&headers);
    let user = app.session(id);
    use Action::*;
    let data = match action {
        State => {
            let mut current = app.current().await?;
            current["signedIn"] = json!(user.is_some());
            current
        }

        SendCode {
            email,
            name,
            invite,
        } => {
            let email = email_address(&email)?;
            if name.as_deref().is_some_and(|n| !valid_name(n))
                || invite.as_ref().is_some_and(|s| s.len() > 160)
            {
                return Err(INVALID);
            }
            app.limit(format!("send:{ip}"), 30, HOUR)?;
            app.limit(format!("send-mail:{email}"), 1, Duration::from_secs(60))?;
            app.limit(format!("hour-mail:{email}"), 5, HOUR)?;
            let metadata = match name {
                Some(n) => json!({"waitlist_name":n,"waitlist_invite":invite}),
                None => json!({}),
            };
            upstream(app.post(
                "/auth/v1/otp",
                json!({"email":email,"create_user":true,"data":metadata}),
            ))
            .await?;
            Value::Null
        }
        CheckCode { email, code } => {
            let email = email_address(&email)?;
            if !(6..=10).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err(INVALID);
            }
            app.limit(format!("verify:{ip}"), 60, Duration::from_secs(600))?;
            app.limit(format!("verify-mail:{email}"), 8, Duration::from_secs(600))?;
            let auth = upstream(app.post(
                "/auth/v1/verify",
                json!({"email":email,"token":code,"type":"email"}),
            ))
            .await?;
            let seconds = auth["expires_in"]
                .as_u64()
                .ok_or(OFFLINE)?
                .min(3600)
                .saturating_sub(15);
            if seconds == 0 {
                return Err(OFFLINE);
            }
            let meta = &auth["user"]["user_metadata"];
            let session = crate::Session {
                token: auth["access_token"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(OFFLINE)?
                    .into(),
                expires: Instant::now() + Duration::from_secs(seconds),
                name: meta["waitlist_name"]
                    .as_str()
                    .filter(|n| valid_name(n))
                    .unwrap_or("")
                    .into(),
                invite: meta["waitlist_invite"]
                    .as_str()
                    .filter(|s| s.len() <= 160)
                    .unwrap_or("")
                    .into(),
            };
            let mut sessions = app.sessions.lock().unwrap();
            if let Some(old) = id {
                sessions.remove(&old);
            }
            if sessions.len() >= MAX_SESSIONS {
                return Err(OFFLINE);
            }
            let fresh = Uuid::new_v4();
            sessions.insert(fresh, Arc::new(session));
            return Ok(with_cookie(Some(fresh), seconds));
        }
        SignOut => {
            if let Some(old) = id {
                app.sessions.lock().unwrap().remove(&old);
            }
            if let Some(session) = user {
                let _ = app
                    .post("/auth/v1/logout?scope=local", json!({}))
                    .bearer_auth(&session.token)
                    .send()
                    .await;
            }
            return Ok(with_cookie(None, 0));
        }
        other => {
            let who = user.ok_or(UNAUTH)?;
            match other {
                Pending => json!({"name":who.name,"invite":who.invite}),
                Me => app.rpc(&who, "me", json!({})).await?,
                Join {
                    name,
                    version,
                    invite,
                } if valid_name(&name) && version == POLICY && invite.len() <= 160 => {
                    app.rpc(
                        &who,
                        "join",
                        json!({"display_name":name,"agreed_version":version,"invite":invite}),
                    )
                    .await?
                }
                Rename { name } if valid_name(&name) => {
                    app.rpc(&who, "rename", json!({"display_name":name}))
                        .await?
                }
                Leave => app.rpc(&who, "leave", json!({})).await?,
                Join { .. } | Rename { .. } => return Err(INVALID),
                admin => {
                    if app.rpc(&who, "is_admin", json!({})).await? != true {
                        return Err(DENIED);
                    }
                    let (name, args) = match admin {
                        Overview => ("admin_overview", json!({})),
                        People { find, show, skip }
                            if find.len() <= 512
                                && matches!(show.as_str(), "all" | "approved" | "waiting") =>
                        {
                            ("admin_people", json!({"find":find,"show":show,"skip":skip}))
                        }
                        SetAccess { numbers, approve } if (1..=500).contains(&numbers.len()) => {
                            ("admin_access", json!({"numbers":numbers,"approve":approve}))
                        }
                        LetInNext { amount } if (1..=500).contains(&amount) => {
                            ("admin_next", json!({"amount":amount}))
                        }
                        SetActive { active, send } => {
                            ("admin_switch", json!({"turn_on":active,"send_launch":send}))
                        }
                        RetryMail => ("admin_retry_mail", json!({})),
                        Deliver => {
                            let result = upstream(
                                app.post("/functions/v1/waitlist-mail", json!({}))
                                    .bearer_auth(&who.token),
                            )
                            .await?;
                            if result["problem"] == true {
                                return Err(OFFLINE);
                            }
                            return Ok(Json(json!({"sent":result["sent"].as_u64().ok_or(OFFLINE)?,"more":result["more"].as_bool().ok_or(OFFLINE)?})).into_response());
                        }
                        _ => return Err(INVALID),
                    };
                    app.rpc(&who, name, args).await?
                }
            }
        }
    };
    Ok(Json(data).into_response())
}

fn router(app: Shared) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/downloads", get(downloads::desktop))
        .route("/v1/downloads/local", get(downloads::local))
        .route("/v1/waitlist", post(handle))
        .layer(DefaultBodyLimit::max(16384))
        .layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let mut response = next.run(request).await;
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
        .with_state(app)
}

#[tokio::main]
async fn main() {
    let base = env::var("SUPABASE_URL").expect("SUPABASE_URL");
    let key = env::var("SUPABASE_PUBLISHABLE_KEY").expect("SUPABASE_PUBLISHABLE_KEY");
    let origin = env::var("RUNLY_ORIGIN").unwrap_or_else(|_| "https://runly-ai.xyz".into());
    let url = reqwest::Url::parse(&base).expect("Invalid Supabase URL");
    let local = cfg!(debug_assertions)
        && url.host_str() == Some("127.0.0.1")
        && origin.starts_with("http://127.0.0.1:");
    assert!(
        local
            || (url.scheme() == "https"
                && url.host_str().is_some_and(|h| h.ends_with(".supabase.co"))
                && url.origin().ascii_serialization() == base
                && key.starts_with("sb_publishable_")
                && origin == "https://runly-ai.xyz"),
        "Invalid waitlist configuration"
    );
    let app = Arc::new(App {
        downloads: downloads::Catalog::parse(
            &env::var("RUNLY_DOWNLOADS_JSON").unwrap_or_else(|_| "[]".into()),
        )
        .expect("Invalid RUNLY_DOWNLOADS_JSON"),
        http: Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(4))
            .build()
            .unwrap(),
        base,
        key,
        origin,
        sessions: Mutex::new(HashMap::new()),
        rates: Mutex::new(HashMap::new()),
        state: AsyncMutex::new(None),
        slots: Semaphore::new(128),
    });
    let cleanup = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let now = Instant::now();
            cleanup
                .sessions
                .lock()
                .unwrap()
                .retain(|_, s| s.expires > now);
            cleanup.rates.lock().unwrap().retain(|_, v| v.0 > now);
        }
    });
    let port = env::var("RUNLY_WAITLIST_PORT")
        .unwrap_or_else(|_| "8787".into())
        .parse::<u16>()
        .unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    println!(
        "RunlyServer listening on {}",
        listener.local_addr().unwrap()
    );
    axum::serve(listener, router(app)).await.unwrap();
}
