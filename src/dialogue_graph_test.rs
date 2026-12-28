use crate::dialogue_graph::{ERR_STORAGE, ERR_TIMEOUT, Graph, Node, Request, load};
use crate::reply_target::TopicKey;
use crate::*;
use std::collections::HashSet;

mod reverse_test;

async fn graph_pool() -> (tempfile::TempDir, SqlitePool) {
    let dir = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::from_str(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .unwrap()
    .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let statements = [
        "CREATE TABLE chat_messages (\
            id INTEGER PRIMARY KEY AUTOINCREMENT, \
            chat_id INTEGER NOT NULL, \
            author_id INTEGER NOT NULL, \
            author_name TEXT NOT NULL, \
            role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), \
            text TEXT NOT NULL, \
            message_id INTEGER, \
            flags INTEGER NOT NULL DEFAULT 0, \
            created_at INTEGER NOT NULL, \
            compacted_at INTEGER, \
            thread_id INTEGER, \
            reply_to_message_id INTEGER, \
            trigger_message_id INTEGER)",
        "CREATE INDEX chat_messages_telegram_lookup ON chat_messages(chat_id, message_id)",
        "CREATE INDEX chat_messages_replies \
         ON chat_messages(chat_id, reply_to_message_id, id) \
         WHERE reply_to_message_id IS NOT NULL",
    ];
    for statement in statements {
        let _: sqlx::sqlite::SqliteQueryResult =
            sqlx::query(statement).execute(&pool).await.unwrap();
    }
    (dir, pool)
}

#[derive(Clone)]
struct RowSpec<'a> {
    chat_id: i64,
    author_id: i64,
    author_name: &'a str,
    role: &'a str,
    text: &'a str,
    message_id: Option<i64>,
    flags: i64,
    created_at: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
    trigger: Option<i64>,
}

impl<'a> RowSpec<'a> {
    fn user(
        chat_id: i64,
        author_id: i64,
        author_name: &'a str,
        message_id: i64,
        text: &'a str,
    ) -> Self {
        Self {
            chat_id,
            author_id,
            author_name,
            role: "user",
            text,
            message_id: Some(message_id),
            flags: 0,
            created_at: 100,
            thread_id: None,
            reply_to: None,
            trigger: None,
        }
    }

    fn assistant(chat_id: i64, message_id: i64, text: &'a str) -> Self {
        Self {
            chat_id,
            author_id: 0,
            author_name: "bot",
            role: "assistant",
            text,
            message_id: Some(message_id),
            flags: 0,
            created_at: 100,
            thread_id: None,
            reply_to: None,
            trigger: None,
        }
    }

    fn with_author_id(mut self, author_id: i64) -> Self {
        self.author_id = author_id;
        self
    }

    fn at(mut self, created_at: i64) -> Self {
        self.created_at = created_at;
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

    fn flags(mut self, flags: i64) -> Self {
        self.flags = flags;
        self
    }
}

async fn insert(pool: &SqlitePool, row: &RowSpec<'_>) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages \
         (chat_id, author_id, author_name, role, text, message_id, flags, created_at, \
          thread_id, reply_to_message_id, trigger_message_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(row.chat_id)
    .bind(row.author_id)
    .bind(row.author_name)
    .bind(row.role)
    .bind(row.text)
    .bind(row.message_id)
    .bind(row.flags)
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

fn node<'a>(graph: &'a Graph, id: i64) -> &'a Node {
    graph
        .nodes
        .iter()
        .find(|node| node.id == id)
        .expect("node is present")
}

fn assert_links_closed(graph: &Graph) {
    let mut ids: HashSet<i64> = HashSet::new();
    for item in &graph.nodes {
        assert!(ids.insert(item.id), "duplicate node {}", item.id);
    }
    for item in &graph.nodes {
        for link in [item.reply_to, item.trigger].into_iter().flatten() {
            assert!(ids.contains(&link), "dangling link {link}");
            assert_ne!(link, item.id, "self link on {}", item.id);
        }
    }
}

