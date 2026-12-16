//! The funnel: folders, taste rules, picks, and what an outlet was sent.
//!
//! Everything here reads and writes the app's own tables (`rss_folders`,
//! `rss_feed_folders`, `rss_classifiers`, `rss_article_feedback`, `rss_tags`),
//! so the desktop app shows and edits the same folders, rules and sent-marks.
//! Nothing is kept beside the library.
//!
//! A pick is an article from a folder's feeds, recent, not yet sent to the
//! asking outlet, ranked by the library's like/dislike rules. Two departures
//! from the app's own intelligence score, both deliberate:
//!
//! * the app floors a net-negative score at zero, so a disliked article ranks
//!   with one no rule touched; here a net-negative article (or one thumbed
//!   down in the app) is left out;
//! * a `feed` rule counts only for its own feed (the app's query takes every
//!   folder- and global-scoped rule for every feed, so a global `feed` rule
//!   would match everything).
//!
//! Duplicate stories are collapsed here with a character-trigram comparison
//! of titles. The app's `compute_story_clusters` slices titles by byte, which
//! panics on the first title with an accent or a dash outside ASCII.

use std::collections::HashSet;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sqlx::Row;

use crate::database::Repository;

/// Articles an outlet was sent carry the tag `sent:<outlet>`.
pub(super) const SENT_TAG_PREFIX: &str = "sent:";
/// Titles at least this alike (Dice coefficient over character trigrams) are one story.
const DUPLICATE_SIMILARITY: f64 = 0.85;
const SNIPPET_CHARS: usize = 280;
/// The newest articles considered per call; bounds the duplicate pass.
const CANDIDATE_CAP: i64 = 1000;
const DEFAULT_PICKS: usize = 20;
const MAX_PICKS: usize = 100;
const DEFAULT_DAYS: i64 = 3;
const MAX_DAYS: i64 = 60;
const MAX_NAME_CHARS: usize = 100;
const MAX_RULE_CHARS: usize = 200;
const RULE_KINDS: [&str; 4] = ["author", "title", "tag", "feed"];

fn internal(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{e}")
}

// ---------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------

fn check_name(what: &str, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("{what} name is empty");
    }
    if name.chars().count() > MAX_NAME_CHARS {
        bail!("{what} name is over {MAX_NAME_CHARS} characters");
    }
    Ok(name.to_string())
}

/// The folder with this name (case ignored): its id and stored name.
pub(super) async fn folder_by_name(repo: &Repository, name: &str) -> Result<Option<(String, String)>> {
    let rows = sqlx::query("SELECT id, name FROM rss_folders WHERE lower(name) = lower(?) ORDER BY created_at")
        .bind(name.trim())
        .fetch_all(repo.pool())
        .await?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] => Ok(Some((row.try_get("id")?, row.try_get("name")?))),
        more => bail!("{} folders are named {name}; rename one in the app", more.len()),
    }
}

async fn folder_names(repo: &Repository) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT name FROM rss_folders ORDER BY sort_order, name")
        .fetch_all(repo.pool())
        .await?)
}

/// The folder's id, made through the app's own code when there is none yet.
pub(super) async fn ensure_folder(repo: &Repository, name: &str) -> Result<String> {
    let name = check_name("folder", name)?;
    if let Some((id, _)) = folder_by_name(repo, &name).await? {
        return Ok(id);
    }
    let folder = crate::commands::rss_features::create_rss_folder_http(&name, None, None, None, repo)
        .await
        .map_err(internal)?;
    Ok(folder.id)
}

/// Put a feed in exactly this folder (a feed sits in one folder in the app).
pub(super) async fn put_feed_in_folder(repo: &Repository, feed_id: &str, folder_id: &str) -> Result<()> {
    crate::commands::rss_features::move_feed_to_folder_http(feed_id, Some(folder_id), None, repo)
        .await
        .map_err(internal)
}

