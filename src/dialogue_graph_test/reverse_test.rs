use super::*;

#[tokio::test]
async fn reverse_inspects_eight_raw_children_and_adds_two_newest_eligible() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let seed = insert(&pool, &RowSpec::user(1, 10, "Аня", 50, "seed")).await;
    let mut reply_ids = Vec::new();
    for index in 0..10_usize {
        let offset = i64::try_from(index).unwrap();
        let spec = RowSpec::user(
            1,
            20_i64.saturating_add(offset),
            "R",
            100_i64.saturating_add(offset),
            "reply",
        )
        .reply(50)
        .at(100);
        let spec = match index {
            9 => spec.flags(FLAG_SECRET),
            8 => spec.at(500),
            _ => spec,
        };
        reply_ids.push(insert(&pool, &spec).await);
    }
    let seeds = [seed];
    let request = Request::new(chat, TopicKey::NonForum, &seeds, 0, 200, future_deadline());
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed, reply_ids[7], reply_ids[6]]);
    for added in &ids[1..] {
        assert_eq!(node(&graph, *added).reply_to, Some(seed));
        let item = node(&graph, *added);
        assert_eq!(item.text, "reply");
    }
    assert_links_closed(&graph);
}

#[tokio::test]
async fn duplicate_parent_key_is_rejected_before_visibility() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let _visible = insert(&pool, &RowSpec::user(1, 10, "Аня", 11, "visible parent")).await;
    let _hidden = insert(
        &pool,
        &RowSpec::user(1, 999, "Hidden", 11, "hidden parent").flags(FLAG_SECRET),
    )
    .await;
    let seed = insert(&pool, &RowSpec::user(1, 12, "Боря", 10, "seed").reply(11)).await;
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
    assert_eq!(ids, vec![seed]);
    assert_eq!(node(&graph, seed).reply_to, None);
    assert!(graph.nodes.iter().all(|node| node.text != "visible parent"));
    assert!(graph.nodes.iter().all(|node| !node.text.contains("hidden")));
}

#[tokio::test]
async fn duplicate_seed_key_blocks_reverse_and_foreign_duplicate_is_scoped() {
    let (_dir, pool) = graph_pool().await;
    let seed = insert(&pool, &RowSpec::user(1, 10, "Аня", 20, "seed")).await;
    let _hidden = insert(
        &pool,
        &RowSpec::user(1, 11, "Hidden", 20, "hidden").flags(FLAG_SECRET),
    )
    .await;
    let reply = insert(&pool, &RowSpec::user(1, 12, "Боря", 21, "reply").reply(20)).await;
    let seeds = [seed];
    let request = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![seed]);
    assert!(!ids.contains(&reply));

    let foreign_parent = insert(&pool, &RowSpec::user(2, 10, "Чужой", 31, "foreign")).await;
    let local_parent = insert(&pool, &RowSpec::user(1, 10, "Аня", 31, "local")).await;
    let child = insert(&pool, &RowSpec::user(1, 12, "Боря", 30, "child").reply(31)).await;
    let scoped_seeds = [child];
    let scoped = Request::new(
        ChatId(1),
        TopicKey::NonForum,
        &scoped_seeds,
        0,
        1_000,
        future_deadline(),
    );
    let scoped_graph = load(&pool, &scoped).await.unwrap();
    let ids: Vec<i64> = scoped_graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![child, local_parent]);
    assert!(!ids.contains(&foreign_parent));
    assert_eq!(node(&scoped_graph, child).reply_to, Some(local_parent));
}

