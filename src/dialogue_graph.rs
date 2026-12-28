//! Bounded traversal of stored dialogue links.

use crate::reply_target::TopicKey;
use crate::*;
use core::fmt;

/// Identity resolution and cycle-safe link materialization.
mod links;
/// Seed, forward, and reverse loading for dialogue graph traversal.
mod loader;
/// SQL row reads and clipping for dialogue graph traversal.
mod sql;

/// Maximum forward parent hops from the seeds.
pub(crate) const MAX_HOPS: usize = 2;
/// Maximum seed row ids considered, in caller priority order.
pub(crate) const MAX_SEEDS: usize = 32;
/// Maximum expanded nodes beyond the seeds.
pub(crate) const MAX_ADDED_NODES: usize = 32;
/// Maximum raw SQLite rows materialized by one load.
pub(crate) const MAX_RAW_ROWS: usize = 256;
/// Maximum raw replies inspected per seed during reverse traversal.
pub(crate) const MAX_REVERSE_EXAMINED: usize = 8;
/// Maximum replies added per seed.
pub(crate) const MAX_REVERSE_PER_SEED: usize = 2;
/// Static reason returned when the shared deadline expires.
pub(crate) const ERR_TIMEOUT: &str = "timeout";
/// Static reason returned when SQLite fails.
pub(crate) const ERR_STORAGE: &str = "storage";

/// Maximum key lookups in one batched SQLite query.
const MAX_KEYS_PER_QUERY: usize = 64;
/// Raw row ceiling for seeds and forward expansion.
const FORWARD_RAW_CAP: usize = 128;
/// Raw row ceiling for seeds and reverse traversal.
const REVERSE_RAW_CAP: usize = 224;

/// One canonical message row in the dialogue graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    /// SQLite `chat_messages.id`.
    pub id: i64,
    /// Stored author id; zero for assistant rows.
    pub author_id: i64,
    /// Stored author display name clipped to 80 scalar values.
    pub author_name: String,
    /// Stored message text clipped to 1000 scalar values; empty in links-only mode.
    pub text: String,
    /// Stored role: `user` or `assistant`.
    pub role: String,
    /// Unix timestamp stored on the row.
    pub created_at: i64,
    /// Included parent row id from `reply_to_message_id`.
    pub reply_to: Option<i64>,
    /// Included initiating row id from `trigger_message_id`.
    pub trigger: Option<i64>,
}

/// Bounded dialogue view: eligible seeds followed by expanded rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Graph {
    /// Selected nodes in priority order.
    pub nodes: Vec<Node>,
}

/// Consumer visibility predicate over `(id, author_id, role, created_at)`.
pub(crate) type VisibilityPredicate<'query> = &'query (dyn Fn(i64, i64, &str, i64) -> bool + Sync);

/// Inputs for one bounded graph load.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag gates an independent traversal or materialization bound"
)]
pub(crate) struct Request<'query> {
    /// Chat the graph is scoped to.
    pub chat_id: ChatId,
    /// Verified topic scope.
    pub topic: TopicKey,
    /// Prioritized SQLite row ids.
    pub seeds: &'query [i64],
    /// Triggering Telegram message id.
    pub current_message_id: i32,
    /// Maximum stored Unix timestamp.
    pub cutoff: i64,
    /// Shared operation deadline.
    pub deadline: time::Instant,
    /// Whether to traverse reply and trigger parents.
    pub expand: bool,
    /// Whether to traverse replies to seeds.
    pub reverse: bool,
    /// Whether to materialize message text.
    pub load_text: bool,
    /// Optional upper bound on SQLite row ids.
    pub max_row_id: Option<i64>,
    /// Optional consumer visibility predicate over `(id, author_id, role, created_at)`.
    pub visible: Option<VisibilityPredicate<'query>>,
    /// Author-name scalar clip applied in SQL.
    pub author_limit: usize,
    /// Body scalar clip applied in SQL.
    pub body_limit: usize,
    /// Whether seed rows materialize message bodies.
    pub seed_text: bool,
}

impl fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("chat_id", &self.chat_id)
            .field("topic", &self.topic)
            .field("seeds", &self.seeds)
            .field("current_message_id", &self.current_message_id)
            .field("cutoff", &self.cutoff)
            .field("deadline", &self.deadline)
            .field("expand", &self.expand)
            .field("reverse", &self.reverse)
            .field("load_text", &self.load_text)
            .field("max_row_id", &self.max_row_id)
            .field("author_limit", &self.author_limit)
            .field("body_limit", &self.body_limit)
            .field("seed_text", &self.seed_text)
            .finish_non_exhaustive()
    }
}

