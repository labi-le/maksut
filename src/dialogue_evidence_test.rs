use crate::chat_horizon::CanonicalRow;
use crate::chat_search_selector_policy::{PolicyRow, RENDER_BLOCK_MAX, build_candidates};
use crate::chat_search_selector_render::render_selected as render_selector;
use crate::dialogue_evidence::{EvidenceFilter, load_linked};
use crate::qdrant::QdrantClient;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use std::collections::HashSet;

struct RowSpec<'a> {
    chat_id: i64,
    author_id: i64,
    author_name: &'a str,
    role: &'a str,
    text: &'a str,
    message_id: Option<i64>,
    created_at: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
    trigger: Option<i64>,
}

impl<'a> RowSpec<'a> {
    fn user(chat_id: i64, author_id: i64, text: &'a str, message_id: i64) -> Self {
        Self {
            chat_id,
            author_id,
            author_name: "author",
            role: "user",
            text,
            message_id: Some(message_id),
            created_at: 100,
            thread_id: None,
            reply_to: None,
            trigger: None,
        }
    }

    fn at(mut self, created_at: i64) -> Self {
        self.created_at = created_at;
        self
    }

    fn named(mut self, author_name: &'a str) -> Self {
        self.author_name = author_name;
        self
    }

    fn thread(mut self, thread_id: i64) -> Self {
        self.thread_id = Some(thread_id);
        self
    }

    fn reply(mut self, reply_to: i64) -> Self {
        self.reply_to = Some(reply_to);
        self
    }

    fn trigger(mut self, trigger: i64) -> Self {
        self.trigger = Some(trigger);
        self
    }
}

async fn insert(pool: &SqlitePool, row: &RowSpec<'_>) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages \
         (chat_id, author_id, author_name, role, text, message_id, flags, created_at, \
          thread_id, reply_to_message_id, trigger_message_id) \
         VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)",
    )
    .bind(row.chat_id)
    .bind(row.author_id)
    .bind(row.author_name)
    .bind(row.role)
    .bind(row.text)
    .bind(row.message_id)
    .bind(row.created_at)
    .bind(row.thread_id)
    .bind(row.reply_to)
    .bind(row.trigger)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

fn future_deadline() -> time::Instant {
    time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .unwrap()
}

fn empty_filter<'a>(replay_ids: &'a [i64]) -> EvidenceFilter<'a> {
    EvidenceFilter {
        replay_ids,
        allowed_rows: None,
        author_id: None,
        since: None,
        until: None,
        max_row_id: None,
        exclude_ids: &[],
        context_ids: &[],
    }
}

#[tokio::test]
async fn linked_evidence_renders_verified_links_and_hides_replays() {
    let (_dir, pool) = test_pool().await;
    let replay = insert(&pool, &RowSpec::user(1, 10, "replayed secret", 13).at(60)).await;
    let parent = insert(
        &pool,
        &RowSpec::user(1, 20, "parent body", 11).at(80).reply(13),
    )
    .await;
    let command = insert(&pool, &RowSpec::user(1, 30, "command body", 12).at(85)).await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10)
            .at(90)
            .reply(11)
            .trigger(12),
    )
    .await;
    let child = insert(
        &pool,
        &RowSpec::user(1, 40, "child body", 14).at(95).reply(10),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let replay_ids = [replay];
    let filter = empty_filter(&replay_ids);
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert_eq!(linked.status, "linked");
    assert_eq!(linked.lines.len(), 1);
    let text = linked.lines.join("\n");
    assert!(text.contains(&format!("g1 selected={seed} reply_to=g2 triggered_by=g3")));
    assert!(text.contains("g2 role=user"));
    assert!(text.contains("parent body"));
    assert!(text.contains("command body"));
    assert!(text.contains("g4 role=user"));
    assert!(text.contains("child body"));
    assert!(text.contains("reply_to=g1"));
    assert!(!text.contains("replayed secret"));
    assert!(!text.contains("author_id="));
    assert!(!text.contains("msg="));
    assert!(!text.contains("reply_from"));
    assert!(!text.contains("trigger_from"));
    assert!(!text.contains(&format!("={parent}")));
    assert!(!text.contains(&format!("={command}")));
    assert!(!text.contains(&format!("={child}")));
}

