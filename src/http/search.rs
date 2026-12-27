use std::{collections::HashSet, future::Future, pin::Pin};

use axum::{
    Router,
    extract::{Extension, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
};
use futures_util::future::try_join_all;
use redis::Client as RedisClient;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    AppState,
    auth::{AuthContext, authenticate},
    cache, success,
};
use crate::{
    config::SearchConfig,
    error::{ApiError, RequestMeta},
};

const MAX_SEARCH_CHARS: usize = 100;
const MAX_PAGE: i64 = 10_000;
const MAX_OFFSET: i64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchMode {
    Empty,
    PrefixOnly,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SearchQueryPlan {
    pub raw_normalized: String,
    pub mode: SearchMode,
    pub prefix_pattern: String,
    pub contains_pattern: String,
    pub tsquery: String,
    pub fuzzy_term: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SearchScope {
    All,
    MenuCategories,
    MenuItems,
    Customers,
    Users,
    VoidRefundLogs,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub(super) struct SuggestionItem {
    pub hash_id: Uuid,
    pub resource: String,
    pub label: String,
    pub subtitle: Option<String>,
    pub matched_field: String,
    pub match_kind: String,
    pub score: f64,
}

impl SearchQueryPlan {
    pub(super) fn build(
        raw: Option<String>,
        fuzzy_min_chars: usize,
        max_tokens: usize,
        meta: RequestMeta,
    ) -> Result<Self, ApiError> {
        let Some(normalized) = normalize_search_term(raw, meta)? else {
            return Ok(Self {
                raw_normalized: String::new(),
                mode: SearchMode::Empty,
                prefix_pattern: String::new(),
                contains_pattern: String::new(),
                tsquery: String::new(),
                fuzzy_term: None,
            });
        };

        let prefix = prefix_pattern(&normalized);
        let contains = contains_pattern(&normalized);
        let non_ws_chars = normalized.chars().filter(|ch| !ch.is_whitespace()).count();
        if non_ws_chars < fuzzy_min_chars {
            return Ok(Self {
                raw_normalized: normalized,
                mode: SearchMode::PrefixOnly,
                prefix_pattern: prefix,
                contains_pattern: contains,
                tsquery: String::new(),
                fuzzy_term: None,
            });
        }

        let tsquery = build_prefix_tsquery(&normalized, max_tokens);
        Ok(Self {
            fuzzy_term: Some(normalized.clone()),
            raw_normalized: normalized,
            mode: SearchMode::Full,
            prefix_pattern: prefix,
            contains_pattern: contains,
            tsquery,
        })
    }

    pub(super) fn build_with_config(
        raw: Option<String>,
        config: &SearchConfig,
        meta: RequestMeta,
    ) -> Result<Self, ApiError> {
        Self::build(raw, config.fuzzy_min_chars, config.max_query_tokens, meta)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.mode == SearchMode::Empty
    }
}

pub(super) fn normalize_search_term(
    search: Option<String>,
    meta: RequestMeta,
) -> Result<Option<String>, ApiError> {
    let Some(search) = search else {
        return Ok(None);
    };
    let trimmed = search.trim();
    if trimmed.chars().count() > MAX_SEARCH_CHARS {
        return Err(ApiError::validation(
            meta,
            "search must not exceed 100 characters.",
            "search",
        ));
    }
    if trimmed.is_empty() {
        return Ok(None);
    }
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(Some(collapsed.to_lowercase()))
}

pub(super) fn like_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(super) fn prefix_pattern(search: &str) -> String {
    format!("{}%", like_escape(search))
}

pub(super) fn contains_pattern(search: &str) -> String {
    format!("%{}%", like_escape(search))
}

pub(super) fn build_prefix_tsquery(normalized: &str, max_tokens: usize) -> String {
    normalized
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .take(max_tokens)
        .map(|token| format!("{token}:*"))
        .collect::<Vec<_>>()
        .join(" & ")
}

pub(super) fn parse_limit(
    limit: Option<i64>,
    default: i64,
    max: i64,
    meta: RequestMeta,
) -> Result<i64, ApiError> {
    match limit {
        Some(limit) if (1..=max).contains(&limit) => Ok(limit),
        Some(_) => Err(ApiError::validation(
            meta,
            "limit is outside the allowed range.",
            "limit",
        )),
        None => Ok(default.clamp(1, max)),
    }
}

pub(super) fn parse_page(page: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError> {
    match page {
        Some(page) if (1..=MAX_PAGE).contains(&page) => Ok(page),
        Some(_) => Err(ApiError::validation(
            meta,
            "page must be between 1 and 10000.",
            "page",
        )),
        None => Ok(1),
    }
}

pub(super) fn parse_offset(offset: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError> {
    match offset {
        Some(offset) if (0..=MAX_OFFSET).contains(&offset) => Ok(offset),
        Some(_) => Err(ApiError::validation(
            meta,
            "offset must be between 0 and 100000.",
            "offset",
        )),
        None => Ok(0),
    }
}

impl SearchScope {
    pub(super) fn parse(raw: Option<&str>, meta: RequestMeta) -> Result<Self, ApiError> {
        let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::All);
        };
        match raw.to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "menu_categories" => Ok(Self::MenuCategories),
            "menu_items" => Ok(Self::MenuItems),
            "customers" => Ok(Self::Customers),
            "users" => Ok(Self::Users),
            "void_refund_logs" => Ok(Self::VoidRefundLogs),
            _ => Err(ApiError::validation(
                meta,
                "scope must be one of all, menu_categories, menu_items, customers, users, or void_refund_logs.",
                "scope",
            )),
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::MenuCategories => "menu_categories",
            Self::MenuItems => "menu_items",
            Self::Customers => "customers",
            Self::Users => "users",
            Self::VoidRefundLogs => "void_refund_logs",
        }
    }

    pub(super) fn is_permitted(self, auth: &AuthContext) -> bool {
        match self {
            Self::MenuCategories | Self::MenuItems => {
                auth.has_permission("menu:read") || auth.has_permission("menu:write")
            }
            Self::Customers => {
                auth.has_permission("customers:read") || auth.has_permission("customers:write")
            }
            Self::Users => {
                auth.has_permission("users:manage") || auth.has_permission("system:admin")
            }
            Self::VoidRefundLogs => {
                auth.has_permission("invoices:read") || auth.has_permission("invoices:write")
            }
            Self::All => Self::concrete_scopes()
                .iter()
                .any(|scope| scope.is_permitted(auth)),
        }
    }

    pub(super) fn concrete_scopes() -> [Self; 5] {
        [
            Self::MenuItems,
            Self::MenuCategories,
            Self::Customers,
            Self::Users,
            Self::VoidRefundLogs,
        ]
    }

    pub(super) fn cache_namespace(self) -> &'static str {
        match self {
            Self::MenuCategories | Self::MenuItems => "menu",
            Self::Customers => "customers",
            Self::Users => "users",
            Self::VoidRefundLogs => "void_refund_logs",
            Self::All => "search",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SuggestionQuery {
    #[serde(alias = "search")]
    pub q: Option<String>,
    pub scope: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub(super) struct SuggestionResponse {
    pub query: String,
    pub scope: String,
    pub has_suggestions: bool,
    pub count: usize,
    pub suggestions: Vec<SuggestionItem>,
}

pub(super) trait SearchBackend: Send + Sync {
    fn fetch_scope_suggestions<'a>(
        &'a self,
        cafe_id: i64,
        scope: SearchScope,
        plan: &'a SearchQueryPlan,
        limit: i64,
        meta: RequestMeta,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SuggestionItem>, ApiError>> + Send + 'a>>;
}

pub(super) struct PostgresSearchBackend<'a> {
    pub pool: &'a PgPool,
    pub redis: &'a RedisClient,
}

impl SearchBackend for PostgresSearchBackend<'_> {
    fn fetch_scope_suggestions<'a>(
        &'a self,
        cafe_id: i64,
        scope: SearchScope,
        plan: &'a SearchQueryPlan,
        limit: i64,
        meta: RequestMeta,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SuggestionItem>, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            let namespace = scope.cache_namespace();
            let filter = format!(
                "suggest:{}:mode={:?}:q={}:limit={limit}",
                scope.as_str(),
                plan.mode,
                plan.raw_normalized
            );
            let cache_key = cache::versioned_key(self.redis, cafe_id, namespace, &filter).await;
            if let Some(key) = &cache_key
                && let Some(cached) = cache::get::<Vec<SuggestionItem>>(self.redis, key).await
            {
                return Ok(cached);
            }

            let rows = match scope {
                SearchScope::MenuCategories => {
                    fetch_category_suggestions(self.pool, cafe_id, plan, limit).await
                }
                SearchScope::MenuItems => {
                    fetch_menu_item_suggestions(self.pool, cafe_id, plan, limit).await
                }
                SearchScope::Customers => {
                    fetch_customer_suggestions(self.pool, cafe_id, plan, limit).await
                }
                SearchScope::Users => fetch_user_suggestions(self.pool, cafe_id, plan, limit).await,
                SearchScope::VoidRefundLogs => {
                    fetch_void_refund_suggestions(self.pool, cafe_id, plan, limit).await
                }
                SearchScope::All => Ok(Vec::new()),
            }
            .map_err(|error| ApiError::internal(meta, error))?;

            let items = rows
                .iter()
                .map(|row| map_suggestion_row(scope.as_str(), row))
                .collect::<Result<Vec<_>, sqlx::Error>>()
                .map_err(|error| ApiError::internal(meta, error))?;

            if let Some(key) = &cache_key {
                cache::set(self.redis, key, &items).await;
            }
            Ok(items)
        })
    }
}