/// A feed named by its id or its URL.
pub(super) async fn resolve_feed(repo: &Repository, feed: &str) -> Result<(String, String)> {
    let row = sqlx::query("SELECT id, title FROM rss_feeds WHERE id = ?1 OR url = ?1")
        .bind(feed.trim())
        .fetch_optional(repo.pool())
        .await?
        .ok_or_else(|| anyhow!("no feed with id or url {feed} (see `feeds list`)"))?;
    Ok((row.try_get("id")?, row.try_get("title")?))
}

pub(super) async fn move_feed(repo: &Repository, feed: &str, folder: &str) -> Result<Value> {
    let (feed_id, title) = resolve_feed(repo, feed).await?;
    let folder_id = ensure_folder(repo, folder).await?;
    put_feed_in_folder(repo, &feed_id, &folder_id).await?;
    Ok(json!({ "id": feed_id, "title": title, "folder": folder.trim() }))
}

// ---------------------------------------------------------------------------
// Taste rules (the app's classifiers)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Rule {
    pub id: String,
    pub feed_id: String,
    pub kind: String,
    pub value: String,
    pub sentiment: String,
    pub scope: String,
}

async fn load_rules(repo: &Repository) -> Result<Vec<Rule>> {
    let rows = sqlx::query(
        "SELECT id, feed_id, classifier_type, value, sentiment, scope FROM rss_classifiers \
         WHERE sentiment IN ('like', 'dislike') ORDER BY created_at",
    )
    .fetch_all(repo.pool())
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(Rule {
                id: row.try_get("id")?,
                feed_id: row.try_get("feed_id")?,
                kind: row.try_get("classifier_type")?,
                value: row.try_get("value")?,
                sentiment: row.try_get("sentiment")?,
                scope: row.try_get("scope")?,
            })
        })
        .collect()
}

pub(super) async fn list_rules(repo: &Repository) -> Result<Value> {
    let rows = sqlx::query(
        "SELECT c.id, c.classifier_type, c.value, c.sentiment, c.scope, c.feed_id, f.title AS feed \
         FROM rss_classifiers c LEFT JOIN rss_feeds f ON f.id = c.feed_id \
         ORDER BY c.sentiment, c.classifier_type, c.value",
    )
    .fetch_all(repo.pool())
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let scope: String = row.try_get("scope")?;
        let feed: Option<String> = row.try_get("feed")?;
        out.push(json!({
            "id": row.try_get::<String, _>("id")?,
            "sentiment": row.try_get::<String, _>("sentiment")?,
            "kind": row.try_get::<String, _>("classifier_type")?,
            "value": row.try_get::<String, _>("value")?,
            "scope": scope,
            "feed": if scope == "feed" { feed } else { None },
        }));
    }
    Ok(Value::Array(out))
}

/// The app recomputes a cached intelligence score when its stamp is cleared.
async fn invalidate_scores(repo: &Repository, feed_id: Option<&str>) -> Result<()> {
    match feed_id {
        Some(id) => sqlx::query("UPDATE rss_articles SET intelligence_score_computed_at = NULL WHERE feed_id = ?")
            .bind(id)
            .execute(repo.pool())
            .await?,
        None => sqlx::query("UPDATE rss_articles SET intelligence_score_computed_at = NULL")
            .execute(repo.pool())
            .await?,
    };
    Ok(())
}

