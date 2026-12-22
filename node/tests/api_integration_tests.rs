use actix_web::{test, web, App};
use serde_json::Value;
use std::sync::Arc;
use tempfile::TempDir;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

// Import our API modules
use node::api::docs::ApiDoc;
use node::api::routes::configure as create_app;
use node::api::types::{BlockchainInfo, MempoolInfo, NetworkInfo};
use node::api_facade::ApiFacade;
use node::config::{NetworkEnvironment, NodeConfig};
use node::node::Node;

/// Real isolated test node harness providing `web::Data<Arc<ApiFacade>>`.
struct TestApiHarness {
    _temp_dir: TempDir,
    _node: Arc<Node>,
    facade: web::Data<Arc<ApiFacade>>,
}

impl TestApiHarness {
    async fn new() -> Self {
        let temp_dir = TempDir::new().expect("tempdir");
        let mut config = NodeConfig::default();
        config.node.environment = NetworkEnvironment::Development;
        config.storage.db_path = temp_dir.path().join("db");

        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("Failed to bind ephemeral test port");
        let port = listener
            .local_addr()
            .expect("Failed to read ephemeral test port")
            .port();
        drop(listener);
        config.network.listen_addr = format!("/ip4/127.0.0.1/tcp/{}", port);

        let node = Arc::new(Node::new(config).await.expect("Failed to create test node"));
        let facade = Arc::new(ApiFacade::new(&node).expect("Failed to create ApiFacade"));

        Self {
            _temp_dir: temp_dir,
            _node: node,
            facade: web::Data::new(facade),
        }
    }

    fn app_data(&self) -> web::Data<Arc<ApiFacade>> {
        self.facade.clone()
    }
}

#[actix_rt::test]
async fn test_health_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let req = test::TestRequest::get().uri("/health").to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());

    let body = test::read_body(resp).await;
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json.get("status").is_some());
    assert!(json.get("version").is_some());
    assert!(json.get("name").is_some());
    assert_eq!(json["status"], "ok");
}

#[actix_rt::test]
async fn test_blockchain_info_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/v1/blockchain/info")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());

    let body = test::read_body(resp).await;
    let _blockchain_info: BlockchainInfo = serde_json::from_slice(&body).unwrap();
}

#[actix_rt::test]
async fn test_mempool_info_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/v1/mempool/info")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());

    let body = test::read_body(resp).await;
    let _mempool_info: MempoolInfo = serde_json::from_slice(&body).unwrap();
}

#[actix_rt::test]
async fn test_network_info_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/v1/network/info")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());

    let body = test::read_body(resp).await;
    let _network_info: NetworkInfo = serde_json::from_slice(&body).unwrap();
}

#[actix_rt::test]
async fn test_block_by_height_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    // Fetch genesis block at height 0 via canonical route `/api/v1/blockchain/block/{height}`
    let req = test::TestRequest::get()
        .uri("/api/v1/blockchain/block/0")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());
}

#[actix_rt::test]
async fn test_invalid_block_height_endpoint() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/v1/blockchain/block/999999999")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status().as_u16(), 404);
}

#[actix_rt::test]
async fn test_submit_invalid_transaction() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    let invalid_tx_data = r#"{"raw_tx": "invalid_hex_data"}"#;

    let req = test::TestRequest::post()
        .uri("/api/v1/blockchain/submit")
        .set_payload(invalid_tx_data)
        .insert_header(("content-type", "application/json"))
        .to_request();

    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status().as_u16(), 400);
}

#[actix_rt::test]
async fn test_openapi_spec_endpoint() {
    let harness = TestApiHarness::new().await;
    let openapi = ApiDoc::openapi();

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app)
            .service(
                SwaggerUi::new("/swagger-ui/{_:.*}")
                    .url("/api-docs/openapi.json", openapi),
            ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api-docs/openapi.json")
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert!(resp.status().is_success());

    let body = test::read_body(resp).await;
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json.get("openapi").is_some());
    assert!(json.get("info").is_some());
    assert!(json.get("paths").is_some());
    assert!(json.get("components").is_some());
}

#[actix_rt::test]
async fn test_wallet_faucet_and_lightning_routes_extract_api_facade() {
    let harness = TestApiHarness::new().await;

    let app = test::init_service(
        App::new()
            .app_data(harness.app_data())
            .configure(create_app),
    )
    .await;

    // Wallet routes must succeed with 200 OK via ApiFacade
    for path in ["/api/v1/wallet/info", "/api/v1/wallet/balance"] {
        let req = test::TestRequest::get().uri(path).to_request();
        let resp = test::call_service(&app, req).await;
        assert!(
            resp.status().is_success(),
            "wallet endpoint {} returned {}",
            path,
            resp.status()
        );
    }

    // Lightning route must never return 500 (200 when enabled, 503 when disabled)
    let req = test::TestRequest::get()
        .uri("/api/v1/lightning/info")
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert!(
        resp.status().is_success() || resp.status().as_u16() == 503,
        "endpoint /api/v1/lightning/info must extract ApiFacade cleanly (expected 200 or 503, got {})",
        resp.status()
    );

    // Faucet route is compiled ONLY under `--features testnet`; production builds must return 404
    let req = test::TestRequest::get()
        .uri("/api/v1/faucet/status")
        .to_request();
    let resp = test::call_service(&app, req).await;
    if cfg!(feature = "testnet") {
        assert!(
            resp.status().is_success() || resp.status().as_u16() == 503,
            "testnet faucet endpoint must extract ApiFacade cleanly (expected 200 or 503, got {})",
            resp.status()
        );
    } else {
        assert_eq!(
            resp.status().as_u16(),
            404,
            "production build must not expose /api/v1/faucet/status (got {})",
            resp.status()
        );
    }
}