fn map_suggestion_row(
    resource: &'static str,
    row: &sqlx::postgres::PgRow,
) -> Result<SuggestionItem, sqlx::Error> {
    Ok(SuggestionItem {
        hash_id: row.try_get("hash_id")?,
        resource: resource.to_owned(),
        label: row.try_get("label")?,
        subtitle: row.try_get("subtitle")?,
        matched_field: row.try_get("matched_field")?,
        match_kind: row.try_get("match_kind")?,
        score: row.try_get("score")?,
    })
}

async fn fetch_category_suggestions(
    pool: &PgPool,
    cafe_id: i64,
    plan: &SearchQueryPlan,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    match plan.mode {
        SearchMode::Empty => Ok(Vec::new()),
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id,
                       name AS label,
                       CASE WHEN is_active THEN 'Category' ELSE 'Category (inactive)' END AS subtitle,
                       'name'::text AS matched_field,
                       CASE WHEN lower(name) = $3 THEN 'exact' ELSE 'prefix' END AS match_kind,
                       CASE WHEN lower(name) = $3 THEN 1.0::float8 ELSE 0.95::float8 END AS score
                FROM menu_categories
                WHERE cafe_id = $1 AND lower(name) LIKE $2 ESCAPE E'\\'
                ORDER BY score DESC, position ASC, name ASC
                LIMIT $4
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id,
                       name AS label,
                       CASE WHEN is_active THEN 'Category' ELSE 'Category (inactive)' END AS subtitle,
                       'name'::text AS matched_field,
                       CASE
                           WHEN lower(name) = $3 THEN 'exact'
                           WHEN lower(name) LIKE $4 ESCAPE E'\\' THEN 'prefix'
                           WHEN lower(name) LIKE $2 ESCAPE E'\\' THEN 'substring'
                           ELSE 'fuzzy'
                       END AS match_kind,
                       CASE
                           WHEN lower(name) = $3 THEN 1.0::float8
                           WHEN lower(name) LIKE $4 ESCAPE E'\\' THEN 0.92::float8
                           WHEN lower(name) LIKE $2 ESCAPE E'\\'
                               THEN (0.80 + 0.08 * LEAST(similarity(lower(name), $3)::float8, 1.0::float8))::float8
                           ELSE (0.70 * GREATEST(similarity(lower(name), $3), word_similarity($3, lower(name))))::float8
                       END AS score
                FROM menu_categories
                WHERE cafe_id = $1
                  AND (lower(name) LIKE $2 ESCAPE E'\\' OR lower(name) % $3 OR $3 <% lower(name))
                ORDER BY score DESC, position ASC, name ASC
                LIMIT $5
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.contains_pattern)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
}

