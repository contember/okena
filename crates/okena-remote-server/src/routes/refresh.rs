use crate::auth::TOKEN_TTL_SECS;
use crate::routes::{AppState, PeerInfo, sent_client_label};
use axum::Json;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;

pub async fn post_refresh(
    Extension(peer): Extension<PeerInfo>,
    State(state): State<AppState>,
    req: axum::http::Request<axum::body::Body>,
) -> impl IntoResponse {
    let token = match req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(header) if header.starts_with("Bearer ") => &header[7..],
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing or invalid authorization header"})),
            )
                .into_response();
        }
    };

    match state.auth_store.refresh_token(
        token,
        peer.is_local_trusted(),
        sent_client_label(req.headers()),
    ) {
        Ok(new_token) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "token": new_token,
                "expires_in": TOKEN_TTL_SECS,
            })),
        )
            .into_response(),
        Err(msg) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": msg})),
        )
            .into_response(),
    }
}
