use crate::qdrant::{self, QdrantClient};
use crate::test_support::*;
use crate::*;
use serde_json::json;
use std::collections::HashSet;

const DIM: usize = 384;

#[test]
fn selector_query_body_and_filter_helpers_match_contract() {
    let filter = qdrant::filter(
        vec![
            qdrant::has_id(&[1, 2]),
            qdrant::key_range_inclusive("created_at", None, Some(77)),
        ],
        Vec::new(),
    );
    let body = qdrant_selector::selector_query_body(&[0.25, 0.75], "singleton", &filter, 20);
    assert_eq!(body["using"], "singleton");
    assert_eq!(body["query"], json!([0.25, 0.75]));
    assert_eq!(body["limit"], 20);
    assert_eq!(body["with_payload"], true);
    assert_eq!(body["params"]["exact"], true);
    assert!(body.get("score_threshold").is_none());
    assert_eq!(body["filter"]["must"][0]["has_id"], json!([1, 2]));
    assert_eq!(body["filter"]["must"][1]["range"], json!({"lte": 77}));
    assert_eq!(
        qdrant::key_range_inclusive("created_at", Some(5), Some(9))["range"],
        json!({"gte": 5, "lte": 9})
    );
}

#[tokio::test]
async fn selector_ensure_strictly_creates_named_vectors_and_indexes() {
    let verify = json!({
        "result": {"config": {"params": {"vectors": {
            "singleton": {"size": DIM, "distance": "Cosine"},
            "context": {"size": DIM, "distance": "Cosine"}
        }}}}
    })
    .to_string();
    let mut responses = vec![
        (404, "{}".to_owned()),
        (200, "{}".to_owned()),
        (200, verify),
    ];
    responses.extend(vec![(200, "{}".to_owned()); 8]);
    let server = mock_server_with_statuses(responses).await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        "selector_ensure_contract".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert!(!qdrant.selector_collection_exists(DIM).await.unwrap());
    qdrant.create_selector_collection(DIM).await.unwrap();
    assert!(!qdrant.selector_ready_cached(DIM));
    qdrant.cache_selector_ready(DIM);
    assert!(qdrant.selector_collection_exists(DIM).await.unwrap());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 11);
    assert!(requests[0].starts_with("GET /collections/selector_ensure_contract "));
    assert!(requests[1].starts_with("PUT /collections/selector_ensure_contract"));
    let create = body_of(&requests[1]);
    assert_eq!(create["vectors"]["singleton"]["size"], DIM);
    assert_eq!(create["vectors"]["context"]["distance"], "Cosine");
    let mut fields = HashSet::new();
    for request in &requests[3..11] {
        assert!(request.starts_with("PUT /collections/selector_ensure_contract/index"));
        let _: bool = fields.insert(body_of(request)["field_name"].as_str().unwrap().to_owned());
    }
    for expected in [
        "kind",
        "chat_id",
        "model",
        "index_version",
        "policy_version",
        "message_id",
        "created_at",
        "author_id",
    ] {
        assert!(fields.contains(expected), "missing index {expected}");
    }
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE "))
    );
    drop(requests);
    server.task.abort();
}

#[tokio::test]
async fn selector_ensure_rejects_dimension_mismatch_without_recreate() {
    let verify = json!({
        "result": {"config": {"params": {"vectors": {
            "singleton": {"size": DIM, "distance": "Cosine"},
            "context": {"size": DIM, "distance": "Cosine"}
        }}}}
    })
    .to_string();
    let server = mock_server(vec![verify]).await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        "selector_mismatch_contract".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert_eq!(
        qdrant
            .selector_collection_exists(DIM * 2)
            .await
            .unwrap_err(),
        "selector_index_mismatch"
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("GET "));
    drop(requests);
    server.task.abort();
}