/// Add a like or dislike rule. Global unless `feed` is given. Mirrors the
/// INSERT in `commands::rss_features::add_rss_classifier`, which takes a Tauri
/// `State` (its `_http` twin cannot write a global rule).
pub(super) async fn add_rule(
    repo: &Repository,
    sentiment: &str,
    kind: &str,
    value: &str,
    feed: Option<&str>,
) -> Result<Value> {
    if !matches!(sentiment, "like" | "dislike") {
        bail!("a rule is like or dislike, not {sentiment}");
    }
    if !RULE_KINDS.contains(&kind) {
        bail!("a rule matches {}, not {kind}", RULE_KINDS.join(", "));
    }
    let value = value.trim();
    if value.is_empty() {
        bail!("the rule's value is empty");
    }
    if value.chars().count() > MAX_RULE_CHARS {
        bail!("the rule's value is over {MAX_RULE_CHARS} characters");
    }
    let feed = match feed {
        Some(f) => Some(resolve_feed(repo, f).await?),
        None => None,
    };
    if kind == "feed" && feed.is_none() {
        bail!("a feed rule needs --feed (the feed's id or url)");
    }
    let (feed_id, scope) = match &feed {
        Some((id, _)) => (id.clone(), "feed"),
        None => (String::new(), "global"),
    };

    let existing = sqlx::query(
        "SELECT id, sentiment FROM rss_classifiers \
         WHERE feed_id = ? AND classifier_type = ? AND lower(value) = lower(?) AND scope = ?",
    )
    .bind(&feed_id)
    .bind(kind)
    .bind(value)
    .bind(scope)
    .fetch_optional(repo.pool())
    .await?;

    let now = Utc::now().to_rfc3339();
    let (id, outcome) = match existing {
        Some(row) => {
            let id: String = row.try_get("id")?;
            let was: String = row.try_get("sentiment")?;
            if was == sentiment {
                (id, "unchanged")
            } else {
                sqlx::query("UPDATE rss_classifiers SET sentiment = ?, updated_at = ? WHERE id = ?")
                    .bind(sentiment)
                    .bind(&now)
                    .bind(&id)
                    .execute(repo.pool())
                    .await?;
                (id, "changed")
            }
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO rss_classifiers (id, feed_id, classifier_type, value, sentiment, scope, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            )
            .bind(&id)
            .bind(&feed_id)
            .bind(kind)
            .bind(value)
            .bind(sentiment)
            .bind(scope)
            .bind(&now)
            .execute(repo.pool())
            .await?;
            (id, "added")
        }
    };
    if outcome != "unchanged" {
        invalidate_scores(repo, feed.as_ref().map(|(id, _)| id.as_str())).await?;
    }
    Ok(json!({
        "id": id,
        "outcome": outcome,
        "sentiment": sentiment,
        "kind": kind,
        "value": value,
        "scope": scope,
        "feed": feed.map(|(_, title)| title),
    }))
}

pub(super) async fn remove_rule(repo: &Repository, id: &str) -> Result<Value> {
    let feed_id: Option<String> = sqlx::query_scalar("SELECT feed_id FROM rss_classifiers WHERE id = ?")
        .bind(id)
        .fetch_optional(repo.pool())
        .await?;
    let Some(feed_id) = feed_id else {
        bail!("no rule {id} (see `taste list`)");
    };
    crate::commands::rss_features::remove_rss_classifier_http(id, repo)
        .await
        .map_err(internal)?;
    invalidate_scores(repo, Some(feed_id.as_str()).filter(|f| !f.is_empty())).await?;
    Ok(json!({ "id": id, "outcome": "removed" }))
}

// ---------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(super) struct Candidate {
    pub id: String,
    pub feed_id: String,
    pub feed_title: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub categories: Vec<String>,
    pub published: Option<String>,
    pub added: String,
    pub summary: Option<String>,
    pub content: Option<String>,
    /// 'like' or 'dislike' from the app's thumbs, if any.
    pub feedback: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Scored {
    pub score: i32,
    pub why: Vec<String>,
    pub excluded: bool,
}

fn applies(rule: &Rule, c: &Candidate) -> bool {
    rule.scope != "feed" || rule.feed_id == c.feed_id
}

fn matches(rule: &Rule, c: &Candidate) -> bool {
    let value = rule.value.to_lowercase();
    if value.is_empty() {
        return false;
    }
    let title = c.title.to_lowercase();
    match rule.kind.as_str() {
        "author" => c.author.as_deref().is_some_and(|a| a.to_lowercase().contains(&value)),
        "title" => title.contains(&value),
        "tag" => title.contains(&value) || c.categories.iter().any(|t| t.trim().to_lowercase() == value),
        // A feed rule scoped to its feed always matches there; a global one names the feed.
        "feed" => {
            if rule.scope == "feed" {
                rule.feed_id == c.feed_id
            } else {
                c.feed_title.to_lowercase() == value
            }
        }
        _ => false,
    }
}