#[tokio::test]
async fn shared_component_renders_once_with_stable_speakers() {
    let (_dir, pool) = test_pool().await;
    let parent = insert(
        &pool,
        &RowSpec::user(1, 20, "parent body", 11).named("Аня").at(80),
    )
    .await;
    let parent2 = insert(
        &pool,
        &RowSpec::user(1, 50, "second thread", 16)
            .named("Гена")
            .at(70),
    )
    .await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 30, "seed one body", 10)
            .named("Боря")
            .at(90)
            .reply(11),
    )
    .await;
    let seed2 = insert(
        &pool,
        &RowSpec::user(1, 30, "seed two body", 14)
            .named("Боря")
            .at(88)
            .reply(11),
    )
    .await;
    let seed3 = insert(
        &pool,
        &RowSpec::user(1, 40, "seed three body", 15)
            .named("Вера")
            .at(89)
            .reply(16),
    )
    .await;
    let child = insert(
        &pool,
        &RowSpec::user(1, 10, "child body", 12)
            .named("Аня")
            .at(95)
            .reply(10),
    )
    .await;
    let _current = insert(
        &pool,
        &RowSpec::user(1, 10, "current question", 900)
            .named("Аня")
            .at(100),
    )
    .await;
    let filter = empty_filter(&[]);
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed, seed2, seed3],
        &filter,
    )
    .await;
    assert_eq!(linked.status, "linked");
    assert_eq!(linked.lines.len(), 2);
    let text = linked.lines.join("\n");
    assert!(text.contains(&format!("g1 selected={seed} reply_to=g3")));
    assert!(text.contains(&format!("g2 selected={seed2} reply_to=g3")));
    assert!(text.contains("g3 role=user speaker=gp2 author=\"Аня\""));
    assert!(text.contains("g4 role=user speaker=gp1(current) author=\"Аня\""));
    assert!(text.contains("reply_to=g1"));
    assert!(text.contains(&format!("g5 selected={seed3} reply_to=g6")));
    assert!(text.contains("g6 role=user speaker=gp3 author=\"Гена\""));
    assert_eq!(text.matches("parent body").count(), 1);
    assert_eq!(text.matches("child body").count(), 1);
    assert!(!text.contains("m1"));
    assert!(!text.contains(&format!("={parent}")));
    assert!(!text.contains(&format!("={parent2}")));
    assert!(!text.contains(&format!("={child}")));
}

#[tokio::test]
async fn rejected_intermediate_does_not_render_orphaned_parent() {
    let (_dir, pool) = test_pool().await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10).at(90).reply(12),
    )
    .await;
    let bridge = insert(
        &pool,
        &RowSpec::user(1, 30, "bridge body", 12).at(80).reply(13),
    )
    .await;
    let _grandparent = insert(
        &pool,
        &RowSpec::user(1, 20, "hidden grandparent body", 13).at(70),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let bridge_ids = [bridge];
    let filter = empty_filter(&bridge_ids);
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert!(linked.lines.is_empty());
    assert_eq!(linked.status, "no_links");
}

#[tokio::test]
async fn evidence_respects_author_date_topic_and_allowed_sets() {
    let (_dir, pool) = test_pool().await;
    let parent = insert(
        &pool,
        &RowSpec::user(1, 20, "parent body", 11).at(80).thread(5),
    )
    .await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10)
            .at(90)
            .thread(5)
            .reply(11),
    )
    .await;
    let _current = insert(
        &pool,
        &RowSpec::user(1, 10, "current", 900).at(100).thread(5),
    )
    .await;
    let all = empty_filter(&[]);
    let baseline = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &all,
    )
    .await;
    assert_eq!(baseline.status, "linked");
    let mut author = empty_filter(&[]);
    author.author_id = Some(10);
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &author
        )
        .await
        .status,
        "no_links"
    );
    let mut since = empty_filter(&[]);
    since.since = Some(85);
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &since
        )
        .await
        .status,
        "no_links"
    );
    let mut until = empty_filter(&[]);
    until.until = Some(80);
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &until
        )
        .await
        .status,
        "no_links"
    );
    let allowed = [CanonicalRow {
        id: seed,
        author_id: 10,
        author_name: "author".to_owned(),
        created_at: 90,
        telegram_message_id: Some(10),
        text: "seed body".to_owned(),
    }];
    let mut narrow = empty_filter(&[]);
    narrow.allowed_rows = Some(&allowed);
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &narrow
        )
        .await
        .status,
        "no_links"
    );
    let excluded = [parent];
    let mut exclude = empty_filter(&[]);
    exclude.exclude_ids = &excluded;
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &exclude
        )
        .await
        .status,
        "no_links"
    );
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            9999,
            1_000,
            future_deadline(),
            &[seed],
            &all
        )
        .await
        .status,
        "unverifiable_topic"
    );
    let _updated: sqlx::sqlite::SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET thread_id = 6 WHERE id = ?")
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();
    assert_eq!(
        load_linked(
            &pool,
            ChatId(1),
            900,
            1_000,
            future_deadline(),
            &[seed],
            &all
        )
        .await
        .status,
        "no_links"
    );
}