async fn fetch_menu_item_suggestions(
    pool: &PgPool,
    cafe_id: i64,
    plan: &SearchQueryPlan,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    match plan.mode {
        SearchMode::Empty => Ok(Vec::new()),
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT i.hash_id,
                       i.name AS label,
                       NULLIF(CONCAT_WS(' · ', c.name, i.selling_price::text, CASE WHEN NOT i.is_today_available THEN 'Sold out' ELSE NULL END), '') AS subtitle,
                       'name'::text AS matched_field,
                       CASE WHEN lower(i.name) = $3 THEN 'exact' ELSE 'prefix' END AS match_kind,
                       CASE WHEN lower(i.name) = $3 THEN 1.0::float8 ELSE 0.95::float8 END AS score
                FROM menu_items i
                LEFT JOIN menu_categories c ON c.id = i.category_id
                WHERE i.cafe_id = $1 AND lower(i.name) LIKE $2 ESCAPE E'\\'
                ORDER BY score DESC, i.sort_order_index ASC, i.name ASC
                LIMIT $4
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT i.hash_id,
                       i.name AS label,
                       NULLIF(CONCAT_WS(' · ', c.name, i.selling_price::text, CASE WHEN NOT i.is_today_available THEN 'Sold out' ELSE NULL END), '') AS subtitle,
                       CASE
                           WHEN lower(i.name) LIKE $2 ESCAPE E'\\'
                                OR lower(i.name) % $4
                                OR $4 <% lower(i.name) THEN 'name'
                           ELSE 'description'
                       END AS matched_field,
                       CASE
                           WHEN lower(i.name) = $4 THEN 'exact'
                           WHEN lower(i.name) LIKE $5 ESCAPE E'\\' THEN 'prefix'
                           WHEN lower(i.name) LIKE $2 ESCAPE E'\\' THEN 'substring'
                           WHEN (
                               $3 <> ''
                               AND to_tsvector('simple', COALESCE(i.name, '') || ' ' || COALESCE(i.description, ''))
                                   @@ to_tsquery('simple', $3)
                           ) THEN 'full_text'
                           ELSE 'fuzzy'
                       END AS match_kind,
                       CASE
                           WHEN lower(i.name) = $4 THEN 1.0::float8
                           WHEN lower(i.name) LIKE $5 ESCAPE E'\\' THEN 0.92::float8
                           WHEN lower(i.name) LIKE $2 ESCAPE E'\\'
                               THEN (0.80 + 0.08 * LEAST(similarity(lower(i.name), $4)::float8, 1.0::float8))::float8
                           WHEN (
                               $3 <> ''
                               AND to_tsvector('simple', COALESCE(i.name, '') || ' ' || COALESCE(i.description, ''))
                                   @@ to_tsquery('simple', $3)
                           ) THEN 0.76::float8
                           ELSE (0.70 * GREATEST(similarity(lower(i.name), $4), word_similarity($4, lower(i.name))))::float8
                       END AS score
                FROM menu_items i
                LEFT JOIN menu_categories c ON c.id = i.category_id
                WHERE i.cafe_id = $1
                  AND (
                      lower(i.name) LIKE $2 ESCAPE E'\\'
                      OR (
                          $3 <> ''
                          AND to_tsvector('simple', COALESCE(i.name, '') || ' ' || COALESCE(i.description, ''))
                              @@ to_tsquery('simple', $3)
                      )
                      OR lower(i.name) % $4
                      OR $4 <% lower(i.name)
                  )
                ORDER BY score DESC, i.sort_order_index ASC, i.name ASC
                LIMIT $6
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.contains_pattern)
            .bind(&plan.tsquery)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
}