#[tokio::test]
async fn deep_chain_stops_after_two_hops() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let beyond = insert(&pool, &RowSpec::user(1, 13, "Гена", 13, "beyond")).await;
    let hop2 = insert(
        &pool,
        &RowSpec::user(1, 12, "Вера", 12, "hop two").reply(13),
    )
    .await;
    let hop1 = insert(
        &pool,
        &RowSpec::user(1, 11, "Боря", 11, "hop one").reply(12),
    )
    .await;
    let seed = insert(&pool, &RowSpec::user(1, 10, "Аня", 10, "seed").reply(11)).await;
    let seeds = [seed];
    let request = Request::new(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed, hop1, hop2]);
    assert_eq!(node(&graph, seed).reply_to, Some(hop1));
    assert_eq!(node(&graph, hop1).reply_to, Some(hop2));
    assert_eq!(node(&graph, hop2).reply_to, None);
    assert_eq!(node(&graph, seed).text, "seed");
    assert!(!ids.contains(&beyond));
    assert_links_closed(&graph);
}

#[tokio::test]
async fn expands_both_labels_and_keeps_assistant_role() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let parent = insert(&pool, &RowSpec::user(1, 10, "Аня", 21, "parent")).await;
    let command = insert(&pool, &RowSpec::user(1, 11, "Боря", 22, "command")).await;
    let seed = insert(
        &pool,
        &RowSpec::assistant(1, 20, "bot answer")
            .with_author_id(777)
            .reply(21)
            .trigger(22),
    )
    .await;
    let seeds = [seed];
    let request = Request::new(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed, parent, command]);
    let assistant = node(&graph, seed);
    assert_eq!(assistant.role, "assistant");
    assert_eq!(assistant.author_id, 0);
    assert_eq!(assistant.reply_to, Some(parent));
    assert_eq!(assistant.trigger, Some(command));
    let human = node(&graph, parent);
    assert_eq!(human.role, "user");
    assert_eq!(human.author_id, 10);
    assert_links_closed(&graph);
}

#[tokio::test]
async fn seeds_only_resolves_links_without_bodies_or_extra_rows() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let unselected = insert(&pool, &RowSpec::user(1, 13, "Гена", 13, "d")).await;
    let third = insert(&pool, &RowSpec::user(1, 12, "Вера", 12, "c").reply(13)).await;
    let second = insert(&pool, &RowSpec::user(1, 11, "Боря", 11, "b").trigger(12)).await;
    let first = insert(&pool, &RowSpec::user(1, 10, "Аня", 10, "a").reply(11)).await;
    let seeds = [first, second, third];
    let request = Request::seeds_only(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![first, second, third]);
    assert!(!ids.contains(&unselected));
    for item in &graph.nodes {
        assert!(item.text.is_empty());
    }
    assert_eq!(node(&graph, first).reply_to, Some(second));
    assert_eq!(node(&graph, second).trigger, Some(third));
    assert_eq!(node(&graph, third).reply_to, None);
    assert_eq!(node(&graph, first).role, "user");
    assert_eq!(node(&graph, first).author_name, "Аня");
    assert_links_closed(&graph);
}

#[tokio::test]
async fn omitted_text_still_filters_markup_and_links() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let parent = insert(&pool, &RowSpec::user(1, 11, "Боря", 31, "parent body")).await;
    let child = insert(&pool, &RowSpec::user(1, 10, "Аня", 30, "child").reply(31)).await;
    let _bad_parent = insert(
        &pool,
        &RowSpec::user(1, 13, "Гена", 32, "<tool_call>{\"x\":1}</tool_call>"),
    )
    .await;
    let bad_child = insert(
        &pool,
        &RowSpec::user(1, 12, "Вера", 33, "bad child").reply(32),
    )
    .await;
    let child_seeds = [child];
    let mut request = Request::new(
        chat,
        TopicKey::NonForum,
        &child_seeds,
        0,
        1_000,
        future_deadline(),
    );
    request.load_text = false;
    request.reverse = false;
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![child, parent]);
    assert!(graph.nodes.iter().all(|node| node.text.is_empty()));
    assert_eq!(node(&graph, child).reply_to, Some(parent));
    assert_links_closed(&graph);

    let bad_seeds = [bad_child];
    let bad_request = Request::new(
        chat,
        TopicKey::NonForum,
        &bad_seeds,
        0,
        1_000,
        future_deadline(),
    );
    let bad_graph = load(&pool, &bad_request).await.unwrap();
    let ids: Vec<i64> = bad_graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![bad_child]);
    assert_eq!(node(&bad_graph, bad_child).reply_to, None);
}