#[tokio::test]
async fn context_rows_stay_eligible_and_render_as_references() {
    let (_dir, pool) = test_pool().await;
    let grandparent = insert(&pool, &RowSpec::user(1, 30, "grandparent body", 12).at(70)).await;
    let parent = insert(
        &pool,
        &RowSpec::user(1, 20, "context parent body", 11)
            .at(80)
            .reply(12),
    )
    .await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10).at(90).reply(11),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let allowed = [
        CanonicalRow {
            id: grandparent,
            author_id: 30,
            author_name: "author".to_owned(),
            created_at: 70,
            telegram_message_id: Some(12),
            text: "grandparent body".to_owned(),
        },
        CanonicalRow {
            id: seed,
            author_id: 10,
            author_name: "author".to_owned(),
            created_at: 90,
            telegram_message_id: Some(10),
            text: "seed body".to_owned(),
        },
    ];
    let context_ids = [parent];
    let mut filter = empty_filter(&[]);
    filter.allowed_rows = Some(&allowed);
    filter.context_ids = &context_ids;
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert_eq!(linked.status, "linked");
    assert_eq!(linked.lines.len(), 1);
    let text = linked.lines.join("\n");
    assert!(text.contains(&format!("g1 selected={seed} reply_to=g2")));
    assert!(text.contains(&format!("g2 context={parent} reply_to=g3")));
    assert!(!text.contains("context parent body"));
    assert!(text.contains("grandparent body"));
}

#[tokio::test]
async fn hidden_duplicate_stays_ambiguous_before_evidence_filters() {
    let (_dir, pool) = test_pool().await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10).at(90).reply(11),
    )
    .await;
    let _visible_parent = insert(
        &pool,
        &RowSpec::user(1, 10, "visible parent body", 11).at(80),
    )
    .await;
    let _hidden_duplicate = insert(
        &pool,
        &RowSpec::user(1, 20, "hidden duplicate body", 11).at(85),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let mut filter = empty_filter(&[]);
    filter.author_id = Some(10);
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert_eq!(linked.status, "no_links");
    assert!(linked.lines.is_empty());
}

#[tokio::test]
async fn filtered_children_do_not_consume_reverse_selection() {
    let (_dir, pool) = test_pool().await;
    let seed = insert(&pool, &RowSpec::user(1, 10, "seed body", 50).at(90)).await;
    let _visible_child = insert(
        &pool,
        &RowSpec::user(1, 10, "visible child body", 51)
            .at(95)
            .reply(50),
    )
    .await;
    let _hidden_newer = insert(
        &pool,
        &RowSpec::user(1, 20, "hidden newer child body", 52)
            .at(96)
            .reply(50),
    )
    .await;
    let _hidden_newest = insert(
        &pool,
        &RowSpec::user(1, 20, "hidden newest child body", 53)
            .at(97)
            .reply(50),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let mut filter = empty_filter(&[]);
    filter.author_id = Some(10);
    let linked = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert_eq!(linked.status, "linked");
    let text = linked.lines.join("\n");
    assert!(text.contains(&format!("g1 selected={seed}")));
    assert!(text.contains("visible child body"));
    assert!(!text.contains("hidden newer child body"));
    assert!(!text.contains("hidden newest child body"));
}

#[tokio::test]
async fn evidence_caps_to_current_row_and_turn_timestamp() {
    let (_dir, pool) = test_pool().await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "seed body", 10).at(90).reply(11),
    )
    .await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let _later_row = insert(&pool, &RowSpec::user(1, 20, "parent body", 11).at(80)).await;
    let filter = empty_filter(&[]);
    let later = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert!(later.lines.is_empty());
    assert_eq!(later.status, "no_links");

    let (_dir2, pool2) = test_pool().await;
    let _parent = insert(&pool2, &RowSpec::user(1, 20, "parent body", 11).at(90)).await;
    let seed = insert(
        &pool2,
        &RowSpec::user(1, 10, "seed body", 10).at(110).reply(11),
    )
    .await;
    let _current = insert(&pool2, &RowSpec::user(1, 10, "current", 900).at(100)).await;
    let future = load_linked(
        &pool2,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert!(future.lines.is_empty());
    assert_eq!(future.status, "no_links");
}