async fn fetch_customer_suggestions(
    pool: &PgPool,
    cafe_id: i64,
    plan: &SearchQueryPlan,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    match plan.mode {
        SearchMode::Empty => Ok(Vec::new()),
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id,
                       COALESCE(NULLIF(trim(name), ''), iso_code || ' ' || phone_number) AS label,
                       NULLIF(CONCAT_WS(' · ', iso_code || ' ' || phone_number, email), '') AS subtitle,
                       CASE
                           WHEN lower(COALESCE(name, '')) LIKE $2 ESCAPE E'\\' THEN 'name'
                           WHEN phone_number LIKE $2 ESCAPE E'\\' THEN 'phone_number'
                           ELSE 'email'
                       END AS matched_field,
                       CASE
                           WHEN lower(COALESCE(name, '')) = $3 OR phone_number = $3 OR lower(COALESCE(email, '')) = $3 THEN 'exact'
                           ELSE 'prefix'
                       END AS match_kind,
                       CASE
                           WHEN lower(COALESCE(name, '')) = $3 OR phone_number = $3 OR lower(COALESCE(email, '')) = $3 THEN 1.0::float8
                           ELSE 0.95::float8
                       END AS score
                FROM customers
                WHERE cafe_id = $1
                  AND (lower(name) LIKE $2 ESCAPE E'\\'
                       OR phone_number LIKE $2 ESCAPE E'\\'
                       OR lower(email) LIKE $2 ESCAPE E'\\')
                ORDER BY score DESC, updated_at DESC
                LIMIT $4
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id,
                       COALESCE(NULLIF(trim(name), ''), iso_code || ' ' || phone_number) AS label,
                       NULLIF(CONCAT_WS(' · ', iso_code || ' ' || phone_number, email), '') AS subtitle,
                       CASE
                           WHEN lower(COALESCE(name, '')) LIKE $2 ESCAPE E'\\'
                                OR (name IS NOT NULL AND (lower(name) % $3 OR $3 <% lower(name))) THEN 'name'
                           WHEN phone_number LIKE $2 ESCAPE E'\\' OR phone_number % $3 THEN 'phone_number'
                           ELSE 'email'
                       END AS matched_field,
                       CASE
                           WHEN lower(COALESCE(name, '')) = $3 OR phone_number = $3 OR lower(COALESCE(email, '')) = $3 THEN 'exact'
                           WHEN lower(COALESCE(name, '')) LIKE $4 ESCAPE E'\\'
                                OR phone_number LIKE $4 ESCAPE E'\\'
                                OR lower(COALESCE(email, '')) LIKE $4 ESCAPE E'\\' THEN 'prefix'
                           WHEN lower(COALESCE(name, '')) LIKE $2 ESCAPE E'\\'
                                OR phone_number LIKE $2 ESCAPE E'\\'
                                OR lower(COALESCE(email, '')) LIKE $2 ESCAPE E'\\' THEN 'substring'
                           ELSE 'fuzzy'
                       END AS match_kind,
                       CASE
                           WHEN lower(COALESCE(name, '')) = $3 OR phone_number = $3 OR lower(COALESCE(email, '')) = $3 THEN 1.0::float8
                           WHEN lower(COALESCE(name, '')) LIKE $4 ESCAPE E'\\'
                                OR phone_number LIKE $4 ESCAPE E'\\'
                                OR lower(COALESCE(email, '')) LIKE $4 ESCAPE E'\\' THEN 0.92::float8
                           WHEN lower(COALESCE(name, '')) LIKE $2 ESCAPE E'\\'
                                OR phone_number LIKE $2 ESCAPE E'\\'
                                OR lower(COALESCE(email, '')) LIKE $2 ESCAPE E'\\' THEN 0.82::float8
                           ELSE (0.70 * GREATEST(
                               COALESCE(similarity(lower(name), $3)::float8, 0.0::float8),
                               COALESCE(word_similarity($3, lower(name))::float8, 0.0::float8),
                               similarity(phone_number, $3)::float8,
                               COALESCE(similarity(lower(email), $3)::float8, 0.0::float8)
                           ))::float8
                       END AS score
                FROM customers
                WHERE cafe_id = $1
                  AND (
                      lower(name) LIKE $2 ESCAPE E'\\'
                      OR phone_number LIKE $2 ESCAPE E'\\'
                      OR lower(email) LIKE $2 ESCAPE E'\\'
                      OR (name IS NOT NULL AND (lower(name) % $3 OR $3 <% lower(name)))
                      OR (email IS NOT NULL AND (lower(email) % $3 OR $3 <% lower(email)))
                      OR phone_number % $3
                  )
                ORDER BY score DESC, updated_at DESC
                LIMIT $5
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.contains_pattern)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
}

