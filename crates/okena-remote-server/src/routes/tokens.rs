use crate::auth::Revocation;
use crate::routes::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;

pub async fn list_tokens(State(state): State<AppState>) -> impl IntoResponse {
    let tokens = state.auth_store.list_tokens();
    Json(serde_json::json!({ "tokens": tokens }))
}

pub async fn revoke_token(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.auth_store.revoke_token(&id) {
        Revocation::Revoked => {
            (StatusCode::OK, Json(serde_json::json!({ "revoked": true }))).into_response()
        }
        Revocation::NotSaved => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "the device is refused now, but its removal could not be saved: \
                          it may get access back when the daemon restarts"
            })),
        )
            .into_response(),
        Revocation::NotFound => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "token not found" })),
        )
            .into_response(),
    }
}