#[tokio::test]
async fn evidence_timeout_and_storage_failures_are_static() {
    let (_dir, pool) = test_pool().await;
    let seed = insert(&pool, &RowSpec::user(1, 10, "seed body", 10)).await;
    let _current = insert(&pool, &RowSpec::user(1, 10, "current", 900)).await;
    let filter = empty_filter(&[]);
    let expired = time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap();
    let timeout = load_linked(&pool, ChatId(1), 900, 1_000, expired, &[seed], &filter).await;
    assert_eq!(timeout.status, "timeout");
    assert!(timeout.lines.is_empty());
    pool.close().await;
    let storage = load_linked(
        &pool,
        ChatId(1),
        900,
        1_000,
        future_deadline(),
        &[seed],
        &filter,
    )
    .await;
    assert_eq!(storage.status, "storage");
    assert!(storage.lines.is_empty());
}

fn policy_row(id: i64, created_at: i64, text: &str) -> PolicyRow {
    PolicyRow {
        message_id: id,
        author: format!("author-{id}"),
        author_id: id * 10,
        created_at,
        text: text.to_owned(),
    }
}

#[test]
fn selector_evidence_is_nonselectable_and_uses_free_space() {
    let rows = (1..=5)
        .map(|id| policy_row(id, id * 10, &format!("text {id}")))
        .collect::<Vec<_>>();
    let candidates = build_candidates(&rows, &[3]).unwrap();
    let labels = vec!["C01".to_owned()];
    let baseline = render_selector(&candidates, &labels).unwrap();
    assert!(!baseline.context_rows.is_empty());
    let mut same = render_selector(&candidates, &labels).unwrap();
    assert!(!same.try_add_evidence(&[]));
    assert_eq!(same.block, baseline.block);
    assert_eq!(same.rows, baseline.rows);
    assert_eq!(same.context_rows, baseline.context_rows);
    assert_eq!(same.linked_evidence, None);
    let lines = vec!["msg=999 role=user author=\"A\" text=\"linked body\"".to_owned()];
    let mut rendered = render_selector(&candidates, &labels).unwrap();
    assert!(rendered.try_add_evidence(&lines));
    assert_eq!(rendered.rows, baseline.rows);
    assert_eq!(rendered.context_rows, baseline.context_rows);
    assert_eq!(rendered.linked_evidence.as_deref(), Some(lines[0].as_str()));
    assert!(rendered.block_chars <= RENDER_BLOCK_MAX);
    let parsed: Value = serde_json::from_str(&rendered.block).unwrap();
    assert_eq!(parsed["rows"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["rows"][0]["message_id"], "3");
    assert_eq!(parsed["linked_evidence"], lines[0].as_str());
    let mut shown = HashSet::new();
    reply_target::track_shown_results(&rendered.block, &mut shown);
    assert!(shown.contains(&3));
    assert!(!shown.contains(&999));
    let huge = vec!["x".repeat(5_000)];
    let mut capped = render_selector(&candidates, &labels).unwrap();
    assert!(!capped.try_add_evidence(&huge));
    assert_eq!(capped.block, baseline.block);
    assert_eq!(capped.context_rows, baseline.context_rows);
    assert_eq!(capped.linked_evidence, None);
    let line = format!(
        "msg=999 {}",
        "x".repeat(
            RENDER_BLOCK_MAX
                .saturating_sub(baseline.block_chars)
                .saturating_sub(100)
        )
    );
    let mut fitted = render_selector(&candidates, &labels).unwrap();
    assert!(fitted.try_add_evidence(&[line]));
    assert!(fitted.linked_evidence.is_some());
    assert_eq!(fitted.rows, baseline.rows);
    assert_eq!(fitted.context_rows, baseline.context_rows);
    assert!(fitted.block_chars <= RENDER_BLOCK_MAX);
}

fn axis(index: usize) -> Vec<f32> {
    let mut vector = vec![0.0_f32; 384];
    if let Some(slot) = vector.get_mut(index) {
        *slot = 1.0;
    }
    vector
}

fn embeddings_body(vectors: &[Vec<f32>]) -> String {
    let data: Vec<Value> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| json!({"index": index, "embedding": vector}))
        .collect();
    json!({"data": data}).to_string()
}