async fn fetch_user_suggestions(
    pool: &PgPool,
    cafe_id: i64,
    plan: &SearchQueryPlan,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    match plan.mode {
        SearchMode::Empty => Ok(Vec::new()),
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id,
                       first_name || ' ' || last_name AS label,
                       NULLIF(CONCAT_WS(' · ', '@' || username, email, CASE WHEN NOT is_active THEN 'Inactive' ELSE NULL END), '') AS subtitle,
                       CASE
                           WHEN lower(username) LIKE $2 ESCAPE E'\\' THEN 'username'
                           WHEN lower(email) LIKE $2 ESCAPE E'\\' THEN 'email'
                           WHEN COALESCE(phone_number, '') LIKE $2 ESCAPE E'\\' THEN 'phone_number'
                           ELSE 'name'
                       END AS matched_field,
                       CASE
                           WHEN lower(username) = $3 OR lower(email) = $3 OR lower(first_name || ' ' || last_name) = $3 THEN 'exact'
                           ELSE 'prefix'
                       END AS match_kind,
                       CASE
                           WHEN lower(username) = $3 OR lower(email) = $3 OR lower(first_name || ' ' || last_name) = $3 THEN 1.0::float8
                           ELSE 0.95::float8
                       END AS score
                FROM user_logins
                WHERE cafe_id = $1
                  AND (lower(first_name) LIKE $2 ESCAPE E'\\'
                       OR lower(last_name) LIKE $2 ESCAPE E'\\'
                       OR lower(username) LIKE $2 ESCAPE E'\\'
                       OR lower(email) LIKE $2 ESCAPE E'\\'
                       OR phone_number LIKE $2 ESCAPE E'\\'
                       OR lower(iso_code) LIKE $2 ESCAPE E'\\')
                ORDER BY score DESC, created_at DESC, id DESC
                LIMIT $4
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id,
                       first_name || ' ' || last_name AS label,
                       NULLIF(CONCAT_WS(' · ', '@' || username, email, CASE WHEN NOT is_active THEN 'Inactive' ELSE NULL END), '') AS subtitle,
                       CASE
                           WHEN lower(username) LIKE $2 ESCAPE E'\\' THEN 'username'
                           WHEN lower(email) LIKE $2 ESCAPE E'\\' THEN 'email'
                           WHEN COALESCE(phone_number, '') LIKE $2 ESCAPE E'\\' THEN 'phone_number'
                           ELSE 'name'
                       END AS matched_field,
                       CASE
                           WHEN lower(username) = $3 OR lower(email) = $3 OR lower(first_name || ' ' || last_name) = $3 THEN 'exact'
                           WHEN lower(first_name) LIKE $4 ESCAPE E'\\'
                                OR lower(last_name) LIKE $4 ESCAPE E'\\'
                                OR lower(username) LIKE $4 ESCAPE E'\\'
                                OR lower(email) LIKE $4 ESCAPE E'\\' THEN 'prefix'
                           WHEN (
                               lower(first_name) || ' ' || lower(last_name) || ' '
                               || lower(username) || ' ' || lower(email) || ' '
                               || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                           ) LIKE $2 ESCAPE E'\\' THEN 'substring'
                           ELSE 'fuzzy'
                       END AS match_kind,
                       CASE
                           WHEN lower(username) = $3 OR lower(email) = $3 OR lower(first_name || ' ' || last_name) = $3 THEN 1.0::float8
                           WHEN lower(first_name) LIKE $4 ESCAPE E'\\'
                                OR lower(last_name) LIKE $4 ESCAPE E'\\'
                                OR lower(username) LIKE $4 ESCAPE E'\\'
                                OR lower(email) LIKE $4 ESCAPE E'\\' THEN 0.92::float8
                           WHEN (
                               lower(first_name) || ' ' || lower(last_name) || ' '
                               || lower(username) || ' ' || lower(email) || ' '
                               || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                           ) LIKE $2 ESCAPE E'\\' THEN 0.82::float8
                           ELSE (0.70 * word_similarity(
                               $3,
                               lower(first_name) || ' ' || lower(last_name) || ' '
                               || lower(username) || ' ' || lower(email) || ' '
                               || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                           ))::float8
                       END AS score
                FROM user_logins
                WHERE cafe_id = $1
                  AND (
                      (
                          lower(first_name) || ' ' || lower(last_name) || ' '
                          || lower(username) || ' ' || lower(email) || ' '
                          || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                      ) LIKE $2 ESCAPE E'\\'
                      OR (
                          lower(first_name) || ' ' || lower(last_name) || ' '
                          || lower(username) || ' ' || lower(email) || ' '
                          || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                      ) % $3
                      OR $3 <% (
                          lower(first_name) || ' ' || lower(last_name) || ' '
                          || lower(username) || ' ' || lower(email) || ' '
                          || COALESCE(phone_number, '') || ' ' || lower(iso_code)
                      )
                  )
                ORDER BY score DESC, created_at DESC, id DESC
                LIMIT $5
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.contains_pattern)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
}

