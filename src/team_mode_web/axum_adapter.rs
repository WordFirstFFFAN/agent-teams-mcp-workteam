use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{any, get};
use futures::stream;
use serde::Deserialize;

use super::app::TeamModeWebApp;
use super::read_model;
use super::routes;
use crate::team_mode::team_registry::TeamRegistry;

#[derive(Clone)]
struct AxumWebState {
    app: TeamModeWebApp,
}

#[derive(Debug, Default, Deserialize)]
struct EventsQuery {
    cursor: Option<String>,
    project: Option<String>,
}

struct EventStreamState {
    state: Arc<super::state::TeamModeWebState>,
    team_id: String,
    cursor: String,
    pending: VecDeque<Event>,
    last_heartbeat: Instant,
}

pub fn router(base_dir: impl Into<PathBuf>) -> Router {
    router_with_registry(base_dir, None)
}

pub fn router_with_registry(
    base_dir: impl Into<PathBuf>,
    registry: Option<TeamRegistry>,
) -> Router {
    let mut app = TeamModeWebApp::new(base_dir);
    if let Some(registry) = registry {
        app = app.with_team_registry(registry);
    }
    let state = AxumWebState { app };
    Router::new()
        .route("/api/teams/{team}/events/stream", get(stream_events))
        .fallback(any(handle_request))
        .with_state(state)
}

async fn handle_request(
    State(state): State<AxumWebState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let target = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or(uri.path())
        .to_string();
    let project_root = headers
        .get("x-team-mode-project-root")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let app = state.app.clone();
    let method = method.as_str().to_string();
    let team_id = team_id_from_target(&target);
    let result = tokio::task::spawn_blocking(move || match team_id {
        Some(team_id) => app.handle_request_for_team(&method, &target, &body, &team_id),
        None => app.handle_request_with_project(&method, &target, &body, project_root.as_deref()),
    })
    .await;
    match result {
        Ok(response) => into_axum_response(response),
        Err(err) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("team web request task failed: {err}"),
        )
            .into_response(),
    }
}

async fn stream_events(
    State(state): State<AxumWebState>,
    Path(team_id): Path<String>,
    Query(query): Query<EventsQuery>,
    headers: HeaderMap,
) -> Response {
    let project_root = query.project.as_deref().map(PathBuf::from);
    let web_state = match state.app.resolve_state_for_team(&team_id) {
        Ok(state) => state,
        Err(_) => state.app.resolve_state(project_root.as_deref()),
    };
    let initial_cursor = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or(query.cursor);
    let initial_state = Arc::clone(&web_state);
    let initial_team = team_id.clone();
    let cursor = match tokio::task::spawn_blocking(move || {
        routes::validate_events_cursor(&initial_state, &initial_team, initial_cursor.as_deref())?;
        match initial_cursor {
            Some(cursor) => Ok(cursor),
            None => read_model::read_events(&initial_state, &initial_team, None, Some(100))
                .map(|page| page.page.next_cursor),
        }
    })
    .await
    {
        Ok(Ok(cursor)) => cursor,
        Ok(Err(err)) => return routes::error_response(err).into_response(),
        Err(err) => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("event stream setup failed: {err}"),
            )
                .into_response();
        }
    };

    let stream_state = EventStreamState {
        state: web_state,
        team_id,
        cursor,
        pending: VecDeque::new(),
        last_heartbeat: Instant::now(),
    };
    let event_stream = stream::unfold(stream_state, |mut stream_state| async move {
        loop {
            if let Some(event) = stream_state.pending.pop_front() {
                return Some((Ok::<Event, Infallible>(event), stream_state));
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
            let state = Arc::clone(&stream_state.state);
            let team_id = stream_state.team_id.clone();
            let cursor = stream_state.cursor.clone();
            let page = tokio::task::spawn_blocking(move || {
                read_model::read_events(&state, &team_id, Some(&cursor), Some(100))
            })
            .await;
            match page {
                Ok(Ok(page)) => {
                    if !page.events.is_empty() {
                        stream_state.cursor = page.page.next_cursor;
                        stream_state
                            .pending
                            .extend(page.events.into_iter().map(|event| {
                                Event::default()
                                    .id(event.cursor.clone())
                                    .event(event.event_type.clone())
                                    .data(
                                        serde_json::to_string(&event)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )
                            }));
                        continue;
                    }
                }
                Ok(Err(err)) => {
                    let event = Event::default()
                        .event("error")
                        .data(serde_json::json!({"error": err.message()}).to_string());
                    return Some((Ok(event), stream_state));
                }
                Err(err) => {
                    let event = Event::default()
                        .event("error")
                        .data(serde_json::json!({"error": err.to_string()}).to_string());
                    return Some((Ok(event), stream_state));
                }
            }
            if stream_state.last_heartbeat.elapsed() >= Duration::from_secs(15) {
                stream_state.last_heartbeat = Instant::now();
                return Some((
                    Ok(Event::default().event("heartbeat").data("{}")),
                    stream_state,
                ));
            }
        }
    });

    Sse::new(event_stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn team_id_from_target(target: &str) -> Option<String> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let segments = path
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    match segments.as_slice() {
        ["teams", team_id] | ["api", "teams", team_id, ..] => {
            return Some((*team_id).to_string());
        }
        _ => {}
    }
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == "teamId" && !value.is_empty()).then(|| value.to_string())
    })
}

