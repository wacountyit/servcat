use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value as JsonValue, json};
use servcat_db::{
    Pool,
    repositories::{catalog, checklists, org_settings, users, workflow_definitions},
};
use servcat_model::{
    ChecklistBypassInput, ChecklistItemInput, ChecklistWithItems, EndOutcome, FieldMapping,
    NewServiceCatalogItem, NewUser, NewWorkflowDefinition, ReplaceChecklist, Role,
    ServiceCatalogItem, ServiceKind, Step, StepKind, TargetSystem, User, WorkflowGraph,
};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    config::{AppConfig, ConnectorsConfig},
    connector_registry::ConnectorRegistry,
    state::AppState,
};

pub type Captured = Arc<Mutex<Vec<(String, JsonValue)>>>;

/// Records every notification instead of sending it: `approval:<email>`,
/// `reminder:<email>`, `rejected:<email>:<reason>`.
#[derive(Default)]
pub struct RecordingNotifier(pub Mutex<Vec<String>>);

#[async_trait::async_trait]
impl servcat_approvals::ApprovalNotifier for RecordingNotifier {
    async fn notify_new_approval(&self, ctx: &servcat_approvals::NewApprovalNotification<'_>) {
        let kind = if ctx.reminder { "reminder" } else { "approval" };
        self.0
            .lock()
            .unwrap()
            .push(format!("{kind}:{}", ctx.approver.email));
    }

    async fn notify_rejected(&self, ctx: &servcat_approvals::RejectionNotification<'_>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("rejected:{}:{}", ctx.requester.email, ctx.reason));
    }
}

pub struct TestApp {
    pub state: AppState,
    pub router: Router,
    pub captured: Captured,
    pub notifications: Arc<RecordingNotifier>,
    admin_pool: Pool,
    db_name: String,
}

impl TestApp {
    /// `None` (and the calling test passes vacuously) without
    /// `TEST_DATABASE_URL`.
    pub async fn setup() -> Option<TestApp> {
        let Ok(server_url) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("TEST_DATABASE_URL not set; skipping database-backed test");
            return None;
        };
        let server_url = server_url.trim_end_matches('/').to_string();
        let admin_pool = sqlx::mysql::MySqlPoolOptions::new()
            .max_connections(2)
            .connect(&server_url)
            .await
            .expect("connect to TEST_DATABASE_URL");
        let db_name = format!("servcat_it_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create test database");

        let pool = servcat_db::connect_and_migrate(&format!("{server_url}/{db_name}"))
            .await
            .expect("migrate test database");
        org_settings::seed_default(&pool, None, false)
            .await
            .expect("seed org settings");

        let captured: Captured = Arc::new(Mutex::new(Vec::new()));
        let mock_url = spawn_mock_ticket_systems(captured.clone()).await;
        let uploads_dir = std::env::temp_dir().join(&db_name);

