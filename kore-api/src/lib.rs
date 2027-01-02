//! KORE Layer 25 — REST API v2.0
//!
//! Public:
//!   GET  /health                        → Server health status
//!   GET  /openapi.json                  → OpenAPI specification
//!   POST /auth/login                    → Password login, returns a JWT
//!   POST /auth/ldap-login               → 501, LDAP is not implemented
//! Bearer token required:
//!   POST /api/v1/query                  → KQL query on in-memory context
//!   POST /api/v1/tables/{name}          → Register a DataBlock from JSON
//!   GET  /api/v1/tables                 → List registered tables
//!   POST /api/v1/ml/fit                 → Train a model
//!   POST /api/v1/ml/predict/{id}        → Predict with a trained model
//!   GET  /api/v1/ml/models              → List models
//!   DELETE /api/v1/ml/models/{id}       → Delete a model
//!
//! There is no TLS: put a TLS proxy in front for non-loopback use.

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, Request, State},
    http::{header, Method, StatusCode},
    middleware::{self, Next},
    response::{Json, Response},
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower_http::cors::{AllowOrigin, CorsLayer};

use kore_core::{Column, ColumnData, DataBlock};
use kore_ml2::{GradientBoostingRegressor, RandomForestClassifier, RandomForestRegressor};
use kore_ml3::{KNearestNeighbors, LinearRegressor, LinearSVM, LogisticRegressor};
use kore_sql::KqlContext;

mod auth;
pub mod config;
mod model_registry;
mod rate_limit;

use auth::{Role, TokenManager};
use config::Config;
use model_registry::{ModelEntry, ModelRegistry};
use rate_limit::RateLimitManager;

const TOKEN_HOURS: i64 = 24;
const LOGINS_PER_SECOND: u32 = 10;

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
    code: u16,
}

type ApiError = (StatusCode, Json<ErrorResponse>);

fn error(status: StatusCode, message: &str) -> ApiError {
    (status, Json(ErrorResponse { error: message.to_string(), code: status.as_u16() }))
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct LoginResponse {
    token: String,
    role: String,
    expires_in: i64,
}

// ─── Shared state ─────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    context: Arc<Mutex<KqlContext>>,
    models: Arc<Mutex<ModelRegistry>>,
    config: Arc<Config>,
    login_limiter: Arc<RateLimitManager>,
}

/// Build the router for a validated configuration.
pub fn app(config: &Config) -> Router {
    let state = AppState {
        context: Arc::new(Mutex::new(KqlContext::new())),
        models: Arc::new(Mutex::new(ModelRegistry::default())),
        config: Arc::new(config.clone()),
        login_limiter: Arc::new(RateLimitManager::with_quota(LOGINS_PER_SECOND)),
    };

    let data = Router::new()
        .route("/api/v1/tables", get(list_tables))
        .route("/api/v1/tables/{name}", post(register_table))
        .route("/api/v1/query", post(run_query))
        .route("/api/v1/ml/models", get(list_models))
        .route("/api/v1/ml/fit", post(fit_model))
        .route("/api/v1/ml/predict/{id}", post(predict_model))
        .route("/api/v1/ml/models/{id}", delete(delete_model))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let mut router = Router::new()
        .route("/auth/login", post(login))
        .route("/auth/ldap-login", post(ldap_login))
        .route("/health", get(health))
        .route("/openapi.json", get(openapi_spec))
        .merge(data);

    // No CORS headers at all unless origins were listed explicitly.
    if !config.cors_origins.is_empty() {
        router = router.layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(config.cors_origins.clone()))
                .allow_methods([Method::GET, Method::POST, Method::DELETE])
                .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]),
        );
    }
    router.with_state(state)
}

// ─── Authentication ──────────────────────────────────────────────────────────

/// Authenticate the bearer token, then check its role against the route.
async fn require_auth(State(state): State<AppState>, req: Request, next: Next) -> Result<Response, ApiError> {
    if state.config.auth_disabled() {
        return Ok(next.run(req).await);
    }
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Bearer token required"))?;

    let role = if state.config.static_token_matches(token) {
        Some(Role::Admin)
    } else {
        let claims = state
            .config
            .jwt_secret()
            .and_then(|s| TokenManager::new(s).validate_token(token).ok())
            .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Invalid token"))?;
        Role::from_str(&claims.role)
    };

    let path = req.uri().path();
    let allowed = role.is_some_and(|r| match *req.method() {
        Method::DELETE => r.can_delete(),
        Method::POST if path.starts_with("/api/v1/tables/") => r.can_insert(),
        Method::POST if path == "/api/v1/ml/fit" => r.can_train_model(),
        _ => r.can_query(),
    });
    if !allowed {
        return Err(error(StatusCode::FORBIDDEN, "Role does not permit this request"));
    }
    Ok(next.run(req).await)
}

