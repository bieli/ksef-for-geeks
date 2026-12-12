//! Queries for granted permissions, which `ksef-rs` 1.0 does not cover yet.
//! They reuse its session (`access_token` refreshes itself) and its error type.

use ksef_rs::error::ApiError;
use ksef_rs::{Error, KsefClient, Result, reqwest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const PAGE_SIZE: u32 = 100;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Identifier {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub first_name: String,
    pub last_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entity {
    pub full_name: String,
}

/// A permission granted to a person or entity, or received from another entity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    #[serde(default)]
    pub authorized_identifier: Option<Identifier>,
    #[serde(default)]
    pub context_identifier: Option<Identifier>,
    pub permission_scope: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub subject_person_details: Option<Person>,
    #[serde(default)]
    pub subject_entity_details: Option<Entity>,
    #[serde(default)]
    pub permission_state: Option<String>,
    pub start_date: jiff::Timestamp,
    #[serde(default)]
    pub can_delegate: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantPage {
    pub permissions: Vec<Grant>,
    pub has_more: bool,
}

/// Permissions that this context granted to people and entities.
pub async fn granted(http: &reqwest::Client, client: &KsefClient, page: u32) -> Result<GrantPage> {
    let body = serde_json::json!({ "queryType": "PermissionsGrantedInCurrentContext" });
    query(http, client, "/permissions/query/persons/grants", page, &body).await
}

/// Invoice permissions that other entities granted to this context.
pub async fn received(http: &reqwest::Client, client: &KsefClient, page: u32) -> Result<GrantPage> {
    query(http, client, "/permissions/query/entities/grants", page, &serde_json::json!({})).await
}

async fn query<T: DeserializeOwned>(
    http: &reqwest::Client,
    client: &KsefClient,
    path: &str,
    page: u32,
    body: &serde_json::Value,
) -> Result<T> {
    let resp = http
        .post(format!("{}{path}", client.environment().api_base_url()))
        .query(&[("pageOffset", page), ("pageSize", PAGE_SIZE)])
        .bearer_auth(client.access_token().await?)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(body.to_string())
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(ApiError::from_response(status.as_u16(), &text, None).into());
    }
    serde_json::from_str(&text).map_err(|source| Error::Decode { source, body: String::new() })
}