/// Net of the rules that match (like +1, dislike -1), plus the app's thumbs.
/// Left out: a net-negative article, or one thumbed down in the app.
pub(super) fn score(c: &Candidate, rules: &[Rule]) -> Scored {
    let mut score = 0;
    let mut why = Vec::new();
    match c.feedback.as_deref() {
        Some("dislike") => {
            return Scored { score: 0, why: vec!["thumbed down in the app".into()], excluded: true }
        }
        Some("like") => {
            score += 1;
            why.push("thumbed up in the app".to_string());
        }
        _ => {}
    }
    for rule in rules.iter().filter(|r| applies(r, c) && matches(r, c)) {
        match rule.sentiment.as_str() {
            "like" => score += 1,
            "dislike" => score -= 1,
            _ => continue,
        }
        why.push(format!("{} {} \"{}\"", rule.sentiment, rule.kind, rule.value));
    }
    Scored { score, excluded: score < 0, why }
}

fn trigrams(title: &str) -> HashSet<[char; 3]> {
    let mut norm = String::with_capacity(title.len());
    let mut space = true;
    for ch in title.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            norm.push(ch);
            space = false;
        } else if !space {
            norm.push(' ');
            space = true;
        }
    }
    let chars: Vec<char> = norm.trim_end().chars().collect();
    chars.windows(3).map(|w| [w[0], w[1], w[2]]).collect()
}

fn dice(a: &HashSet<[char; 3]>, b: &HashSet<[char; 3]>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    2.0 * a.intersection(b).count() as f64 / (a.len() + b.len()) as f64
}

/// How alike two titles are, 0..1, by character trigrams (safe on any UTF-8).
pub(super) fn title_similarity(a: &str, b: &str) -> f64 {
    dice(&trigrams(a), &trigrams(b))
}

/// Plain text from an HTML-ish summary, cut at a character boundary.
pub(super) fn snippet(html: &str, max_chars: usize) -> String {
    let mut text = String::with_capacity(html.len().min(max_chars * 2));
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    let text = text
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#8217;", "\u{2019}")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.chars().count() <= max_chars {
        return joined;
    }
    let cut: String = joined.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}\u{2026}", cut.trim_end())
}

fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    DateTime::parse_from_rfc3339(s)
        .or_else(|_| DateTime::parse_from_rfc2822(s))
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

// ---------------------------------------------------------------------------
// Picks and sent-marks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PickOptions {
    pub folder: String,
    pub outlet: Option<String>,
    pub limit: usize,
    pub days: i64,
}

pub(super) fn check_outlet(outlet: &str) -> Result<String> {
    let outlet = outlet.trim();
    if outlet.is_empty() || outlet.chars().count() > 80 {
        bail!("an outlet name is 1 to 80 characters");
    }
    if !outlet.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-' | '#')) {
        bail!("an outlet name is letters, digits and : _ . - # only (e.g. discord:1234)");
    }
    Ok(outlet.to_string())
}

pub(super) fn sent_tag(outlet: &str) -> String {
    format!("{SENT_TAG_PREFIX}{outlet}")
}

pub(super) fn parse_pick_flags(folder: &str, flags: &[&str]) -> Result<PickOptions> {
    let mut opts = PickOptions {
        folder: check_name("folder", folder)?,
        outlet: None,
        limit: DEFAULT_PICKS,
        days: DEFAULT_DAYS,
    };
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        let mut value = || iter.next().copied().ok_or_else(|| anyhow!("{flag} needs a value"));
        match *flag {
            "--outlet" => opts.outlet = Some(check_outlet(value()?)?),
            "--limit" => {
                let v = value()?;
                opts.limit = v.parse().map_err(|_| anyhow!("--limit is not a number: {v}"))?;
                if opts.limit == 0 || opts.limit > MAX_PICKS {
                    bail!("--limit is 1 to {MAX_PICKS}");
                }
            }
            "--days" => {
                let v = value()?;
                opts.days = v.parse().map_err(|_| anyhow!("--days is not a number: {v}"))?;
                if opts.days < 1 || opts.days > MAX_DAYS {
                    bail!("--days is 1 to {MAX_DAYS}");
                }
            }
            other => bail!("unknown flag for picks: {other}"),
        }
    }
    Ok(opts)
}