impl<'query> Request<'query> {
    /// Full traversal with text loaded.
    pub(crate) fn new(
        chat_id: ChatId,
        topic: TopicKey,
        seeds: &'query [i64],
        current_message_id: i32,
        cutoff: i64,
        deadline: time::Instant,
    ) -> Self {
        Self {
            chat_id,
            topic,
            seeds,
            current_message_id,
            cutoff,
            deadline,
            expand: true,
            reverse: true,
            load_text: true,
            max_row_id: None,
            visible: None,
            author_limit: 80,
            body_limit: 1_000,
            seed_text: true,
        }
    }

    /// Seeds-only link resolution without loading text or extra rows.
    pub(crate) fn seeds_only(
        chat_id: ChatId,
        topic: TopicKey,
        seeds: &'query [i64],
        current_message_id: i32,
        cutoff: i64,
        deadline: time::Instant,
    ) -> Self {
        Self {
            chat_id,
            topic,
            seeds,
            current_message_id,
            cutoff,
            deadline,
            expand: false,
            reverse: false,
            load_text: false,
            max_row_id: None,
            visible: None,
            author_limit: 80,
            body_limit: 1_000,
            seed_text: true,
        }
    }
}

/// Decoded SQLite row before eligibility and link resolution.
struct RawRow {
    /// SQLite `chat_messages.id`.
    id: i64,
    /// Stored Telegram message id.
    message_id: Option<i64>,
    /// Stored author id; assistant rows decode to zero.
    author_id: i64,
    /// Clipped author display name.
    author_name: String,
    /// Stored role.
    role: String,
    /// Clipped message text; empty in links-only mode.
    text: String,
    /// Stored message flags.
    flags: i64,
    /// Stored Unix timestamp.
    created_at: i64,
    /// Stored forum topic id.
    thread_id: Option<i64>,
    /// Stored reply parent Telegram message id.
    reply_to: Option<i64>,
    /// Stored trigger Telegram message id.
    trigger: Option<i64>,
    /// Whether raw text passes non-empty and markup filtering.
    text_ok: i64,
}

/// One graph row plus its resolved labels.
struct Entry {
    /// Decoded row.
    row: RawRow,
    /// Resolved reply parent row id.
    reply_to: Option<i64>,
    /// Resolved trigger row id.
    trigger: Option<i64>,
}

impl Entry {
    /// Creates an entry with unresolved labels.
    const fn new(row: RawRow) -> Self {
        Self {
            row,
            reply_to: None,
            trigger: None,
        }
    }
}

/// State of one graph load inside a read transaction.
struct Loader<'conn, 'request, 'seeds> {
    /// Connection inside the load snapshot.
    conn: &'conn mut sqlx::SqliteConnection,
    /// Caller request and bounds.
    request: &'request Request<'seeds>,
    /// Included rows in priority order.
    entries: Vec<Entry>,
    /// Row id to entry index.
    index_by_id: HashMap<i64, usize>,
    /// Entry indices of eligible seeds in caller order.
    seed_indices: Vec<usize>,
    /// Telegram key identity cache; `None` marks ambiguous keys.
    key_unique: HashMap<i64, Option<i64>>,
    /// Raw SQL rows materialized so far.
    raw_used: usize,
    /// Expanded nodes beyond seeds.
    added: usize,
}

/// Loads one bounded dialogue graph.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(crate) async fn load(pool: &SqlitePool, request: &Request<'_>) -> Result<Graph, &'static str> {
    check_deadline(request.deadline)?;
    if request.topic == TopicKey::Unverifiable || request.seeds.is_empty() {
        return Ok(Graph::default());
    }
    let mut tx = sql::bounded_query(request.deadline, pool.begin()).await?;
    let result = loader::load_in_transaction(&mut tx, request).await;
    drop(tx);
    result
}

/// Returns a static timeout reason when the shared deadline has expired.
///
/// # Errors
///
/// Returns [`ERR_TIMEOUT`] once the deadline has passed.
fn check_deadline(deadline: time::Instant) -> Result<(), &'static str> {
    if time::Instant::now() >= deadline {
        Err(ERR_TIMEOUT)
    } else {
        Ok(())
    }
}