#[tokio::test]
async fn invalid_seeds_cutoff_topics_and_stale_links() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let valid = insert(&pool, &RowSpec::user(1, 10, "Аня", 10, "ok")).await;
    let foreign = insert(&pool, &RowSpec::user(2, 10, "Чужой", 11, "foreign")).await;
    let flagged = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 12, "flagged").flags(FLAG_SECRET),
    )
    .await;
    let empty = insert(&pool, &RowSpec::user(1, 10, "Аня", 13, "   ")).await;
    let tool = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 14, "<tool_call>{\"x\":1}</tool_call>"),
    )
    .await;
    let provider = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 15, "<\u{FF5C}tool\u{FF5C}call>"),
    )
    .await;
    let future = insert(&pool, &RowSpec::user(1, 10, "Аня", 16, "future").at(300)).await;
    let wrong_topic = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 17, "wrong topic").thread(8),
    )
    .await;
    let current = insert(&pool, &RowSpec::user(1, 10, "Аня", 18, "current")).await;
    let forum = insert(&pool, &RowSpec::user(1, 10, "Аня", 19, "forum").thread(7)).await;
    let orphan = insert(
        &pool,
        &RowSpec::user(1, 10, "Аня", 30, "orphan").reply(99_999),
    )
    .await;
    let seeds = [
        valid,
        foreign,
        flagged,
        empty,
        tool,
        provider,
        future,
        wrong_topic,
        current,
        forum,
        orphan,
        999_999,
        0,
        -3,
    ];
    let request = Request::new(chat, TopicKey::NonForum, &seeds, 18, 200, future_deadline());
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![valid, orphan]);
    assert_eq!(node(&graph, orphan).reply_to, None);

    let forum_request = Request::new(chat, TopicKey::Forum(7), &seeds, 18, 200, future_deadline());
    let forum_graph = load(&pool, &forum_request).await.unwrap();
    let forum_ids: Vec<i64> = forum_graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(forum_ids, vec![forum]);

    let forum_seeds = [forum];
    let unverifiable = Request::new(
        chat,
        TopicKey::Unverifiable,
        &forum_seeds,
        0,
        200,
        future_deadline(),
    );
    let empty_graph = load(&pool, &unverifiable).await.unwrap();
    assert!(empty_graph.nodes.is_empty());

    let child = insert(&pool, &RowSpec::user(3, 10, "Аня", 500, "child").reply(501)).await;
    let parent = insert(
        &pool,
        &RowSpec::user(3, 11, "Боря", 501, "same second parent"),
    )
    .await;
    let capped_seeds = [child];
    let mut capped = Request::new(
        ChatId(3),
        TopicKey::NonForum,
        &capped_seeds,
        0,
        1_000,
        future_deadline(),
    );
    capped.max_row_id = Some(child);
    let capped_graph = load(&pool, &capped).await.unwrap();
    let capped_ids: Vec<i64> = capped_graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(capped_ids, vec![child]);
    assert_eq!(node(&capped_graph, child).reply_to, None);
    assert!(!capped_ids.contains(&parent));

    let mut skipped_seed = Request::new(
        ChatId(3),
        TopicKey::NonForum,
        &capped_seeds,
        0,
        1_000,
        future_deadline(),
    );
    skipped_seed.max_row_id = Some(child.saturating_sub(1));
    let skipped_graph = load(&pool, &skipped_seed).await.unwrap();
    assert!(skipped_graph.nodes.is_empty());
}