fn into_axum_response(response: routes::WebResponse) -> Response {
    let status = axum::http::StatusCode::from_u16(response.status as u16)
        .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, response.content_type)
        .body(Body::from(response.body))
        .unwrap_or_else(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

impl IntoResponse for routes::WebResponse {
    fn into_response(self) -> Response {
        into_axum_response(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::Request;
    use chrono::Utc;
    use tempfile::tempdir;
    use tower::ServiceExt;

    use crate::team_mode::domain::{LeaderClient, Team, TeamStatus};
    use crate::team_mode::storage::TeamStore;

    fn seed_team(project_root: &std::path::Path, team_id: &str) {
        let base_dir = crate::team_mode::data_dir::base_dir_for_project_root(project_root);
        let now = Utc::now();
        TeamStore::new(base_dir)
            .save(&Team {
                id: team_id.into(),
                name: team_id.into(),
                description: None,
                cwd: Some(project_root.display().to_string()),
                status: TeamStatus::Active,
                lead_member_id: Some("lead".into()),
                leader_client: LeaderClient::Codex,
                leader_pid: None,
                leader_session_id: Some("session".into()),
                leader_binding_generation: 1,
                owner_cc_pid: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn canonical_team_id_routes_web_and_api_to_registered_project() {
        let dir = tempdir().unwrap();
        let default_project = dir.path().join("default");
        let registered_project = dir.path().join("registered");
        std::fs::create_dir_all(&default_project).unwrap();
        std::fs::create_dir_all(&registered_project).unwrap();
        seed_team(&registered_project, "demo");
        let registry = TeamRegistry::new(dir.path().join("team-mode-home"));
        registry.register_project(&registered_project).unwrap();
        let app = router_with_registry(
            crate::team_mode::data_dir::base_dir_for_project_root(&default_project),
            Some(registry),
        );

        let page = app
            .clone()
            .oneshot(Request::get("/teams/demo").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(page.status(), axum::http::StatusCode::OK);

        let response = app
            .oneshot(
                Request::get("/api/teams?teamId=demo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["teams"][0]["id"], "demo");
    }

    #[test]
    fn team_id_parser_prefers_canonical_path_and_supports_api_query() {
        assert_eq!(team_id_from_target("/teams/demo"), Some("demo".into()));
        assert_eq!(
            team_id_from_target("/api/teams?teamId=demo"),
            Some("demo".into())
        );
    }
}
