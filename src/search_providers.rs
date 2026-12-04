use crate::browser::{HTML_ACCEPT, USER_AGENT, navigation_headers, referer_site};
use crate::prelude::*;
use crate::search::{SearchClient, SearchFailure, SearchHit, SearchProvider};
use crate::search_parse::{
    extract_ecosia_results, extract_mojeek_results, extract_search_results,
    extract_startpage_results, parse_exa_mcp_hits, parse_mcp_jsonrpc_result,
    parse_parallel_mcp_hits,
};
use crate::search_provider_common::{recency_ddg, recency_tavily, recency_tbs, search_once};
use crate::{search_request, search_response};
use serde_json::json;
use url::UrlQuery;
use url::form_urlencoded::Serializer;

#[expect(
    clippy::multiple_inherent_impl,
    reason = "the impl is split at this module boundary: provider-specific methods live here while the core client lives in search.rs"
)]
impl SearchClient {
    /// End of the retry window shared by one search request.
    fn retry_deadline() -> time::Instant {
        let policy = &config().retry.search;
        let budget = config()
            .search
            .http_timeout_secs
            .saturating_mul(u64::from(policy.attempts));
        time::Instant::now()
            .checked_add(Duration::from_secs(budget))
            .unwrap_or_else(time::Instant::now)
    }

    /// Retries the request until the deadline or a terminal outcome.
    ///
    /// # Errors
    ///
    /// Returns the failure that stopped the retry plan.
    async fn send_with_retry<F>(
        &self,
        build: F,
        deadline: time::Instant,
    ) -> Result<reqwest::Response, SearchFailure>
    where
        F: Fn() -> reqwest::RequestBuilder + Sync,
    {
        search_once(deadline, &build)
            .await
            .map_err(|failure| failure.error)
    }

    /// Maps a transport error onto the search failure taxonomy.
    pub(crate) fn map_error(error: &reqwest::Error) -> SearchFailure {
        if error.is_timeout() {
            SearchFailure::Timeout
        } else {
            SearchFailure::Unavailable
        }
    }

    /// Reads the body, refusing payloads above `search.max_bytes`.
    ///
    /// # Errors
    ///
    /// Returns `TooLarge` above the cap, or the mapped body-read failure.
    async fn response_bytes(response: reqwest::Response) -> Result<Vec<u8>, SearchFailure> {
        let max_bytes = config().search.max_bytes;
        if response
            .content_length()
            .is_some_and(|length| length > u64::try_from(max_bytes).unwrap_or(u64::MAX))
        {
            return Err(SearchFailure::TooLarge);
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| Self::map_error(&error))?;
        if bytes.len() > max_bytes {
            return Err(SearchFailure::TooLarge);
        }
        Ok(bytes.to_vec())
    }

    /// Fetches an HTML results page and rejects blocked responses.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for a non-success status or a blocked marker, and
    /// `TooLarge` above the body cap.
    async fn get_html(
        &self,
        engine: SearchProvider,
        url: Url,
        referer: &str,
        blocked_markers: &[&str],
    ) -> Result<String, SearchFailure> {
        let site = url
            .scheme()
            .eq("https")
            .then(|| referer_site(&url, referer));
        let deadline = Self::retry_deadline();
        let response = self
            .send_with_retry(
                || {
                    navigation_headers(self.http.get(url.clone()), HTML_ACCEPT, site.clone())
                        .header("referer", referer)
                },
                deadline,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            self.note_engine_cooldown(engine, status.as_u16());
            tracing::debug!(
                ?engine,
                status = status.as_u16(),
                "search response rejected"
            );
            return Err(SearchFailure::Unavailable);
        }
        let bytes = Self::response_bytes(response).await?;
        search_response("html", status.as_u16(), bytes.len());
        let html = String::from_utf8_lossy(&bytes).into_owned();
        if blocked_markers.iter().any(|marker| html.contains(marker)) {
            return Err(SearchFailure::Unavailable);
        }
        Ok(html)
    }