#[tokio::test]
async fn cycles_self_links_and_shared_destination_labels() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let first = insert(&pool, &RowSpec::user(1, 10, "А", 1, "a").reply(2)).await;
    let second = insert(&pool, &RowSpec::user(1, 11, "Б", 2, "b").reply(3)).await;
    let third = insert(&pool, &RowSpec::user(1, 12, "В", 3, "c").reply(1)).await;
    let seeds = [first];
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
    assert_eq!(ids, vec![first, second, third]);
    assert_eq!(node(&graph, first).reply_to, Some(second));
    assert_eq!(node(&graph, second).reply_to, Some(third));
    assert_eq!(node(&graph, third).reply_to, None);
    assert_links_closed(&graph);

    let self_row = insert(
        &pool,
        &RowSpec::user(1, 13, "Г", 5, "self").reply(5).trigger(5),
    )
    .await;
    let self_seeds = [self_row];
    let self_request = Request::new(
        chat,
        TopicKey::NonForum,
        &self_seeds,
        0,
        1_000,
        future_deadline(),
    );
    let self_graph = load(&pool, &self_request).await.unwrap();
    assert_eq!(self_graph.nodes.len(), 1);
    assert_eq!(node(&self_graph, self_row).reply_to, None);
    assert_eq!(node(&self_graph, self_row).trigger, None);

    let shared = insert(&pool, &RowSpec::user(1, 14, "Д", 8, "parent")).await;
    let both = insert(
        &pool,
        &RowSpec::user(1, 15, "Е", 7, "both").reply(8).trigger(8),
    )
    .await;
    let both_seeds = [both];
    let both_request = Request::new(
        chat,
        TopicKey::NonForum,
        &both_seeds,
        0,
        1_000,
        future_deadline(),
    );
    let both_graph = load(&pool, &both_request).await.unwrap();
    let ids: Vec<i64> = both_graph.nodes.iter().map(|node| node.id).collect();
    assert_eq!(ids, vec![both, shared]);
    assert_eq!(node(&both_graph, both).reply_to, Some(shared));
    assert_eq!(node(&both_graph, both).trigger, Some(shared));
    assert_links_closed(&both_graph);
}

#[tokio::test]
async fn batched_reverse_skips_ambiguous_source_without_orphan_children() {
    let (_dir, pool) = graph_pool().await;
    let chat = ChatId(1);
    let ambiguous_seed = insert(&pool, &RowSpec::user(1, 10, "Аня", 20, "ambiguous seed")).await;
    let _hidden_duplicate = insert(
        &pool,
        &RowSpec::user(1, 99, "Hidden", 20, "hidden duplicate").flags(FLAG_SECRET),
    )
    .await;
    let ambiguous_child = insert(
        &pool,
        &RowSpec::user(1, 11, "Боря", 30, "invalid path child").reply(20),
    )
    .await;
    let second_seed = insert(&pool, &RowSpec::user(1, 12, "Вера", 21, "second seed")).await;
    let second_child = insert(
        &pool,
        &RowSpec::user(1, 13, "Гена", 31, "second child").reply(21),
    )
    .await;
    let third_seed = insert(&pool, &RowSpec::user(1, 14, "Даня", 22, "third seed")).await;
    let third_old = insert(
        &pool,
        &RowSpec::user(1, 15, "Егор", 32, "third old").reply(22),
    )
    .await;
    let third_new = insert(
        &pool,
        &RowSpec::user(1, 16, "Женя", 33, "third new").reply(22),
    )
    .await;
    let seeds = [ambiguous_seed, second_seed, third_seed];
    let request = Request::new(
        chat,
        TopicKey::NonForum,
        &seeds,
        0,
        1_000,
        future_deadline(),
    );
    let graph = load(&pool, &request).await.unwrap();
    let ids: Vec<i64> = graph.nodes.iter().map(|item| item.id).collect();
    assert_eq!(
        ids,
        vec![
            ambiguous_seed,
            second_seed,
            third_seed,
            second_child,
            third_new,
            third_old,
        ]
    );
    assert!(!ids.contains(&ambiguous_child));
    assert_eq!(node(&graph, ambiguous_seed).reply_to, None);
    assert_eq!(node(&graph, second_child).reply_to, Some(second_seed));
    assert_eq!(node(&graph, third_new).reply_to, Some(third_seed));
    assert_eq!(node(&graph, third_old).reply_to, Some(third_seed));
    assert!(
        graph
            .nodes
            .iter()
            .all(|item| item.text != "hidden duplicate" && item.author_name != "Hidden")
    );
    let seed_ids: HashSet<i64> = seeds.iter().copied().collect();
    for item in &graph.nodes {
        if !seed_ids.contains(&item.id) {
            assert!(item.reply_to.is_some(), "orphan node {}", item.id);
        }
    }
    assert_links_closed(&graph);
}