async fn fetch_void_refund_suggestions(
    pool: &PgPool,
    cafe_id: i64,
    plan: &SearchQueryPlan,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    match plan.mode {
        SearchMode::Empty => Ok(Vec::new()),
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id,
                       COALESCE(NULLIF(trim(item_name), ''), reason_label) AS label,
                       NULLIF(CONCAT_WS(' · ', event_type, reason_label, table_name), '') AS subtitle,
                       CASE
                           WHEN lower(COALESCE(item_name, '')) LIKE $2 ESCAPE E'\\' THEN 'item_name'
                           WHEN lower(reason_label) LIKE $2 ESCAPE E'\\' THEN 'reason_label'
                           WHEN lower(COALESCE(table_name, '')) LIKE $2 ESCAPE E'\\' THEN 'table_name'
                           ELSE 'custom_notes'
                       END AS matched_field,
                       CASE
                           WHEN lower(reason_label) = $3 OR lower(COALESCE(item_name, '')) = $3 THEN 'exact'
                           ELSE 'prefix'
                       END AS match_kind,
                       CASE
                           WHEN lower(reason_label) = $3 OR lower(COALESCE(item_name, '')) = $3 THEN 1.0::float8
                           ELSE 0.95::float8
                       END AS score
                FROM void_refund_logs
                WHERE cafe_id = $1
                  AND (
                      lower(reason_label) LIKE $2 ESCAPE E'\\'
                      OR lower(COALESCE(item_name, '')) LIKE $2 ESCAPE E'\\'
                      OR lower(COALESCE(table_name, '')) LIKE $2 ESCAPE E'\\'
                      OR lower(COALESCE(custom_notes, '')) LIKE $2 ESCAPE E'\\'
                  )
                ORDER BY score DESC, created_at DESC, id DESC
                LIMIT $4
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id,
                       COALESCE(NULLIF(trim(item_name), ''), reason_label) AS label,
                       NULLIF(CONCAT_WS(' · ', event_type, reason_label, table_name), '') AS subtitle,
                       CASE
                           WHEN lower(COALESCE(item_name, '')) LIKE $2 ESCAPE E'\\' THEN 'item_name'
                           WHEN lower(reason_label) LIKE $2 ESCAPE E'\\' THEN 'reason_label'
                           WHEN lower(COALESCE(table_name, '')) LIKE $2 ESCAPE E'\\' THEN 'table_name'
                           ELSE 'custom_notes'
                       END AS matched_field,
                       CASE
                           WHEN lower(reason_label) = $4 OR lower(COALESCE(item_name, '')) = $4 THEN 'exact'
                           WHEN lower(reason_label) LIKE $5 ESCAPE E'\\'
                                OR lower(COALESCE(item_name, '')) LIKE $5 ESCAPE E'\\' THEN 'prefix'
                           WHEN (
                               lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                               || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                           ) LIKE $2 ESCAPE E'\\' THEN 'substring'
                           WHEN (
                               $3 <> ''
                               AND to_tsvector(
                                   'simple',
                                   COALESCE(reason_label, '') || ' ' || COALESCE(item_name, '') || ' '
                                   || COALESCE(table_name, '') || ' ' || COALESCE(custom_notes, '')
                               ) @@ to_tsquery('simple', $3)
                           ) THEN 'full_text'
                           ELSE 'fuzzy'
                       END AS match_kind,
                       CASE
                           WHEN lower(reason_label) = $4 OR lower(COALESCE(item_name, '')) = $4 THEN 1.0::float8
                           WHEN lower(reason_label) LIKE $5 ESCAPE E'\\'
                                OR lower(COALESCE(item_name, '')) LIKE $5 ESCAPE E'\\' THEN 0.92::float8
                           WHEN (
                               lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                               || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                           ) LIKE $2 ESCAPE E'\\' THEN 0.82::float8
                           WHEN (
                               $3 <> ''
                               AND to_tsvector(
                                   'simple',
                                   COALESCE(reason_label, '') || ' ' || COALESCE(item_name, '') || ' '
                                   || COALESCE(table_name, '') || ' ' || COALESCE(custom_notes, '')
                               ) @@ to_tsquery('simple', $3)
                           ) THEN 0.76::float8
                           ELSE (0.70 * word_similarity(
                               $4,
                               lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                               || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                           ))::float8
                       END AS score
                FROM void_refund_logs
                WHERE cafe_id = $1
                  AND (
                      (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      ) LIKE $2 ESCAPE E'\\'
                      OR (
                          $3 <> ''
                          AND to_tsvector(
                              'simple',
                              COALESCE(reason_label, '') || ' ' || COALESCE(item_name, '') || ' '
                              || COALESCE(table_name, '') || ' ' || COALESCE(custom_notes, '')
                          ) @@ to_tsquery('simple', $3)
                      )
                      OR (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      ) % $4
                      OR $4 <% (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      )
                  )
                ORDER BY score DESC, created_at DESC, id DESC
                LIMIT $6
                "#,
            )
            .bind(cafe_id)
            .bind(&plan.contains_pattern)
            .bind(&plan.tsquery)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
}

pub(super) async fn execute_suggestions(
    backend: &dyn SearchBackend,
    config: &SearchConfig,
    auth: &AuthContext,
    query: SuggestionQuery,
    meta: RequestMeta,
) -> Result<SuggestionResponse, ApiError> {
    let scope = SearchScope::parse(query.scope.as_deref(), meta)?;
    if !scope.is_permitted(auth) {
        return Err(ApiError::forbidden(meta));
    }
    let limit = parse_limit(
        query.limit,
        config.suggestion_limit,
        config.max_suggestion_limit,
        meta,
    )?;
    let plan = SearchQueryPlan::build_with_config(query.q, config, meta)?;
    if plan.is_empty() {
        return Ok(SuggestionResponse {
            query: String::new(),
            scope: scope.as_str().to_owned(),
            has_suggestions: false,
            count: 0,
            suggestions: Vec::new(),
        });
    }

    let raw_items = if scope == SearchScope::All {
        let permitted_scopes: Vec<SearchScope> = SearchScope::concrete_scopes()
            .into_iter()
            .filter(|candidate| candidate.is_permitted(auth))
            .collect();
        let futures = permitted_scopes.into_iter().map(|candidate| {
            backend.fetch_scope_suggestions(auth.cafe_id, candidate, &plan, limit, meta)
        });
        try_join_all(futures).await?.into_iter().flatten().collect()
    } else {
        backend
            .fetch_scope_suggestions(auth.cafe_id, scope, &plan, limit, meta)
            .await?
    };

    let suggestions = merge_and_rank_suggestions(raw_items, limit as usize);
    let count = suggestions.len();
    Ok(SuggestionResponse {
        query: plan.raw_normalized,
        scope: scope.as_str().to_owned(),
        has_suggestions: count > 0,
        count,
        suggestions,
    })
}

fn suggestion_routes() -> Router<AppState> {
    Router::new().route("/api/v1/search/suggestions", get(suggest))
}

pub fn routes(state: AppState) -> Router<AppState> {
    suggestion_routes().route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn suggest(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<SuggestionQuery>,
) -> Result<Response, ApiError> {
    let backend = PostgresSearchBackend {
        pool: &state.pool,
        redis: &state.redis,
    };
    let response = execute_suggestions(&backend, &state.search, &auth, query, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Search suggestions retrieved successfully.",
        response,
    ))
}