#[tokio::test]
async fn selector_query_cap_allows_5000_ids_and_rejects_overflow_before_send() {
    let ids = vec![u64::MAX; 5000];
    let filter = qdrant::filter(vec![qdrant::has_id(&ids)], Vec::new());
    let body = qdrant_selector::selector_query_body(&vec![0.0_f32; DIM], "singleton", &filter, 40);
    assert!(body.to_string().len() <= qdrant_selector::SELECTOR_QUERY_MAX_BYTES);

    let too_many = vec![u64::MAX; 8000];
    let too_large = qdrant::filter(vec![qdrant::has_id(&too_many)], Vec::new());
    let qdrant = QdrantClient::new(
        Url::parse("http://127.0.0.1:9/").unwrap(),
        "selector_overflow_contract".to_owned(),
        Duration::from_millis(50),
        1024,
    );
    assert_eq!(
        qdrant
            .query_selector(&vec![0.0_f32; DIM], "singleton", too_large, 40)
            .await
            .unwrap_err(),
        "selector_query_too_large"
    );
}

#[tokio::test]
async fn selector_scroll_pagination_upsert_and_explicit_delete_shapes() {
    let server = mock_server(vec![
        json!({"result": {"points": [{"id": 7, "payload": {"chat_id": 1}}], "next_page_offset": 123}})
            .to_string(),
        "{}".to_owned(),
        "{}".to_owned(),
    ])
    .await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        "selector_ops_contract".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    let page = qdrant
        .scroll_selector_page(
            qdrant::filter(
                vec![qdrant::key_match("kind", json!("chat_selector"))],
                Vec::new(),
            ),
            500,
            Some(json!(10)),
            true,
        )
        .await
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].id, 7);
    assert_eq!(page.next_offset, Some(json!(123)));
    qdrant
        .upsert_selector(&[qdrant_selector::SelectorPoint {
            id: 7,
            singleton: vec![1.0, 0.0],
            context: vec![0.0, 1.0],
            payload: json!({"kind": "chat_selector", "chat_id": 1}),
        }])
        .await
        .unwrap();
    qdrant.delete(&[7, 8]).await.unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let scroll = body_of(&requests[0]);
    assert_eq!(scroll["limit"], 500);
    assert_eq!(scroll["offset"], 10);
    assert_eq!(scroll["with_vector"], true);
    let upsert = body_of(&requests[1]);
    assert_eq!(
        upsert["points"][0]["vector"]["singleton"],
        json!([1.0, 0.0])
    );
    assert_eq!(upsert["points"][0]["vector"]["context"], json!([0.0, 1.0]));
    let delete = body_of(&requests[2]);
    assert_eq!(delete["points"], json!([7, 8]));
    assert!(requests[2].starts_with("POST /collections/selector_ops_contract/points/delete"));
    drop(requests);
    server.task.abort();
}

#[tokio::test]
async fn selector_ready_cache_clears_on_404_and_recreates_collection() {
    let verify = json!({
        "result": {"config": {"params": {"vectors": {
            "singleton": {"size": DIM, "distance": "Cosine"},
            "context": {"size": DIM, "distance": "Cosine"}
        }}}}
    })
    .to_string();
    let mut statuses = vec![
        (404, "{}".to_owned()),
        (200, "{}".to_owned()),
        (200, verify.clone()),
    ];
    statuses.extend(vec![(200, "{}".to_owned()); 8]);
    statuses.push((404, "{}".to_owned()));
    statuses.push((404, "{}".to_owned()));
    statuses.push((200, "{}".to_owned()));
    statuses.push((200, verify));
    statuses.extend(vec![(200, "{}".to_owned()); 8]);
    let server = mock_server_with_statuses(statuses).await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        "selector_cache_invalidated".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert!(!qdrant.selector_collection_exists(DIM).await.unwrap());
    qdrant.create_selector_collection(DIM).await.unwrap();
    qdrant.cache_selector_ready(DIM);
    assert!(qdrant.selector_collection_exists(DIM).await.unwrap());
    assert_eq!(server.requests.lock().unwrap().len(), 11);
    assert!(qdrant.delete(&[999]).await.is_err());
    assert_eq!(server.requests.lock().unwrap().len(), 12);
    assert!(!qdrant.selector_collection_exists(DIM).await.unwrap());
    qdrant.create_selector_collection(DIM).await.unwrap();
    qdrant.cache_selector_ready(DIM);
    assert_eq!(server.requests.lock().unwrap().len(), 23);
    server.task.abort();
}
