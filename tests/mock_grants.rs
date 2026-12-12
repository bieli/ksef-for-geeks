//! The grant queries that this crate adds on top of `ksef-rs`.

use ksef_for_geeks::backend::{Failure, describe};
use ksef_for_geeks::grants;
use ksef_rs::auth::AuthTokens;
use ksef_rs::model::TokenInfo;
use ksef_rs::{Environment, KsefClient, jiff, reqwest};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> KsefClient {
    let token = |t: &str| TokenInfo {
        token: t.into(),
        valid_until: jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1),
    };
    KsefClient::builder(Environment::custom(&server.uri(), &server.uri()).unwrap())
        .tokens(AuthTokens { access_token: token("ACCESS"), refresh_token: token("REFRESH") })
        .build()
        .unwrap()
}

#[tokio::test]
async fn lists_granted_permissions() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/permissions/query/persons/grants"))
        .and(query_param("pageOffset", "2"))
        .and(header("authorization", "Bearer ACCESS"))
        .and(body_json(json!({ "queryType": "PermissionsGrantedInCurrentContext" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "hasMore": true,
            "permissions": [{
                "id": "0c9a7551-a3b1-4d4e-9c3e-2f5f8f3f3f3f",
                "authorizedIdentifier": { "type": "Pesel", "value": "22271569167" },
                "contextIdentifier": null,
                "targetIdentifier": null,
                "authorIdentifier": { "type": "Nip", "value": "5265877635" },
                "permissionScope": "InvoiceRead",
                "description": "accounting",
                "subjectPersonDetails": {
                    "subjectDetailsType": "PersonByIdentifier", "firstName": "Anna", "lastName": "Testowa"
                },
                "subjectEntityDetails": null,
                "permissionState": "Active",
                "startDate": "2026-02-01T10:00:00+00:00",
                "canDelegate": false
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let page = grants::granted(&reqwest::Client::new(), &client(&server), 2).await.unwrap();
    assert!(page.has_more);
    assert_eq!(ksef_for_geeks::app::grantee(&page.permissions[0]), "Anna Testowa (Pesel 22271569167)");
}

#[tokio::test]
async fn reports_errors_like_the_library() {
    let server = MockServer::start().await;
    Mock::given(path("/permissions/query/entities/grants"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "title": "Forbidden", "status": 403,
            "security": { "requiredAnyOfPermissions": ["CredentialsRead"], "presentPermissions": [] }
        })))
        .mount(&server)
        .await;
    let e = grants::received(&reqwest::Client::new(), &client(&server), 0).await.unwrap_err();
    assert_eq!(describe(&e), "KSeF refused: this needs the CredentialsRead permission");
    assert!(!Failure::from(e).expired);
}