#[tokio::test]
async fn shared_parent_is_added_once_and_fanout_is_bounded() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let shared = insert(&pool, &RowSpec::user(1, 10, "В", 900, "shared")).await;
    let seed_a = insert(&pool, &RowSpec::user(1, 11, "А", 1, "a").reply(900)).await;
    let seed_b = insert(&pool, &RowSpec::user(1, 12, "Б", 2, "b").reply(900)).await;
    let pair = [seed_a, seed_b];
    let request = Request::new(chat, TopicKey::NonForum, &pair, 0, 1_000, future_deadline());
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed_a, seed_b, shared]);
    assert_eq!(node(&graph, seed_a).reply_to, Some(shared));
    assert_eq!(node(&graph, seed_b).reply_to, Some(shared));

    let (_fan_dir, fan_pool) = graph_pool().await;
    let mut seeds = Vec::new();
    for index in 0..32_usize {
        let offset = i64::try_from(index).unwrap();
        let seed_id = insert(
            &fan_pool,
            &RowSpec::user(1, 10, "А", 1_000_i64.saturating_add(offset), "seed")
                .reply(2_000_i64.saturating_add(offset))
                .trigger(3_000_i64.saturating_add(offset)),
        )
        .await;
        seeds.push(seed_id);
        let _: sqlx::sqlite::SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages \
             (chat_id, author_id, author_name, role, text, message_id, flags, created_at) \
             VALUES (1, 20, 'P', 'user', 'parent', ?, 0, 100), \
                    (1, 21, 'T', 'user', 'trigger', ?, 0, 100)",
        )
        .bind(2_000_i64.saturating_add(offset))
        .bind(3_000_i64.saturating_add(offset))
        .execute(&fan_pool)
        .await
        .unwrap();
    }
    let fan_request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let fan_graph = load(&fan_pool, &fan_request).await.unwrap();
    assert_eq!(fan_graph.nodes.len(), 64);
    let seed_set: HashSet<i64> = seeds.iter().copied().collect();
    let added = fan_graph
        .nodes
        .iter()
        .filter(|node| !seed_set.contains(&node.id))
        .count();
    assert_eq!(added, 32);
    assert_links_closed(&fan_graph);
}

#[tokio::test]
async fn clipped_text_and_author_name_bounds_are_scalar_limited() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let long_name = "я".repeat(120);
    let long_text = "😀".repeat(1_400);
    let seed = insert(&pool, &RowSpec::user(1, 10, &long_name, 10, &long_text)).await;
    let seeds = [seed];
    let request = Request::new(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let item = node(&graph, seed);
    assert_eq!(item.author_name, "я".repeat(80));
    assert_eq!(item.author_name.chars().count(), 80);
    assert_eq!(item.text, "😀".repeat(1_000));
    assert_eq!(item.text.chars().count(), 1_000);

    let mut links_only = Request::new(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    links_only.expand = false;
    links_only.reverse = false;
    links_only.load_text = false;
    let links_graph = load(&pool, &links_only).await.unwrap();
    let links_item = node(&links_graph, seed);
    assert!(links_item.text.is_empty());
    assert_eq!(links_item.author_name, "я".repeat(80));
}

#[tokio::test]
async fn custom_sql_clip_limits_and_seed_body_flag_apply() {
    let (_dir, pool) = graph_pool().await;
    let long_name = "я".repeat(40);
    let parent_text = "😀".repeat(100);
    let seed_text = "ж".repeat(100);
    let parent = insert(
        &pool,
        &RowSpec::user(1, 20, &long_name, 11, &parent_text).at(80),
    )
    .await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, &long_name, 10, &seed_text)
            .reply(11)
            .at(90),
    )
    .await;
    let seeds = [seed];
    let mut request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    request.author_limit = 30;
    request.body_limit = 70;
    request.seed_text = false;
    let graph = load(&pool, &request).await.unwrap();
    let seed_node = node(&graph, seed);
    assert!(seed_node.text.is_empty());
    assert_eq!(seed_node.author_name.chars().count(), 30);
    let parent_node = node(&graph, parent);
    assert_eq!(parent_node.text, "😀".repeat(70));
    assert_eq!(parent_node.author_name.chars().count(), 30);
}