async fn candidates(repo: &Repository, folder_id: &str, since: &str, sent: &str) -> Result<Vec<Candidate>> {
    let rows = sqlx::query(
        "SELECT a.id, a.feed_id, a.url, a.title, a.author, a.published_date, a.date_added, \
                a.summary, a.content, a.categories, f.title AS feed_title, fb.sentiment AS feedback \
         FROM rss_articles a \
         JOIN rss_feed_folders ff ON ff.feed_id = a.feed_id \
         JOIN rss_feeds f ON f.id = a.feed_id \
         LEFT JOIN rss_article_feedback fb ON fb.article_id = a.id \
         WHERE ff.folder_id = ?1 AND f.is_active = 1 AND a.date_added >= ?2 \
           AND NOT EXISTS (SELECT 1 FROM rss_article_tags t JOIN rss_tags g ON g.id = t.tag_id \
                           WHERE t.article_id = a.id AND g.name = ?3) \
         ORDER BY a.date_added DESC LIMIT ?4",
    )
    .bind(folder_id)
    .bind(since)
    .bind(sent)
    .bind(CANDIDATE_CAP)
    .fetch_all(repo.pool())
    .await?;
    rows.into_iter()
        .map(|row| {
            let categories: Option<String> = row.try_get("categories")?;
            Ok(Candidate {
                id: row.try_get("id")?,
                feed_id: row.try_get("feed_id")?,
                feed_title: row.try_get("feed_title")?,
                url: row.try_get("url")?,
                title: row.try_get("title")?,
                author: row.try_get("author")?,
                categories: categories
                    .and_then(|c| serde_json::from_str::<Vec<String>>(&c).ok())
                    .unwrap_or_default(),
                published: row.try_get("published_date")?,
                added: row.try_get("date_added")?,
                summary: row.try_get("summary")?,
                content: row.try_get("content")?,
                feedback: row.try_get("feedback")?,
            })
        })
        .collect()
}

/// Rank a folder's recent articles for one outlet. Reads only.
pub(super) async fn picks(repo: &Repository, opts: &PickOptions) -> Result<Value> {
    let Some((folder_id, folder_name)) = folder_by_name(repo, &opts.folder).await? else {
        let names = folder_names(repo).await?;
        let known = if names.is_empty() { "none yet".to_string() } else { names.join(", ") };
        bail!("no folder named {}; folders: {known}", opts.folder);
    };
    let since = Utc::now() - Duration::days(opts.days);
    // No outlet: nothing is excluded as sent (no tag has an empty name).
    let sent = opts.outlet.as_deref().map(sent_tag).unwrap_or_default();
    let found = candidates(repo, &folder_id, &since.to_rfc3339(), &sent).await?;
    let rules = load_rules(repo).await?;
    Ok(rank(found, &rules, opts, &folder_name, since))
}

