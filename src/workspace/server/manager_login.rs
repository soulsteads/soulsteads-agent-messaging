use super::{App, SocketPath, exact_header, wait_for_stop};
use crate::workspace::login::AttemptError;
use anyhow::{Context, Result, ensure};
use axum::{
    Form, Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::watch,
};

const ISSUE: &str = "/workspace/login/manager/issue";
pub(super) const REDEEM: &str = "/workspace/login/manager/redeem";

pub(super) struct SameUserListener {
    inner: UnixListener,
    uid: u32,
}

impl axum::serve::Listener for SameUserListener {
    type Io = UnixStream;
    type Addr = tokio::net::unix::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let connection = axum::serve::Listener::accept(&mut self.inner).await;
            if connection
                .0
                .peer_cred()
                .is_ok_and(|peer| peer.uid() == self.uid)
            {
                return connection;
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

pub(super) fn bind(path: PathBuf) -> Result<(SameUserListener, SocketPath)> {
    // The validated Workspace directory is owner-only with trusted ancestry.
    // Do not unlink an existing path, including a stale socket.
    let listener =
        UnixListener::bind(&path).context("Cannot bind Workspace Manager login socket")?;
    let metadata = fs::symlink_metadata(&path)?;
    // SAFETY: geteuid has no preconditions or process-side effects.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.file_type().is_socket() && metadata.uid() == uid,
        "Workspace Manager login socket has unexpected metadata"
    );
    let owned = SocketPath {
        path,
        dev: metadata.dev(),
        ino: metadata.ino(),
    };
    fs::set_permissions(&owned.path, fs::Permissions::from_mode(0o600))?;
    Ok((
        SameUserListener {
            inner: listener,
            uid,
        },
        owned,
    ))
}

pub(super) async fn serve(
    listener: SameUserListener,
    app: App,
    stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let router = Router::new().route(ISSUE, post(issue)).with_state(app);
    axum::serve(listener, router)
        .with_graceful_shutdown(wait_for_stop(stop))
        .await
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let key = values.next()?.to_str().ok()?.strip_prefix("Bearer ")?;
    (values.next().is_none() && key.len() == 47).then_some(key)
}

fn error(error: AttemptError) -> StatusCode {
    match error {
        AttemptError::Invalid => StatusCode::UNAUTHORIZED,
        AttemptError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn issue(State(app): State<App>, request: Request) -> Response {
    if *app.stop.borrow() || app.stop.has_changed().is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Some(host) = app.config.origin.strip_prefix("http://") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.uri().query().is_some()
        || request.uri().authority().is_some()
        || !exact_header(request.headers(), "host", host)
        || request.headers().contains_key(header::ORIGIN)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(login) = &app.login else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(key) = bearer(request.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match login.issue_manager_ticket(key) {
        Ok(ticket) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ticket": ticket})),
        )
            .into_response(),
        Err(err) => error(err).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ticket {
    ticket: String,
}

pub(super) async fn redeem(State(app): State<App>, request: Request) -> Response {
    let (Some(login), Some(origin)) = (&app.login, app.config.manager_login_origin.as_deref())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.uri().query().is_some() || !exact_header(request.headers(), "origin", origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(origin) = HeaderValue::from_str(origin) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (parts, body) = request.into_parts();
    use axum::extract::FromRequest;
    let request = Request::from_parts(parts, body);
    let headers = request.headers().clone();
    let Ok(Form(input)) = Form::<Ticket>::from_request(request, &app).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut response = match login.redeem_manager_ticket(&input.ticket, &headers) {
        Ok(cookie) => (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response(),
        Err(err) => error(err).into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    response
}