async fn login(State(state): State<AppState>, Json(req): Json<LoginRequest>) -> Result<Json<LoginResponse>, ApiError> {
    if !state.login_limiter.check_user_limit("login") {
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "Too many login attempts"));
    }
    let secret = state
        .config
        .jwt_secret()
        .filter(|_| state.config.password_matches(&req.username, &req.password))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Invalid credentials"))?;
    let token = TokenManager::new(secret)
        .generate_token(&req.username, Role::Admin, TOKEN_HOURS)
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Token generation failed"))?;

    Ok(Json(LoginResponse { token, role: Role::Admin.as_str().to_string(), expires_in: TOKEN_HOURS * 3600 }))
}

async fn ldap_login() -> ApiError {
    error(StatusCode::NOT_IMPLEMENTED, "LDAP authentication is not implemented")
}

// ─── Health ───────────────────────────────────────────────────────────────────

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "version": "2.0", "engine": "KORE" }))
}

// ─── OpenAPI Specification ────────────────────────────────────────────────

async fn openapi_spec() -> Json<Value> {
    Json(json!({
        "openapi": "3.0.0",
        "info": {
            "title": "KORE API v2.0",
            "version": "2.0.0",
            "description": "REST API with bearer-token authentication and role checks"
        },
        "components": {
            "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } }
        },
        "paths": {
            "/auth/login": {
                "post": {
                    "summary": "Login and get JWT token",
                    "tags": ["Authentication"]
                }
            }
        }
    }))
}

// ─── Table registration ───────────────────────────────────────────────────────

#[derive(Deserialize)]
struct TableJson {
    columns: Vec<ColumnJson>,
}

#[derive(Deserialize)]
struct ColumnJson {
    name: String,
    #[serde(rename = "type")]
    dtype: String, // "f64" | "i64" | "bool" | "str"
    values: Value,
}

async fn register_table(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<TableJson>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cols: Vec<Column> = Vec::new();
    let mut num_rows: usize = 0;

    for cj in body.columns {
        let (data, n) = parse_column_json(&cj)?;
        num_rows = n;
        cols.push(Column { name: cj.name, data });
    }

    let block = DataBlock { columns: cols, num_rows };
    state.context.lock().unwrap().register(name.clone(), block);

    Ok(Json(json!({ "registered": name, "rows": num_rows })))
}

fn parse_column_json(cj: &ColumnJson) -> Result<(ColumnData, usize), (StatusCode, String)> {
    let arr = cj.values.as_array().ok_or((StatusCode::BAD_REQUEST, "values must be an array".into()))?;
    let n = arr.len();
    Ok(match cj.dtype.as_str() {
        "f64" => {
            let v: Vec<Option<f64>> = arr.iter().map(|x| x.as_f64()).collect();
            (ColumnData::Float64(v), n)
        }
        "i64" => {
            let v: Vec<Option<i64>> = arr.iter().map(|x| x.as_i64()).collect();
            (ColumnData::Int64(v), n)
        }
        "bool" => {
            let v: Vec<Option<bool>> = arr.iter().map(|x| x.as_bool()).collect();
            (ColumnData::Bool(v), n)
        }
        "str" => {
            let v: Vec<Option<String>> = arr.iter().map(|x| x.as_str().map(|s| s.to_string())).collect();
            (ColumnData::Str(v), n)
        }
        other => return Err((StatusCode::BAD_REQUEST, format!("unknown dtype: {other}"))),
    })
}

async fn list_tables(State(state): State<AppState>) -> Json<Value> {
    let ctx = state.context.lock().unwrap();
    let names: Vec<String> = ctx.table_names();
    Json(json!({ "tables": names }))
}

// ─── KQL query ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct QueryRequest {
    sql: String,
}