/// The pure half of `picks`: drop old and disliked articles, rank, collapse
/// duplicate stories, cut to the limit.
pub(super) fn rank(
    found: Vec<Candidate>,
    rules: &[Rule],
    opts: &PickOptions,
    folder_name: &str,
    since: DateTime<Utc>,
) -> Value {
    let considered = found.len();
    let mut too_old = 0;
    let mut left_out = 0;
    let mut scored: Vec<(Candidate, Scored)> = Vec::new();
    for c in found {
        if c.published.as_deref().and_then(parse_date).is_some_and(|p| p < since) {
            too_old += 1;
            continue;
        }
        let s = score(&c, rules);
        if s.excluded {
            left_out += 1;
            continue;
        }
        scored.push((c, s));
    }
    // Stable: equal scores keep the newest-added-first order of the query.
    scored.sort_by(|a, b| b.1.score.cmp(&a.1.score));

    let mut kept: Vec<(Candidate, Scored, HashSet<[char; 3]>, Vec<String>)> = Vec::new();
    let mut duplicates = 0;
    for (c, s) in scored {
        let grams = trigrams(&c.title);
        if let Some(story) = kept.iter_mut().find(|k| dice(&k.2, &grams) >= DUPLICATE_SIMILARITY) {
            duplicates += 1;
            if story.0.feed_title != c.feed_title && !story.3.contains(&c.feed_title) {
                story.3.push(c.feed_title);
            }
            continue;
        }
        kept.push((c, s, grams, Vec::new()));
    }

    let picks: Vec<Value> = kept
        .into_iter()
        .take(opts.limit)
        .map(|(c, s, _, also_from)| {
            let text = c.summary.as_deref().filter(|t| !t.trim().is_empty()).or(c.content.as_deref());
            json!({
                "id": c.id,
                "title": c.title,
                "url": c.url,
                "feed": c.feed_title,
                "author": c.author,
                "published": c.published,
                "added": c.added,
                "score": s.score,
                "why": s.why,
                "snippet": text.map(|t| snippet(t, SNIPPET_CHARS)).unwrap_or_default(),
                "also_from": also_from,
            })
        })
        .collect();

    json!({
        "folder": folder_name,
        "outlet": opts.outlet,
        "since": since.to_rfc3339(),
        "considered": considered,
        "too_old": too_old,
        "left_out": left_out,
        "duplicates": duplicates,
        "picks": picks,
    })
}