    /// Queries the Tavily JSON API.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for a rejected status or error payload,
    /// `Malformed` for invalid JSON, and `TooLarge` above the body cap.
    pub(crate) async fn tavily_search(
        &self,
        url: &Url,
        key: &str,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mut body = json!({
            "api_key": key,
            "query": query,
            "max_results": limit,
            "search_depth": "basic",
        });
        if let Some(range) = recency.and_then(recency_tavily)
            && let Some(obj) = body.as_object_mut()
        {
            let _previous: Option<Value> = obj.insert("time_range".into(), json!(range));
        }
        let body_json = body.to_string();
        search_request("tavily", url, query);
        let deadline = Self::retry_deadline();
        let response = self
            .send_with_retry(
                || {
                    self.http
                        .post(url.clone())
                        .header("content-type", "application/json")
                        .body(body_json.clone())
                },
                deadline,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            self.note_engine_cooldown(SearchProvider::Tavily, status.as_u16());
            tracing::debug!(
                engine = "tavily",
                status = status.as_u16(),
                "search response rejected"
            );
            return Err(SearchFailure::Unavailable);
        }
        let bytes = Self::response_bytes(response).await?;
        search_response("tavily", status.as_u16(), bytes.len());
        let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
            tracing::debug!(%error, "search response body is not valid json");
            SearchFailure::Malformed
        })?;
        if value
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| !error.trim().is_empty())
        {
            return Err(SearchFailure::Unavailable);
        }
        Ok(value
            .get("results")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .take(limit)
            .map(|item| SearchHit {
                title: item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                url: item
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                snippet: item
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
            .collect())
    }

    /// Queries the Firecrawl JSON API.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for a rejected status or unsuccessful payload,
    /// `Malformed` for invalid JSON, and `TooLarge` above the body cap.
    pub(crate) async fn firecrawl_search(
        &self,
        url: &Url,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let is_v2 = url.path().contains("/v2/");
        let mut body = if is_v2 {
            json!({"query": query, "limit": limit, "sources": [{"type": "web"}]})
        } else {
            json!({"query": query, "limit": limit})
        };
        if let Some(tbs) = recency.and_then(recency_tbs)
            && let Some(obj) = body.as_object_mut()
        {
            let _previous: Option<Value> = obj.insert("tbs".into(), json!(tbs));
        }
        let body_json = body.to_string();
        search_request("firecrawl", url, query);
        let deadline = Self::retry_deadline();
        let response = self
            .send_with_retry(
                || {
                    self.http
                        .post(url.clone())
                        .header("content-type", "application/json")
                        .body(body_json.clone())
                },
                deadline,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            self.note_engine_cooldown(SearchProvider::Firecrawl, status.as_u16());
            tracing::debug!(
                engine = "firecrawl",
                status = status.as_u16(),
                "search response rejected"
            );
            return Err(SearchFailure::Unavailable);
        }
        let bytes = Self::response_bytes(response).await?;
        search_response("firecrawl", status.as_u16(), bytes.len());
        let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
            tracing::debug!(%error, "search response body is not valid json");
            SearchFailure::Malformed
        })?;
        if value.get("success").and_then(Value::as_bool) == Some(false) {
            return Err(SearchFailure::Unavailable);
        }
        let items = value
            .get("data")
            .and_then(|data| {
                data.as_array()
                    .or_else(|| data.get("web").and_then(Value::as_array))
            })
            .or_else(|| value.get("results").and_then(Value::as_array))
            .map_or(&[][..], Vec::as_slice);
        Ok(items
            .iter()
            .take(limit)
            .filter_map(|item| {
                let hit_url = item.get("url").and_then(Value::as_str)?;
                if hit_url.trim().is_empty() {
                    return None;
                }
                Some(SearchHit {
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(hit_url)
                        .to_owned(),
                    url: hit_url.to_owned(),
                    snippet: item
                        .get("description")
                        .or_else(|| item.get("snippet"))
                        .or_else(|| item.get("markdown"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                })
            })
            .collect())
    }

    /// Calls the Parallel MCP search tool.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for a rejected status, `Malformed` when the
    /// JSON-RPC envelope is missing, and `TooLarge` above the body cap.
    pub(crate) async fn parallel_mcp_search(
        &self,
        url: &Url,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mcp_query = match recency {
            Some("day" | "d") => format!("{query} (past day)"),
            Some("week" | "w") => format!("{query} (past week)"),
            Some("month" | "m") => format!("{query} (past month)"),
            Some("year" | "y") => format!("{query} (past year)"),
            _ => query.to_owned(),
        };
        let body = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "tools/call",
            "params": {
                "name": "web_search",
                "arguments": {
                    "objective": query,
                    "search_queries": [mcp_query],
                }
            }
        });
        let body_json = body.to_string();
        search_request("parallel", url, query);
        let deadline = Self::retry_deadline();
        let response = self
            .send_with_retry(
                || {
                    self.http
                        .post(url.clone())
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .header("user-agent", "omp/18.13.2")
                        .body(body_json.clone())
                },
                deadline,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            self.note_engine_cooldown(SearchProvider::Parallel, status.as_u16());
            tracing::debug!(
                engine = "parallel",
                status = status.as_u16(),
                "search response rejected"
            );
            return Err(SearchFailure::Unavailable);
        }
        let bytes = Self::response_bytes(response).await?;
        search_response("parallel", status.as_u16(), bytes.len());
        let result = parse_mcp_jsonrpc_result(&bytes).ok_or(SearchFailure::Malformed)?;
        Ok(parse_parallel_mcp_hits(&result, limit))
    }

    /// Calls the Exa MCP search tool.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for a rejected status, `Malformed` when the
    /// JSON-RPC envelope is missing, and `TooLarge` above the body cap.
    pub(crate) async fn exa_mcp_search(
        &self,
        url: &Url,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "tools/call",
            "params": {
                "name": "web_search_exa",
                "arguments": {
                    "query": query,
                    "numResults": limit,
                }
            }
        });
        let body_json = body.to_string();
        search_request("exa", url, query);
        let deadline = Self::retry_deadline();
        let response = self
            .send_with_retry(
                || {
                    self.http
                        .post(url.clone())
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .header("user-agent", USER_AGENT)
                        .body(body_json.clone())
                },
                deadline,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            self.note_engine_cooldown(SearchProvider::Exa, status.as_u16());
            tracing::debug!(
                engine = "exa",
                status = status.as_u16(),
                "search response rejected"
            );
            return Err(SearchFailure::Unavailable);
        }
        let bytes = Self::response_bytes(response).await?;
        search_response("exa", status.as_u16(), bytes.len());
        let result = parse_mcp_jsonrpc_result(&bytes).ok_or(SearchFailure::Malformed)?;
        Ok(parse_exa_mcp_hits(&result, limit))
    }

    /// Scrapes the `DuckDuckGo` HTML results page.
    ///
    /// # Errors
    ///
    /// Returns the failure reported by `get_html`.
    pub(crate) async fn ddg_search(
        &self,
        base_url: &Url,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mut url = base_url.clone();
        {
            let mut pairs = url.query_pairs_mut();
            {
                let _query: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("q", query);
            }
            if let Some(df) = recency.and_then(recency_ddg) {
                let _date: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("df", df);
            }
        }
        search_request("duckduckgo", &url, query);
        let html = self
            .get_html(
                SearchProvider::DuckDuckGo,
                url,
                "https://html.duckduckgo.com/",
                &["anomaly-modal", "anomaly.js"],
            )
            .await?;
        Ok(extract_search_results(&html, limit)
            .into_iter()
            .map(|(title, hit_url, snippet)| SearchHit {
                title,
                url: hit_url,
                snippet,
            })
            .collect())
    }

    /// Scrapes Startpage HTML results.
    ///
    /// # Errors
    ///
    /// Returns the failure reported by `get_html`.
    pub(crate) async fn startpage_search(
        &self,
        base_url: &Url,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mut url = base_url.clone();
        {
            let mut pairs = url.query_pairs_mut();
            {
                let _query: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("query", query);
            }
            if let Some(df) = recency.and_then(recency_ddg) {
                let _date: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("with_date", df);
            }
        }
        search_request("startpage", &url, query);
        let html = self
            .get_html(
                SearchProvider::Startpage,
                url,
                "https://www.startpage.com/",
                &["/sp/captcha", "anubis_challenge"],
            )
            .await?;
        Ok(extract_startpage_results(&html, limit))
    }

    /// Scrapes Mojeek HTML results.
    ///
    /// # Errors
    ///
    /// Returns the failure reported by `get_html`.
    pub(crate) async fn mojeek_search(
        &self,
        base_url: &Url,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mut url = base_url.clone();
        {
            let mut pairs = url.query_pairs_mut();
            {
                let _query: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("q", query);
            }
            {
                let _limit: &mut Serializer<'_, UrlQuery<'_>> =
                    pairs.append_pair("t", &limit.to_string());
            }
            {
                let _arc: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("arc", "none");
            }
            if let Some(since) = recency.and_then(recency_tavily) {
                let _since: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair("since", since);
            }
        }
        search_request("mojeek", &url, query);
        let html = self
            .get_html(
                SearchProvider::Mojeek,
                url,
                "https://www.mojeek.com/",
                &["altcha-widget", "sending automated queries"],
            )
            .await?;
        Ok(extract_mojeek_results(&html, limit))
    }

    /// Scrapes Ecosia HTML results.
    ///
    /// # Errors
    ///
    /// Returns the failure reported by `get_html`.
    pub(crate) async fn ecosia_search(
        &self,
        base_url: &Url,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let mut url = base_url.clone();
        {
            let _query: &mut Serializer<'_, UrlQuery<'_>> =
                url.query_pairs_mut().append_pair("q", query);
        }
        search_request("ecosia", &url, query);
        let html = self
            .get_html(
                SearchProvider::Ecosia,
                url,
                "https://www.ecosia.org/",
                &["Ecosia Firewall", "_cf_chl_opt"],
            )
            .await?;
        Ok(extract_ecosia_results(&html, limit))
    }
}