        let config = AppConfig {
            database_url: String::new(),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            jwt_signing_secret: "integration-test-secret-integration-test-secret".into(),
            access_token_ttl: std::time::Duration::from_secs(900),
            refresh_token_ttl: std::time::Duration::from_secs(3600),
            cors_allowed_origins: vec![],
            bootstrap_admin_email: None,
            bootstrap_admin_password: None,
            uploads_dir: uploads_dir.clone(),
            bootstrap_app_name: None,
            bootstrap_allow_local_signup: false,
            sso: None,
            connectors: ConnectorsConfig {
                webhook_url: Some(format!("{mock_url}/hook")),
                webhook_bearer_token: None,
                jira_base_url: Some(mock_url.clone()),
                jira_email: Some("jira@example.com".into()),
                jira_api_token: Some("token".into()),
                glpi_base_url: Some(mock_url.clone()),
                glpi_app_token: Some("app".into()),
                glpi_user_token: Some("user".into()),
                freshservice_base_url: Some(mock_url.clone()),
                freshservice_api_key: Some("key".into()),
            },
            smtp: None,
            app_base_url: Some("https://servcat.example".into()),
            cookie_secure: true,
            demo_user_password: None,
        };
        crate::routing_admin::ensure_default_groups(&pool)
            .await
            .expect("default approver groups");
        let notifications = Arc::new(RecordingNotifier::default());
        let state = AppState {
            pool,
            connectors: Arc::new(ConnectorRegistry::from_config(&config.connectors)),
            notifier: notifications.clone(),
            mailer: None,
            uploads_dir,
            sso: None,
            config: Arc::new(config),
        };
        let router = crate::routes::build_router(state.clone());
        Some(TestApp {
            state,
            router,
            captured,
            notifications,
            admin_pool,
            db_name,
        })
    }

    pub async fn teardown(self) {
        self.state.pool.close().await;
        let _ = sqlx::query(&format!("DROP DATABASE {}", self.db_name))
            .execute(&self.admin_pool)
            .await;
        let _ = tokio::fs::remove_dir_all(&self.state.uploads_dir).await;
    }

    pub fn pool(&self) -> &Pool {
        &self.state.pool
    }

    pub async fn user(&self, role: Role) -> (User, String) {
        self.user_with(&[role], None, None, "Test User").await
    }

    pub async fn user_with(
        &self,
        roles: &[Role],
        department_id: Option<Uuid>,
        manager_user_id: Option<Uuid>,
        name: &str,
    ) -> (User, String) {
        let user = users::create(
            self.pool(),
            &NewUser {
                email: format!("{}@example.com", Uuid::new_v4().simple()),
                display_name: name.into(),
                password: None,
                external_idp_subject: None,
                department_id,
                manager_user_id,
                roles: roles.to_vec(),
                role: None,
            },
            None,
        )
        .await
        .unwrap();
        let token = self.token(&user).await;
        (user, token)
    }

    pub async fn token(&self, user: &User) -> String {
        crate::auth::issue_token_pair(&self.state, user)
            .await
            .unwrap()
            .0
    }

    pub fn notified(&self) -> Vec<String> {
        self.notifications.0.lock().unwrap().clone()
    }

    pub async fn request(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<JsonValue>,
    ) -> (StatusCode, JsonValue) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(json) => {
                builder = builder.header("content-type", "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        self.send(builder.body(body).unwrap()).await
    }

    pub async fn raw(
        &self,
        uri: &str,
        token: &str,
        filename: &str,
        bytes: Vec<u8>,
    ) -> (StatusCode, JsonValue) {
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("x-filename", filename)
            .body(Body::from(bytes))
            .unwrap();
        self.send(request).await
    }

    pub async fn send(&self, request: Request<Body>) -> (StatusCode, JsonValue) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 20 * 1024 * 1024)
            .await
            .unwrap();
        let json = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| JsonValue::String(String::from_utf8_lossy(&bytes).into()));
        (status, json)
    }

    pub async fn send_raw(&self, request: Request<Body>) -> axum::response::Response {
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// A published workflow of `steps` followed by a ticket dispatched to
    /// `target`, and an active catalog item of `kind` pointing at it.
    pub async fn item_with_workflow(
        &self,
        kind: ServiceKind,
        steps: Vec<Step>,
        target: Option<(TargetSystem, FieldMapping)>,
    ) -> ServiceCatalogItem {
        let (admin, _) = self.user(Role::Admin).await;
        let mut all_steps = steps;
        let entry_step_id = all_steps
            .first()
            .map(|s| s.id.clone())
            .unwrap_or_else(|| "submit".into());
        all_steps.push(Step {
            id: "submit".into(),
            label: "Submit ticket".into(),
            kind: StepKind::SubmitTicket {
                next: "done".into(),
            },
        });
        all_steps.push(Step {
            id: "done".into(),
            label: "Done".into(),
            kind: StepKind::End {
                outcome: EndOutcome::Completed,
            },
        });
        let (target_system, field_mapping) = match target {
            Some((system, mapping)) => (Some(system), Some(mapping)),
            None => (
                Some(TargetSystem::Webhook),
                Some(FieldMapping(
                    [(
                        "summary".to_string(),
                        "{{ instance.catalog_item_name }}".to_string(),
                    )]
                    .into(),
                )),
            ),
        };
        let definition = workflow_definitions::create(
            self.pool(),
            &NewWorkflowDefinition {
                name: format!("wf {}", Uuid::new_v4()),
                graph: WorkflowGraph {
                    entry_step_id,
                    steps: all_steps,
                },
                field_mapping,
                target_system,
            },
            admin.id,
        )
        .await
        .unwrap();
        workflow_definitions::set_published(self.pool(), definition.id, true)
            .await
            .unwrap();
        catalog::create(
            self.pool(),
            &NewServiceCatalogItem {
                slug: None,
                name: "Test service".into(),
                description: None,
                summary: None,
                details: None,
                approval_label: None,
                target_value: None,
                target_unit: None,
                category: None,
                kind,
                icon: None,
                sort_order: 0,
                workflow_definition_id: definition.id,
            },
            admin.id,
        )
        .await
        .unwrap()
    }

    /// Two required items ("Restarted", "Updated"), one optional, and a
    /// `lost_device` bypass.
    pub async fn checklist(&self, item: &ServiceCatalogItem) -> ChecklistWithItems {
        let entry = |label: &str, required: bool| ChecklistItemInput {
            label: label.into(),
            help_text: Some("**Windows:** do the thing".into()),
            required,
        };
        checklists::replace(
            self.pool(),
            item.id,
            &ReplaceChecklist {
                intro_text: None,
                active: true,
                items: vec![
                    entry("Restarted", true),
                    entry("Updated", true),
                    entry("Optional extra", false),
                ],
                bypasses: vec![ChecklistBypassInput {
                    label: "I lost my phone".into(),
                    reason_code: "lost_device".into(),
                }],
            },
        )
        .await
        .unwrap();
        checklists::get_for_service(self.pool(), item.id)
            .await
            .unwrap()
            .unwrap()
    }

    pub fn dispatched(&self) -> Vec<(String, JsonValue)> {
        self.captured.lock().unwrap().clone()
    }
}

/// Answers each target system's ticket-creation call the way the real
/// system would (just enough for its connector to parse an id out), and
/// records `(path, json body)` for every request.
async fn spawn_mock_ticket_systems(captured: Captured) -> String {
    let handler = move |request: Request<Body>| {
        let captured = captured.clone();
        async move {
            let path = request.uri().path().to_string();
            let bytes = axum::body::to_bytes(request.into_body(), 10 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let body: JsonValue = serde_json::from_slice(&bytes).unwrap_or(JsonValue::Null);
            captured.lock().unwrap().push((path.clone(), body));
            let response = match path.as_str() {
                "/rest/api/3/issue" => json!({ "key": "IT-1" }),
                "/apirest.php/initSession" => json!({ "session_token": "s" }),
                "/apirest.php/Ticket" => json!({ "id": 5 }),
                "/api/v2/tickets" => json!({ "ticket": { "id": 7 } }),
                _ => json!({ "id": "hook-1" }),
            };
            Json(response)
        }
    };
    let app = Router::new().fallback(handler);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}
