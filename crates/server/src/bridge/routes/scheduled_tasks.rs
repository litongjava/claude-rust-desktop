use super::AppState;
use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post},
    Json, Router,
};
use deepseek_code_core::{
    db::{
        session_store::Schedules,
        task_repo::{ScheduledTaskRow, TaskRunRow},
    },
    scheduler::{
        management::{self, CreateTask, TaskError, UpdateTask},
        ScheduledTaskScheduler,
    },
};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/scheduled-tasks", get(list).post(create))
        .route("/api/scheduled-tasks/{id}", patch(update).delete(remove))
        .route("/api/scheduled-tasks/{id}/run", post(run))
        .route("/api/scheduled-tasks/{id}/runs", get(history))
}

type Error = (StatusCode, Json<Value>);

fn error(status: StatusCode, message: impl ToString) -> Error {
    (status, Json(json!({"error": message.to_string()})))
}

fn bad_json(rejection: JsonRejection) -> Error {
    error(rejection.status(), rejection.body_text())
}

async fn db_call<T: Send + 'static>(
    state: AppState,
    work: impl FnOnce(&dyn Schedules) -> Result<T, TaskError> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(move || work(state.db_manager.as_ref()))
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| {
            error(
                match e {
                    TaskError::Missing => StatusCode::NOT_FOUND,
                    TaskError::Invalid(_) => StatusCode::BAD_REQUEST,
                    TaskError::OwnerOnly => StatusCode::FORBIDDEN,
                    TaskError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
                },
                e,
            )
        })
}

async fn list(State(state): State<AppState>) -> Result<Json<Vec<ScheduledTaskRow>>, Error> {
    db_call(state, |db| Ok(db.list_scheduled_tasks()?))
        .await
        .map(Json)
}

async fn create(
    State(state): State<AppState>,
    body: Result<Json<CreateTask>, JsonRejection>,
) -> Result<Json<ScheduledTaskRow>, Error> {
    let Json(task) = body.map_err(bad_json)?;
    db_call(state, move |db| management::create(db, task))
        .await
        .map(Json)
}

async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<UpdateTask>, JsonRejection>,
) -> Result<Json<()>, Error> {
    let Json(task) = body.map_err(bad_json)?;
    db_call(state, move |db| management::update(db, &id, task))
        .await
        .map(Json)
}

async fn remove(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<()>, Error> {
    db_call(state, move |db| {
        management::get(db, &id)?;
        Ok(db.delete_scheduled_task(&id)?)
    })
    .await
    .map(Json)
}

async fn run(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<String>, Error> {
    let scheduler = ScheduledTaskScheduler::new(state.db_manager.clone())
        .with_data_dir((*state.data_dir).clone());
    let task = db_call(state, move |db| management::get(db, &id)).await?;
    let result = scheduler.execute_task(&task).await;
    Ok(Json(format!(
        "Task executed: success={}, output={:?}, error={:?}",
        result.success, result.output, result.error
    )))
}

#[derive(Deserialize)]
struct History {
    limit: Option<u32>,
}

async fn history(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<History>,
) -> Result<Json<Vec<TaskRunRow>>, Error> {
    db_call(state, move |db| {
        management::get(db, &id)?;
        Ok(db.get_task_runs(&id, query.limit.unwrap_or(50) as usize)?)
    })
    .await
    .map(Json)
}