fn match_kind_priority(match_kind: &str) -> u8 {
    match match_kind {
        "exact" => 4,
        "prefix" => 3,
        "substring" | "full_text" => 2,
        "fuzzy" => 1,
        _ => 0,
    }
}

pub(super) fn merge_and_rank_suggestions(
    mut items: Vec<SuggestionItem>,
    limit: usize,
) -> Vec<SuggestionItem> {
    items.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                match_kind_priority(&b.match_kind).cmp(&match_kind_priority(&a.match_kind))
            })
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.resource.cmp(&b.resource))
            .then_with(|| a.hash_id.cmp(&b.hash_id))
    });
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert((item.resource.clone(), item.hash_id)));
    items.truncate(limit);
    items
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        SearchMode, SearchQueryPlan, SearchScope, SuggestionItem, merge_and_rank_suggestions,
        parse_limit, parse_offset, parse_page,
    };
    use crate::error::RequestMeta;

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn query_plan_tiers_empty_short_and_full_inputs() {
        let empty = SearchQueryPlan::build(Some("   ".to_owned()), 3, 8, meta()).unwrap();
        assert_eq!(empty.mode, SearchMode::Empty);
        assert!(empty.raw_normalized.is_empty());
        assert_eq!(empty.fuzzy_term, None);

        let short = SearchQueryPlan::build(Some(" La ".to_owned()), 3, 8, meta()).unwrap();
        assert_eq!(short.mode, SearchMode::PrefixOnly);
        assert_eq!(short.raw_normalized, "la");
        assert_eq!(short.prefix_pattern, "la%");
        assert_eq!(short.contains_pattern, "%la%");
        assert!(short.tsquery.is_empty());
        assert_eq!(short.fuzzy_term, None);

        let full =
            SearchQueryPlan::build(Some("  Iced   Latte  ".to_owned()), 3, 8, meta()).unwrap();
        assert_eq!(full.mode, SearchMode::Full);
        assert_eq!(full.raw_normalized, "iced latte");
        assert_eq!(full.prefix_pattern, "iced latte%");
        assert_eq!(full.contains_pattern, "%iced latte%");
        assert_eq!(full.tsquery, "iced:* & latte:*");
        assert_eq!(full.fuzzy_term.as_deref(), Some("iced latte"));
    }

    #[test]
    fn query_plan_sanitizes_sql_operators_and_punctuation_in_tsquery() {
        let plan =
            SearchQueryPlan::build(Some(r"Tea_50% & (Hot) 'Chai'!\".to_owned()), 3, 8, meta())
                .unwrap();
        assert_eq!(plan.mode, SearchMode::Full);
        assert_eq!(plan.prefix_pattern, r"tea\_50\% & (hot) 'chai'!\\%");
        assert_eq!(plan.tsquery, "tea:* & 50:* & hot:* & chai:*");

        let punct = SearchQueryPlan::build(Some("!@#$".to_owned()), 3, 8, meta()).unwrap();
        assert_eq!(punct.mode, SearchMode::Full);
        assert!(punct.tsquery.is_empty());
    }

    #[test]
    fn query_plan_caps_tokens_and_rejects_overlong_input() {
        let many = "one two three four five six seven eight nine ten".to_owned();
        let plan = SearchQueryPlan::build(Some(many), 3, 8, meta()).unwrap();
        assert_eq!(
            plan.tsquery,
            "one:* & two:* & three:* & four:* & five:* & six:* & seven:* & eight:*"
        );
        assert!(SearchQueryPlan::build(Some("x".repeat(101)), 3, 8, meta()).is_err());
    }

    #[test]
    fn pagination_and_scope_validators_enforce_bounds() {
        assert_eq!(parse_limit(None, 100, 500, meta()).unwrap(), 100);
        assert_eq!(parse_limit(Some(25), 100, 500, meta()).unwrap(), 25);
        assert!(parse_limit(Some(0), 100, 500, meta()).is_err());
        assert!(parse_limit(Some(501), 100, 500, meta()).is_err());

        assert_eq!(parse_page(None, meta()).unwrap(), 1);
        assert!(parse_page(Some(0), meta()).is_err());
        assert!(parse_page(Some(10_001), meta()).is_err());

        assert_eq!(parse_offset(None, meta()).unwrap(), 0);
        assert!(parse_offset(Some(-1), meta()).is_err());
        assert!(parse_offset(Some(100_001), meta()).is_err());

        assert_eq!(SearchScope::parse(None, meta()).unwrap(), SearchScope::All);
        assert_eq!(
            SearchScope::parse(Some("menu_items"), meta()).unwrap(),
            SearchScope::MenuItems
        );
        assert!(SearchScope::parse(Some("orders"), meta()).is_err());
    }

    #[test]
    fn merge_and_rank_suggestions_orders_deterministically_and_caps_limit() {
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let id_c = Uuid::new_v4();
        let merged = merge_and_rank_suggestions(
            vec![
                SuggestionItem {
                    hash_id: id_c,
                    resource: "menu_items".to_owned(),
                    label: "Cappuccino".to_owned(),
                    subtitle: None,
                    matched_field: "name".to_owned(),
                    match_kind: "fuzzy".to_owned(),
                    score: 0.45,
                },
                SuggestionItem {
                    hash_id: id_a,
                    resource: "menu_items".to_owned(),
                    label: "Iced Latte".to_owned(),
                    subtitle: None,
                    matched_field: "name".to_owned(),
                    match_kind: "substring".to_owned(),
                    score: 0.80,
                },
                SuggestionItem {
                    hash_id: id_b,
                    resource: "menu_items".to_owned(),
                    label: "Latte".to_owned(),
                    subtitle: None,
                    matched_field: "name".to_owned(),
                    match_kind: "exact".to_owned(),
                    score: 1.0,
                },
            ],
            2,
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].hash_id, id_b);
        assert_eq!(merged[1].hash_id, id_a);
    }

    #[tokio::test]
    async fn suggestions_route_validates_inputs_and_enforces_rbac() {
        use axum::{
            Extension,
            body::Body,
            http::{Request, StatusCode},
        };
        use sqlx::postgres::PgPoolOptions;
        use tower::ServiceExt;

        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://localhost/coozy")
            .expect("valid lazy URL");
        let redis = redis::Client::open("redis://127.0.0.1/").expect("valid redis URL");
        let tokens = crate::security::TokenService::new(
            b"development-only-test-secret-at-least-32-bytes",
            "coozy-test",
            "coozy-client-test",
            900,
        )
        .expect("valid key");
        let state = crate::http::AppState::new(
            pool,
            redis,
            tokens,
            crate::config::RateLimitConfig::default(),
            Vec::new(),
        );

        let menu_only_app = super::suggestion_routes()
            .with_state(state.clone())
            .layer(Extension(super::AuthContext::for_test(
                1,
                &["waiter"],
                &["menu:read"],
            )))
            .layer(Extension(meta()));

        let forbidden_scope = menu_only_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?scope=customers&q=rah")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(forbidden_scope.status(), StatusCode::FORBIDDEN);

        let bad_scope = menu_only_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?scope=orders&q=lat")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_scope.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let bad_limit = menu_only_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?limit=26&q=lat")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_limit.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let empty_ok = menu_only_app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?q=%20%20")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_ok.status(), StatusCode::OK);
        let body = axum::body::to_bytes(empty_ok.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["data"]["has_suggestions"], false);
        assert_eq!(json["data"]["count"], 0);
        assert_eq!(json["data"]["suggestions"], serde_json::json!([]));

        let no_perms_app = super::suggestion_routes()
            .with_state(state)
            .layer(Extension(super::AuthContext::for_test(
                2,
                &["staff"],
                &["orders:read"],
            )))
            .layer(Extension(meta()));
        let denied_all = no_perms_app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?q=lat")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied_all.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn suggestions_all_scope_queries_only_permitted_scopes_and_ranks_results() {
        use std::{collections::HashMap, future::Future, pin::Pin, sync::Mutex};

        struct StubSearchBackend {
            records: HashMap<super::SearchScope, Vec<SuggestionItem>>,
            queried: Mutex<Vec<super::SearchScope>>,
        }

        impl super::SearchBackend for StubSearchBackend {
            fn fetch_scope_suggestions<'a>(
                &'a self,
                _cafe_id: i64,
                scope: super::SearchScope,
                _plan: &'a SearchQueryPlan,
                _limit: i64,
                _meta: RequestMeta,
            ) -> Pin<
                Box<
                    dyn Future<Output = Result<Vec<SuggestionItem>, crate::error::ApiError>>
                        + Send
                        + 'a,
                >,
            > {
                Box::pin(async move {
                    self.queried.lock().unwrap().push(scope);
                    Ok(self.records.get(&scope).cloned().unwrap_or_default())
                })
            }
        }

        let mut records = HashMap::new();
        records.insert(
            super::SearchScope::MenuItems,
            vec![SuggestionItem {
                hash_id: Uuid::new_v4(),
                resource: "menu_items".to_owned(),
                label: "Iced Latte".to_owned(),
                subtitle: Some("Coffee · 180.00".to_owned()),
                matched_field: "name".to_owned(),
                match_kind: "substring".to_owned(),
                score: 0.80,
            }],
        );
        records.insert(
            super::SearchScope::Customers,
            vec![SuggestionItem {
                hash_id: Uuid::new_v4(),
                resource: "customers".to_owned(),
                label: "Latika Rao".to_owned(),
                subtitle: Some("+91 9822019283".to_owned()),
                matched_field: "name".to_owned(),
                match_kind: "prefix".to_owned(),
                score: 0.90,
            }],
        );
        records.insert(
            super::SearchScope::Users,
            vec![SuggestionItem {
                hash_id: Uuid::new_v4(),
                resource: "users".to_owned(),
                label: "Lathe Admin".to_owned(),
                subtitle: None,
                matched_field: "name".to_owned(),
                match_kind: "exact".to_owned(),
                score: 1.00,
            }],
        );

        let backend = StubSearchBackend {
            records,
            queried: Mutex::new(Vec::new()),
        };
        let auth = super::AuthContext::for_test(5, &["cashier"], &["menu:read", "customers:read"]);
        let response = super::execute_suggestions(
            &backend,
            &crate::config::SearchConfig::default(),
            &auth,
            super::SuggestionQuery {
                q: Some("lat".to_owned()),
                scope: None,
                limit: Some(2),
            },
            meta(),
        )
        .await
        .unwrap();

        let queried = backend.queried.lock().unwrap();
        assert!(!queried.contains(&super::SearchScope::Users));
        assert!(queried.contains(&super::SearchScope::MenuItems));
        assert!(queried.contains(&super::SearchScope::Customers));
        assert!(response.has_suggestions);
        assert_eq!(response.count, 2);
        assert_eq!(response.suggestions[0].label, "Latika Rao");
        assert_eq!(response.suggestions[1].label, "Iced Latte");
    }
}