#[tokio::test]
async fn visibility_filter_blocks_bridge_and_skips_filtered_reverse_children() {
    let visible = |_id: i64, author_id: i64, _role: &str, _created_at: i64| author_id != 30;
    let (_dir, pool) = graph_pool().await;
    let seed = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 10, "seed").reply(11).at(90),
    )
    .await;
    let visible_child = insert(
        &pool,
        &RowSpec::user(1, 40, "Гена", 13, "visible child")
            .reply(10)
            .at(80),
    )
    .await;
    let filtered_child = insert(
        &pool,
        &RowSpec::user(1, 30, "Hidden", 14, "filtered child")
            .reply(10)
            .at(95),
    )
    .await;
    let bridge = insert(
        &pool,
        &RowSpec::user(1, 30, "Hidden", 11, "filtered bridge")
            .reply(12)
            .at(85),
    )
    .await;
    let grandparent = insert(
        &pool,
        &RowSpec::user(1, 20, "Боря", 12, "grandparent").at(70),
    )
    .await;
    let seeds = [seed];
    let mut request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    request.visible = Some(&visible);
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed, visible_child]);
    assert_eq!(node(&graph, seed).reply_to, None);
    assert_eq!(node(&graph, visible_child).reply_to, Some(seed));
    for hidden in [filtered_child, bridge, grandparent] {
        assert!(!ids.contains(&hidden));
    }
    assert!(
        graph
            .nodes
            .iter()
            .all(|node| !node.text.contains("Hidden") && !node.text.contains("filtered"))
    );
    assert_links_closed(&graph);
}

#[tokio::test]
async fn timeout_and_storage_failures_are_static() {
    let (_dir, pool) = graph_pool().await;
    let seed = insert(&pool, &RowSpec::user(1, 10, "Аня", 10, "seed")).await;
    let expired = time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap();
    let seeds = [seed];
    let timeout_request = Request::new(ChatId(1), TopicKey::NonForum, &seeds, 0, 1_000, expired);
    assert_eq!(load(&pool, &timeout_request).await, Err(ERR_TIMEOUT));
    pool.close().await;
    let storage_request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    assert_eq!(load(&pool, &storage_request).await, Err(ERR_STORAGE));
}

/// Rejects links whose target row is not older than the source row.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn causal_links_reject_newer_target_rows() {
    let (_dir, pool) = graph_pool().await;
    let earlier = insert(
        &pool,
        &RowSpec::user(1, 10, "А", 10, "earlier")
            .reply(11)
            .trigger(11),
    )
    .await;
    let later = insert(
        &pool,
        &RowSpec::user(1, 11, "Б", 11, "later").reply(10).trigger(10),
    )
    .await;
    let seeds = [earlier, later];
    let request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    assert_eq!(node(&graph, earlier).reply_to, None);
    assert_eq!(node(&graph, earlier).trigger, None);
    assert_eq!(node(&graph, later).reply_to, Some(earlier));
    assert_eq!(node(&graph, later).trigger, Some(earlier));
    assert_links_closed(&graph);
}