/// Mark articles as sent to an outlet, so its picks never offer them again.
/// Returns the report and whether every id was known.
pub(super) async fn mark_sent(repo: &Repository, outlet: &str, ids: &[&str]) -> Result<(Value, bool)> {
    let outlet = check_outlet(outlet)?;
    if ids.is_empty() {
        bail!("sent needs at least one article id");
    }
    let tag = crate::commands::rss_features::add_tag_http(&sent_tag(&outlet), repo)
        .await
        .map_err(internal)?;
    let mut marked = 0;
    let mut unknown = Vec::new();
    for &id in ids {
        let exists: Option<String> = sqlx::query_scalar("SELECT id FROM rss_articles WHERE id = ?")
            .bind(id)
            .fetch_optional(repo.pool())
            .await?;
        if exists.is_none() {
            unknown.push(id.to_string());
            continue;
        }
        crate::commands::rss_features::tag_article_http(id, &tag.id, repo)
            .await
            .map_err(internal)?;
        marked += 1;
    }
    let all_known = unknown.is_empty();
    Ok((json!({ "outlet": outlet, "tag": tag.name, "marked": marked, "unknown": unknown }), all_known))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(sentiment: &str, kind: &str, value: &str, scope: &str, feed_id: &str) -> Rule {
        Rule {
            id: format!("{sentiment}-{kind}-{value}"),
            feed_id: feed_id.into(),
            kind: kind.into(),
            value: value.into(),
            sentiment: sentiment.into(),
            scope: scope.into(),
        }
    }

    fn cand(title: &str) -> Candidate {
        Candidate {
            id: title.into(),
            feed_id: "f1".into(),
            feed_title: "Feed One".into(),
            url: format!("https://example.com/{}", title.len()),
            title: title.into(),
            added: Utc::now().to_rfc3339(),
            ..Default::default()
        }
    }

    #[test]
    fn likes_add_and_dislikes_leave_an_article_out() {
        let rules = [
            rule("like", "title", "Jungle", "global", ""),
            rule("dislike", "author", "spammer", "global", ""),
        ];
        let liked = score(&cand("Jungle at the warehouse"), &rules);
        assert_eq!((liked.score, liked.excluded), (1, false));
        assert_eq!(liked.why, ["like title \"Jungle\""]);

        let mut c = cand("Some news");
        c.author = Some("Big Spammer".into());
        assert!(score(&c, &rules).excluded);

        let mut both = cand("Jungle news");
        both.author = Some("spammer".into());
        let s = score(&both, &rules);
        assert_eq!((s.score, s.excluded), (0, false), "a like and a dislike cancel out");
    }

    #[test]
    fn a_feed_scoped_rule_counts_only_for_its_feed() {
        let rules = [rule("like", "title", "rust", "feed", "other-feed")];
        assert_eq!(score(&cand("rust 2.0"), &rules).score, 0);
        let rules = [rule("dislike", "feed", "anything", "feed", "f1")];
        assert!(score(&cand("rust 2.0"), &rules).excluded);
        let global_feed_rule = [rule("like", "feed", "feed one", "global", "")];
        assert_eq!(score(&cand("x"), &global_feed_rule).score, 1);
    }

    #[test]
    fn a_tag_rule_reads_the_articles_categories() {
        let mut c = cand("A new record");
        c.categories = vec!["Drum & Bass".into(), "Reviews".into()];
        assert_eq!(score(&c, &[rule("like", "tag", "drum & bass", "global", "")]).score, 1);
    }

    #[test]
    fn the_apps_thumbs_count() {
        let mut c = cand("x");
        c.feedback = Some("dislike".into());
        assert!(score(&c, &[rule("like", "title", "x", "global", "")]).excluded);
        c.feedback = Some("like".into());
        assert_eq!(score(&c, &[]).score, 1);
    }

    #[test]
    fn title_similarity_is_safe_on_any_text_and_finds_the_same_story() {
        // The app's byte slicing panics on these.
        assert!(title_similarity("Café — l'été", "naïve façade — ünïcode") < DUPLICATE_SIMILARITY);
        assert!(title_similarity("ab", "日本") == 0.0);
        let a = "Apple announces the new MacBook Pro with M5 chip";
        let b = "Apple Announces the New MacBook Pro With M5 Chip!";
        assert!(title_similarity(a, b) >= DUPLICATE_SIMILARITY);
        assert!(title_similarity(a, "Rust 1.90 released with new borrow checker") < 0.5);
    }

    #[test]
    fn snippets_are_plain_text_cut_on_a_character() {
        assert_eq!(snippet("<p>Hello&nbsp;<b>world</b> &amp; more</p>", 100), "Hello world & more");
        let long = "é".repeat(400);
        let s = snippet(&long, 10);
        assert_eq!(s.chars().count(), 10);
        assert!(s.ends_with('\u{2026}'));
    }

    #[test]
    fn pick_flags_are_checked() {
        let o = parse_pick_flags("music", &["--outlet", "discord:123", "--limit", "5", "--days", "2"]).unwrap();
        assert_eq!(o, PickOptions { folder: "music".into(), outlet: Some("discord:123".into()), limit: 5, days: 2 });
        assert!(parse_pick_flags("music", &["--limit", "0"]).is_err());
        assert!(parse_pick_flags("music", &["--days", "999"]).is_err());
        assert!(parse_pick_flags("music", &["--outlet", "has space"]).is_err());
        assert!(parse_pick_flags("music", &["--outlet"]).is_err());
        assert!(parse_pick_flags(" ", &[]).is_err());
    }

    #[test]
    fn rank_drops_old_collapses_duplicates_and_orders_by_score() {
        let now = Utc::now();
        let mut old = cand("Old news about jungle");
        old.published = Some((now - Duration::days(10)).to_rfc2822());
        let mut dup = cand("Jungle record of the week!");
        dup.feed_title = "Feed Two".into();
        dup.feed_id = "f2".into();
        let found = vec![
            cand("Plain item"),
            cand("Jungle record of the week"),
            dup,
            old,
        ];
        let rules = [rule("like", "title", "jungle", "global", "")];
        let opts = parse_pick_flags("music", &[]).unwrap();
        let out = rank(found, &rules, &opts, "music", now - Duration::days(3));
        assert_eq!(out["considered"], 4);
        assert_eq!(out["too_old"], 1);
        assert_eq!(out["duplicates"], 1);
        let picks = out["picks"].as_array().unwrap();
        assert_eq!(picks.len(), 2);
        assert_eq!(picks[0]["title"], "Jungle record of the week");
        assert_eq!(picks[0]["also_from"], json!(["Feed Two"]));
        assert_eq!(picks[1]["title"], "Plain item");
    }

    async fn library() -> (Repository, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("plethora-funnel-{}", uuid::Uuid::new_v4()));
        let (repo, _) = super::super::open_repository_with_path(Some(dir.join("t.db"))).await.unwrap();
        (repo, dir)
    }

    async fn feed_with_articles(repo: &Repository, url: &str, titles: &[&str]) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO rss_feeds (id, url, title, description, category, update_interval, \
             last_fetched, is_active, date_added, auto_queue, auto_fetch_full_content, collection_id) \
             VALUES (?1, ?2, ?3, NULL, NULL, 3600, NULL, 1, ?4, 0, 'manual', ?5)",
        )
        .bind(&id)
        .bind(url)
        .bind(format!("Feed {url}"))
        .bind(Utc::now().to_rfc3339())
        .bind(crate::models::collection::DEFAULT_COLLECTION_ID)
        .execute(repo.pool())
        .await
        .unwrap();
        for (i, title) in titles.iter().enumerate() {
            crate::commands::rss::upsert_rss_article(
                repo.pool(),
                crate::commands::rss::RssArticleInput {
                    categories: vec![],
                    feed_id: id.clone(),
                    url: format!("{url}/{i}"),
                    guid: None,
                    title: title.to_string(),
                    author: None,
                    published_date: Some(Utc::now().to_rfc3339()),
                    content: None,
                    summary: Some(format!("<p>{title}</p>")),
                    image_url: None,
                },
            )
            .await
            .unwrap();
        }
        id
    }

    #[tokio::test]
    async fn picks_rank_a_folder_and_sent_articles_never_come_back() {
        let (repo, dir) = library().await;
        let music = feed_with_articles(&repo, "https://music.example", &["Jungle mix", "Pop chart", "Liquid roller"]).await;
        let _other = feed_with_articles(&repo, "https://news.example", &["Jungle elsewhere"]).await;
        let folder = ensure_folder(&repo, "music-drumandbass").await.unwrap();
        assert_eq!(ensure_folder(&repo, "Music-DrumAndBass").await.unwrap(), folder, "found by name, case ignored");
        put_feed_in_folder(&repo, &music, &folder).await.unwrap();

        assert_eq!(add_rule(&repo, "like", "title", "jungle", None).await.unwrap()["outcome"], "added");
        assert_eq!(add_rule(&repo, "like", "title", "Jungle", None).await.unwrap()["outcome"], "unchanged");
        add_rule(&repo, "dislike", "title", "pop", None).await.unwrap();
        assert!(add_rule(&repo, "like", "feed", "x", None).await.is_err(), "a feed rule needs --feed");
        assert_eq!(list_rules(&repo).await.unwrap().as_array().unwrap().len(), 2);

        let opts = parse_pick_flags("music-drumandbass", &["--outlet", "discord:1"]).unwrap();
        let out = picks(&repo, &opts).await.unwrap();
        let titles: Vec<&str> = out["picks"].as_array().unwrap().iter().map(|p| p["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Jungle mix", "Liquid roller"], "liked first, disliked out, other folders' feeds absent");
        assert_eq!(out["left_out"], 1);
        assert_eq!(out["picks"][0]["snippet"], "Jungle mix");

        let first = out["picks"][0]["id"].as_str().unwrap().to_string();
        let (report, all_known) = mark_sent(&repo, "discord:1", &[first.as_str(), "nope"]).await.unwrap();
        assert_eq!((report["marked"].as_u64(), all_known), (Some(1), false));
        let again = picks(&repo, &opts).await.unwrap();
        assert_eq!(again["picks"].as_array().unwrap().len(), 1, "sent once, never offered again");
        let other_outlet = picks(&repo, &parse_pick_flags("music-drumandbass", &["--outlet", "discord:2"]).unwrap()).await.unwrap();
        assert_eq!(other_outlet["picks"].as_array().unwrap().len(), 2, "another outlet still gets it");

        let err = picks(&repo, &parse_pick_flags("nowhere", &[]).unwrap()).await.unwrap_err();
        assert!(format!("{err}").contains("folders: music-drumandbass"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