fn verify_collection() -> String {
    json!({
        "result": {
            "config": {
                "params": {
                    "vectors": {
                        "singleton": {"size": 384, "distance": "Cosine"},
                        "context": {"size": 384, "distance": "Cosine"}
                    }
                }
            }
        }
    })
    .to_string()
}

#[tokio::test]
async fn selector_search_adds_linked_evidence_without_changing_rows() {
    let (_dir, pool) = test_pool().await;
    let parent = insert(&pool, &RowSpec::user(1, 20, "собаки любят мясо", 11).at(10)).await;
    for offset in 0_i64..3 {
        let _filler = insert(
            &pool,
            &RowSpec::user(1, 30, "нейтральное сообщение", 20 + offset).at(12 + offset),
        )
        .await;
    }
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "котики любят рыбу", 10)
            .at(20)
            .reply(11),
    )
    .await;
    let embed = mock_server(vec![
        embeddings_body(&[
            axis(0),
            axis(1),
            axis(2),
            axis(3),
            axis(0),
            axis(1),
            axis(2),
            axis(3),
            axis(0),
            axis(1),
        ]),
        embeddings_body(&[axis(0)]),
        json!({
            "choices": [{
                "message": {"content": "{\"selected_ids\":[\"C01\"]}"},
                "finish_reason": "stop"
            }]
        })
        .to_string(),
    ])
    .await;
    let qdrant_server = mock_server_with_statuses(
        [
            vec![(404, "{}".to_owned())],
            vec![(200, "{}".to_owned())],
            vec![(200, verify_collection())],
            vec![(200, "{}".to_owned()); 8],
            vec![
                (200, "{}".to_owned()),
                (
                    200,
                    json!({"result": {"points": [{"id": seed, "score": 0.9, "payload": {"message_id": seed, "chat_id": 1}}]}})
                        .to_string(),
                ),
                (
                    200,
                    json!({"result": {"points": [{"id": parent, "score": 0.8, "payload": {"message_id": parent, "chat_id": 1}}]}})
                        .to_string(),
                ),
            ],
        ]
        .concat(),
    )
    .await;
    let collection = chat_selector_store::selector_collection_name();
    let qdrant = QdrantClient::new(
        qdrant_server.url.clone(),
        collection,
        Duration::from_secs(2),
        1024 * 1024,
    );
    let mut chat = ChatConfig::new(
        embed.url.clone(),
        "key".into(),
        "test".into(),
        embed.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.selector_qdrant = Some(qdrant.clone());
    let outcome = chat_selector_index::index_chat_job(&chat, &pool, &qdrant, 1, "tok", 1000)
        .await
        .unwrap();
    assert_eq!(outcome.changed, 5);
    let _current = insert(&pool, &RowSpec::user(1, 10, "current question", 900).at(30)).await;
    let input = chat_search_selector::SelectorInput {
        chat: &chat,
        pool: &pool,
        chat_id: ChatId(1),
        user_id: UserId(42),
        sender_name: "тестер",
        current_message_id: 900,
        query: "рыбу",
        replay_ids: &[],
    };
    let output = chat_search_selector::search(&input).await.unwrap();
    let parsed: Value = serde_json::from_str(&output).unwrap();
    let rows = parsed["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["message_id"], seed.to_string());
    let evidence = parsed["linked_evidence"].as_str().unwrap();
    assert!(evidence.contains(&format!("g1 selected={seed} reply_to=g2")));
    assert!(evidence.contains("собаки любят мясо"));
    assert!(!evidence.contains(&format!("={parent}")));
    assert!(!evidence.contains("author_id="));
    embed.task.abort();
    qdrant_server.task.abort();
}