async fn run_query(
    State(state): State<AppState>,
    Json(req): Json<QueryRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let ctx = state.context.lock().unwrap();
    let result = ctx.query(&req.sql).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let cols: Vec<Value> = result
        .columns
        .iter()
        .map(|c| {
            let values: Value = match &c.data {
                ColumnData::Float64(v) => json!(v.iter().map(|x| x.map(|f| f)).collect::<Vec<_>>()),
                ColumnData::Int64(v) => json!(v.iter().map(|x| x.map(|i| i)).collect::<Vec<_>>()),
                ColumnData::Bool(v) => json!(v.iter().map(|x| x.map(|b| b)).collect::<Vec<_>>()),
                ColumnData::Str(v) => json!(v.iter().map(|x| x.as_deref()).collect::<Vec<_>>()),
                ColumnData::StrDict { codes, dict } => json!(codes
                    .iter()
                    .map(|&c| {
                        if c == u32::MAX {
                            None
                        } else {
                            dict.get(c as usize).map(|s| s.as_str())
                        }
                    })
                    .collect::<Vec<_>>()),
            };
            json!({ "name": c.name, "values": values })
        })
        .collect();

    Ok(Json(json!({ "rows": result.num_rows, "columns": cols })))
}

// ─── ML fit ───────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct FitRequest {
    model_type: String, // "rf_reg"|"rf_clf"|"gbm"|"linreg"|"knn_reg"|"knn_clf"|"svm"|"logistic"
    param1: Option<usize>,
    param2: Option<usize>,
    x: Vec<Vec<f64>>,
    y: Vec<f64>,
}

async fn fit_model(
    State(state): State<AppState>,
    Json(req): Json<FitRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let p1 = req.param1.unwrap_or(100);
    let p2 = req.param2.unwrap_or(3);
    let x = req.x;
    let y = req.y;

    let entry = match req.model_type.as_str() {
        "rf_reg" => {
            let mut m = RandomForestRegressor::new(p1, p2);
            m.fit_raw(&x, &y);
            ModelEntry::RfReg(m)
        }
        "rf_clf" => {
            let mut m = RandomForestClassifier::new(p1, p2);
            m.fit_raw(&x, &y);
            ModelEntry::RfClf(m)
        }
        "gbm" => {
            let mut m = GradientBoostingRegressor::new(p1, 0.1, p2);
            m.fit_raw(&x, &y);
            ModelEntry::Gbm(m)
        }
        "linreg" => {
            let mut m = LinearRegressor::new(1e-8);
            m.fit_raw(&x, &y);
            ModelEntry::LinReg(m)
        }
        "logistic" => {
            let mut m = LogisticRegressor::new(0.1, p1, 32, 1e-4);
            m.fit_raw(&x, &y);
            ModelEntry::Logistic(m)
        }
        "knn_reg" => {
            let mut m = KNearestNeighbors::new_regressor(p1);
            m.fit_raw(&x, &y);
            ModelEntry::KnnReg(m)
        }
        "knn_clf" => {
            let mut m = KNearestNeighbors::new_classifier(p1);
            m.fit_raw(&x, &y);
            ModelEntry::KnnClf(m)
        }
        "svm" => {
            let mut m = LinearSVM::new(0.01, p1);
            m.fit_raw(&x, &y);
            ModelEntry::Svm(m)
        }
        other => return Err((StatusCode::BAD_REQUEST, format!("unknown model_type: {other}"))),
    };

    let id = state.models.lock().unwrap().insert(req.model_type.clone(), entry);
    Ok(Json(json!({ "model_id": id, "model_type": req.model_type })))
}

// ─── ML predict ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct PredictRequest {
    x: Vec<Vec<f64>>,
}

async fn predict_model(
    State(state): State<AppState>,
    Path(id): Path<usize>,
    Json(req): Json<PredictRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let models = state.models.lock().unwrap();
    let preds = models.predict(id, &req.x).map_err(|e| (StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "model_id": id, "predictions": preds })))
}

async fn list_models(State(state): State<AppState>) -> Json<Value> {
    let models = state.models.lock().unwrap();
    Json(json!({ "models": models.list() }))
}

async fn delete_model(
    State(state): State<AppState>,
    Path(id): Path<usize>,
) -> Result<Json<Value>, (StatusCode, String)> {
    state.models.lock().unwrap().remove(id).map_err(|e| (StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "deleted": id })))
}
