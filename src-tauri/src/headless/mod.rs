//! Headless Plethora: the library's upkeep with no window.
//!
//! It opens the same SQLite database the desktop app uses, applies the same
//! migrations, and calls the same repository and command code, so a library
//! built here opens in the app unchanged and the reverse.
//!
//! The fork keeps this additive on purpose. Upstream moves fast, so the only
//! upstream edits it needs are `pub mod headless;` in lib.rs and one
//! `pub(crate)` in commands/rss.rs. Everything else lives in this folder.
//!
//! Commands:
//!   plethora-headless [--db PATH] mcp                    MCP server on stdio
//!   plethora-headless [--db PATH] serve [--listen A:P] [--token-file F]   MCP over HTTP
//!   plethora-headless [--db PATH] status                 library counts as JSON
//!   plethora-headless [--db PATH] feeds list             subscribed feeds as JSON
//!   plethora-headless [--db PATH] feeds add URL [--queue] [--interval SECS] [--folder NAME]
//!   plethora-headless [--db PATH] feeds move FEED --folder NAME
//!   plethora-headless [--db PATH] run refresh-feeds [--force]
//!   plethora-headless [--db PATH] taste list | like|dislike KIND VALUE [--feed FEED] | remove ID
//!   plethora-headless [--db PATH] taste import FILE|- --source NAME [--folder PATTERN]
//!   plethora-headless [--db PATH] taste seeds [SOURCE] | drop SOURCE
//!   plethora-headless [--db PATH] picks FOLDER [--outlet NAME] [--limit N] [--days N]
//!   plethora-headless [--db PATH] sent OUTLET ID...
//!
//! The funnel commands (folders, taste, seeds, picks, sent) live in `funnel.rs`.
//!
//! Exit codes: 0 ok, 1 fatal, 2 usage, 3 partial (some feeds failed, or some
//! ids unknown to `sent`).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sqlx::Row;

use crate::database::connection::{resolve_database_path, OpenOutcome};
use crate::database::{Database, Repository};

mod funnel;

const APP_IDENTIFIER: &str = "com.plethora.app";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const FEED_FETCH_CONCURRENCY: usize = 6;
/// One above the app's own browser-extension server (8766), so both can run.
const DEFAULT_LISTEN: &str = "127.0.0.1:8767";

const EXIT_OK: i32 = 0;
const EXIT_FATAL: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_PARTIAL: i32 = 3;

const USAGE: &str = "usage: plethora-headless [--db PATH] <command>

commands:
  mcp                                  serve Plethora's tools over MCP on stdio
  serve [--listen ADDR:PORT] [--token-file PATH]
                                       the same tools over MCP HTTP at /mcp (default
                                       127.0.0.1:8767; any other address needs a token
                                       of 32+ characters, or PLETHORA_MCP_TOKEN)
  status                              library counts as JSON
  feeds list                           subscribed feeds as JSON
  feeds add URL [--queue] [--interval SECS] [--folder NAME]
                                       subscribe; --queue puts new articles in the reading queue,
                                       --folder files the feed in that folder (made if new)
  feeds move FEED --folder NAME        file a feed (its id or url) in a folder
  run refresh-feeds [--force]          fetch feeds that are due (--force: all of them)
  taste list                           the like/dislike rules, as JSON
  taste like|dislike KIND VALUE [--feed FEED]
                                       a rule on author, title, tag or feed; global unless
                                       --feed names one feed (a feed rule needs --feed)
  taste remove ID                      drop a rule
  taste import FILE --source NAME [--folder PATTERN]
                                       weighted likes from a JSON Lines file (- for stdin), one
                                       {\"value\", \"weight\", \"folder\"} a line, replacing that
                                       source's seeds; PATTERN is a folder, a prefix (music-*) or *
  taste seeds [SOURCE]                 the imported sources, or one source's seeds
  taste drop SOURCE                    remove a source's seeds
  picks FOLDER [--outlet NAME] [--limit N] [--days N]
                                       the folder's recent articles ranked by the rules and seeds;
                                       disliked ones and duplicate stories left out, and with
                                       --outlet, anything already sent there (reads only)
  sent OUTLET ID...                    mark articles sent to an outlet (tag sent:OUTLET)

The database defaults to the desktop app's own (PLETHORA_DB overrides it).
Exit codes: 0 ok, 1 fatal, 2 usage, 3 some feeds failed or some ids unknown.";

/// Entry point for the `plethora-headless` binary. Returns the process exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (db_override, rest) = match split_db_flag(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("plethora-headless: {e}\n\n{USAGE}");
            return EXIT_USAGE;
        }
    };
    let command: Vec<&str> = rest.iter().map(String::as_str).collect();
    if command.is_empty() || matches!(command[0], "-h" | "--help" | "help") {
        println!("{USAGE}");
        return if command.is_empty() { EXIT_USAGE } else { EXIT_OK };
    }

    // reqwest's rustls has no crypto provider compiled in; the app installs
    // ring at startup in run(), and so must we before any HTTP client exists.
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Windows gives the main thread 1 MiB of stack, and the app's large async
    // futures overflow it in unoptimized builds (upstream raises RUST_MIN_STACK
    // to 32 MiB in CI for the same reason). Run everything on a thread, and on
    // runtime workers, that have room.
    let command: Vec<String> = command.into_iter().map(str::to_string).collect();
    let worker = std::thread::Builder::new()
        .name("plethora-headless".into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_BYTES)
                .build()
                .map_err(|e| anyhow!("cannot start runtime: {e}"))?;
            let command: Vec<&str> = command.iter().map(String::as_str).collect();
            runtime.block_on(dispatch(db_override, &command))
        });

    match worker.map_err(|e| anyhow!("cannot start worker thread: {e}")).and_then(|handle| {
        handle.join().map_err(|_| anyhow!("worker thread panicked"))?
    }) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("plethora-headless: {e:#}");
            EXIT_FATAL
        }
    }
}

const STACK_BYTES: usize = 32 * 1024 * 1024;

async fn dispatch(db_override: Option<PathBuf>, command: &[&str]) -> Result<i32> {
    match command {
        ["mcp"] => {
            let repo = open_repository(db_override).await?;
            serve_mcp(Arc::new(repo)).await?;
            Ok(EXIT_OK)
        }
        ["serve", flags @ ..] => {
            let (listen, token_file) = parse_serve_flags(flags)?;
            let token = read_token(token_file)?;
            let repo = open_repository(db_override).await?;
            serve_http(Arc::new(repo), listen, token).await?;
            Ok(EXIT_OK)
        }
        ["status"] => {
            let (repo, path) = open_repository_with_path(db_override).await?;
            print_json(&status(&repo, &path).await?);
            Ok(EXIT_OK)
        }
        ["feeds", "list"] => {
            let repo = open_repository(db_override).await?;
            print_json(&list_feeds(&repo).await?);
            Ok(EXIT_OK)
        }
        ["feeds", "add", url, flags @ ..] => {
            let (queue, interval, folder) = parse_add_flags(flags)?;
            let repo = open_repository(db_override).await?;
            print_json(&add_feed(&repo, url, queue, interval, folder).await?);
            Ok(EXIT_OK)
        }
        ["feeds", "move", feed, "--folder", folder] => {
            let repo = open_repository(db_override).await?;
            print_json(&funnel::move_feed(&repo, feed, folder).await?);
            Ok(EXIT_OK)
        }
        ["taste", "list"] => {
            let repo = open_repository(db_override).await?;
            print_json(&funnel::list_rules(&repo).await?);
            Ok(EXIT_OK)
        }
        ["taste", sentiment @ ("like" | "dislike"), kind, value, flags @ ..] => {
            let feed = match flags {
                [] => None,
                ["--feed", feed] => Some(*feed),
                _ => bail!("unknown flags for taste: {}", flags.join(" ")),
            };
            let repo = open_repository(db_override).await?;
            print_json(&funnel::add_rule(&repo, sentiment, kind, value, feed).await?);
            Ok(EXIT_OK)
        }
        ["taste", "remove", id] => {
            let repo = open_repository(db_override).await?;
            print_json(&funnel::remove_rule(&repo, id).await?);
            Ok(EXIT_OK)
        }
        ["taste", "import", file, flags @ ..] => {
            let (source, folder) = funnel::parse_import_flags(flags)?;
            let seeds = funnel::parse_seeds(&source, &funnel::read_seed_file(file)?, folder.as_deref())?;
            let repo = open_repository(db_override).await?;
            print_json(&funnel::import_seeds(&repo, &source, &seeds).await?);
            Ok(EXIT_OK)
        }
        ["taste", "seeds", rest @ ..] if rest.len() <= 1 => {
            let repo = open_repository(db_override).await?;
            print_json(&funnel::list_seeds(&repo, rest.first().copied()).await?);
            Ok(EXIT_OK)
        }
        ["taste", "drop", source] => {
            let repo = open_repository(db_override).await?;
            print_json(&funnel::drop_seeds(&repo, source).await?);
            Ok(EXIT_OK)
        }
        ["picks", folder, flags @ ..] => {
            let opts = funnel::parse_pick_flags(folder, flags)?;
            let repo = open_repository(db_override).await?;
            print_json(&funnel::picks(&repo, &opts).await?);
            Ok(EXIT_OK)
        }
        ["sent", outlet, ids @ ..] => {
            let repo = open_repository(db_override).await?;
            let (report, all_known) = funnel::mark_sent(&repo, outlet, ids).await?;
            print_json(&report);
            Ok(if all_known { EXIT_OK } else { EXIT_PARTIAL })
        }
        ["run", "refresh-feeds", flags @ ..] => {
            let force = match flags {
                [] => false,
                ["--force"] => true,
                _ => bail!("unknown flags for refresh-feeds: {}", flags.join(" ")),
            };
            let repo = open_repository(db_override).await?;
            let report = refresh_feeds(&repo, force).await?;
            let failed = report["failed"].as_array().map_or(0, Vec::len);
            print_json(&report);
            Ok(if failed > 0 { EXIT_PARTIAL } else { EXIT_OK })
        }
        _ => {
            eprintln!("plethora-headless: unknown command: {}\n\n{USAGE}", command.join(" "));
            Ok(EXIT_USAGE)
        }
    }
}

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

fn split_db_flag(args: Vec<String>) -> Result<(Option<PathBuf>, Vec<String>)> {
    let mut db = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--db" {
            let path = iter.next().ok_or_else(|| anyhow!("--db needs a path"))?;
            db = Some(PathBuf::from(path));
        } else if let Some(path) = arg.strip_prefix("--db=") {
            db = Some(PathBuf::from(path));
        } else {
            rest.push(arg);
        }
    }
    Ok((db, rest))
}

fn parse_add_flags(flags: &[&str]) -> Result<(bool, i32, Option<String>)> {
    let mut queue = false;
    let mut interval = 3600;
    let mut folder = None;
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        match *flag {
            "--queue" => queue = true,
            "--folder" => {
                let name = iter.next().ok_or_else(|| anyhow!("--folder needs a name"))?;
                folder = Some(name.trim().to_string()).filter(|n| !n.is_empty());
                if folder.is_none() {
                    bail!("--folder needs a name");
                }
            }
            "--interval" => {
                let value = iter.next().ok_or_else(|| anyhow!("--interval needs seconds"))?;
                interval = value
                    .parse()
                    .with_context(|| format!("--interval is not a number: {value}"))?;
                if interval < 300 {
                    bail!("--interval below 300 seconds would hammer the feed");
                }
            }
            other => bail!("unknown flag for feeds add: {other}"),
        }
    }
    Ok((queue, interval, folder))
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

/// The directory Tauri's `app_data_dir()` resolves to for this app, so the
/// headless binary and the desktop app find the same library by default.
fn default_app_dir() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library").join("Application Support"));
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share")));

    base.map(|b| b.join(APP_IDENTIFIER))
        .ok_or_else(|| anyhow!("cannot find the app data directory; pass --db PATH"))
}

fn database_path(db_override: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = db_override.or_else(|| std::env::var_os("PLETHORA_DB").map(PathBuf::from)) {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        return Ok(path);
    }
    let app_dir = default_app_dir()?;
    std::fs::create_dir_all(&app_dir)
        .with_context(|| format!("cannot create {}", app_dir.display()))?;
    // Same resolver the app uses, which also adopts a legacy incrementum.db.
    Ok(resolve_database_path(&app_dir))
}

async fn open_repository(db_override: Option<PathBuf>) -> Result<Repository> {
    Ok(open_repository_with_path(db_override).await?.0)
}

async fn open_repository_with_path(db_override: Option<PathBuf>) -> Result<(Repository, PathBuf)> {
    let path = database_path(db_override)?;
    let (db, outcome) = Database::open_or_recover(path.clone())
        .await
        .map_err(|e| anyhow!("cannot open {}: {e}", path.display()))?;
    match outcome {
        OpenOutcome::OpenedExisting => {}
        OpenOutcome::CreatedFresh => {
            eprintln!("plethora-headless: created a new library at {}", path.display())
        }
        // The app shows a notice for this; with no window, the log is the notice.
        OpenOutcome::RecoveredAfterQuarantine => eprintln!(
            "plethora-headless: WARNING {} was corrupt; it was moved aside and a new empty \
             library was created in its place",
            path.display()
        ),
    }
    crate::database::migrations::run_migrations(db.pool())
        .await
        .map_err(|e| anyhow!("migrations failed on {}: {e}", path.display()))?;
    Ok((Repository::new(db.pool().clone()), path))
}

fn print_json(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()));
}

// ---------------------------------------------------------------------------
// MCP
// ---------------------------------------------------------------------------

/// Serve upstream's MCP tool registry over stdio.
///
/// Upstream ships `mcp::server::MCPServer`, but nothing starts it and it would
/// not interoperate as written: it serializes `input_schema` and `is_error`
/// where MCP requires `inputSchema` and `isError`, it answers notifications,
/// and on end of input it loops forever on empty reads. This loop reuses the
/// registry (the part that matters) and speaks the protocol correctly.
async fn serve_mcp(repo: Arc<Repository>) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let registry = crate::mcp::MCPToolRegistry::new(repo);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    eprintln!("plethora-headless: MCP server ready on stdio");

    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(message) => handle_mcp_message(&registry, message).await,
            Err(_) => Some(rpc_error(Value::Null, -32700, "Parse error")),
        };
        if let Some(reply) = reply {
            write_line(&mut stdout, &reply).await?;
        }
    }
    Ok(())
}

/// One JSON-RPC message in, at most one reply out. Shared by stdio and HTTP.
async fn handle_mcp_message(registry: &crate::mcp::MCPToolRegistry, message: Value) -> Option<Value> {
    // A message with no id is a notification and gets no reply.
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);

    let reply = match method {
        "initialize" => rpc_result(
            id,
            json!({
                "protocolVersion": params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(MCP_PROTOCOL_VERSION),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "plethora-headless",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        ),
        "ping" => rpc_result(id, json!({})),
        "tools/list" => {
            let tools: Vec<Value> = registry
                .get_tools()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.input_schema,
                    })
                })
                .collect();
            rpc_result(id, json!({ "tools": tools }))
        }
        "tools/call" => match params.get("name").and_then(Value::as_str) {
            None => rpc_error(id, -32602, "tools/call needs a tool name"),
            Some(name) => {
                let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let result = match registry.execute_tool(name, arguments).await {
                    Ok(r) => json!({
                        "content": r
                            .content
                            .iter()
                            .map(|c| json!({ "type": c.r#type, "text": c.text }))
                            .collect::<Vec<_>>(),
                        "isError": r.is_error.unwrap_or(false),
                    }),
                    // A failed tool is a tool result, not a protocol error,
                    // so the model sees why and can correct itself.
                    Err(e) => json!({
                        "content": [{ "type": "text", "text": e }],
                        "isError": true,
                    }),
                };
                rpc_result(id, result)
            }
        },
        _ => rpc_error(id, -32601, "Method not found"),
    };
    Some(reply)
}

// ---------------------------------------------------------------------------
// MCP over HTTP
// ---------------------------------------------------------------------------

struct HttpState {
    registry: crate::mcp::MCPToolRegistry,
    token: Option<String>,
}

/// Serve the same tools over MCP's Streamable HTTP transport at `/mcp`, so a
/// client on another machine can reach a library that lives on this one.
///
/// Replies are plain `application/json` (the transport allows that in place of
/// an SSE stream), notifications get 202, and there is no server-initiated
/// stream, so GET is 405. Any non-loopback listen address requires a bearer
/// token; requests carrying an `Origin` header are refused, because no browser
/// page has any business here and that is how DNS-rebinding attacks arrive.
async fn serve_http(repo: Arc<Repository>, listen: std::net::SocketAddr, token: Option<String>) -> Result<()> {
    use axum::routing::{get, post};

    if token.is_none() && !listen.ip().is_loopback() {
        bail!("refusing to serve {listen} without a token: pass --token-file or set PLETHORA_MCP_TOKEN");
    }
    let state = Arc::new(HttpState { registry: crate::mcp::MCPToolRegistry::new(repo), token });
    let app = axum::Router::new()
        .route(
            "/mcp",
            post(http_mcp_post).get(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route("/health", get(|| async { "ok" }))
        .layer(tower_http::limit::RequestBodyLimitLayer::new(8 * 1024 * 1024))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    eprintln!("plethora-headless: MCP server ready on http://{listen}/mcp");
    axum::serve(listener, app).await.context("HTTP server stopped")?;
    Ok(())
}

async fn http_mcp_post(
    axum::extract::State(state): axum::extract::State<Arc<HttpState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    if headers.contains_key(header::ORIGIN) {
        return (StatusCode::FORBIDDEN, "browser origins are not served").into_response();
    }
    if let Some(expected) = &state.token {
        let presented = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default();
        if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
            return (StatusCode::UNAUTHORIZED, "missing or wrong bearer token").into_response();
        }
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, axum::Json(rpc_error(Value::Null, -32700, "Parse error")))
                .into_response()
        }
    };
    if !message.is_object() {
        // JSON-RPC batches were removed from MCP in 2025-06-18.
        return (StatusCode::BAD_REQUEST, axum::Json(rpc_error(Value::Null, -32600, "Invalid request")))
            .into_response();
    }
    match handle_mcp_message(&state.registry, message).await {
        Some(reply) => axum::Json(reply).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn read_token(token_file: Option<&str>) -> Result<Option<String>> {
    let token = match token_file {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("cannot read token file {path}"))?
                .trim()
                .to_string(),
        ),
        None => std::env::var("PLETHORA_MCP_TOKEN").ok().map(|t| t.trim().to_string()),
    };
    match token.filter(|t| !t.is_empty()) {
        Some(t) if t.len() < 32 => bail!("the MCP token must be at least 32 characters"),
        other => Ok(other),
    }
}

fn parse_serve_flags<'a>(flags: &[&'a str]) -> Result<(std::net::SocketAddr, Option<&'a str>)> {
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut token_file = None;
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        match *flag {
            "--listen" => listen = iter.next().ok_or_else(|| anyhow!("--listen needs ADDR:PORT"))?.to_string(),
            "--token-file" => token_file = Some(*iter.next().ok_or_else(|| anyhow!("--token-file needs a path"))?),
            other => bail!("unknown flag for serve: {other}"),
        }
    }
    let listen = listen
        .parse()
        .with_context(|| format!("--listen is not ADDR:PORT: {listen}"))?;
    Ok((listen, token_file))
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

async fn write_line(out: &mut tokio::io::Stdout, value: &Value) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

async fn status(repo: &Repository, path: &std::path::Path) -> Result<Value> {
    let now = Utc::now();
    let week_ago = (now - Duration::days(7)).to_rfc3339();

    let documents = repo.list_documents().await.map_err(|e| anyhow!("{e}"))?.len();
    let items = repo.get_all_learning_items().await.map_err(|e| anyhow!("{e}"))?;
    let due_now = items.iter().filter(|i| i.due_date <= now).count();

    let pool = repo.pool();
    let feeds_active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rss_feeds WHERE is_active = 1")
        .fetch_one(pool)
        .await?;
    let feeds_never_fetched: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rss_feeds WHERE is_active = 1 AND last_fetched IS NULL",
    )
    .fetch_one(pool)
    .await?;
    let articles_week: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rss_articles WHERE date_added >= ?")
            .bind(&week_ago)
            .fetch_one(pool)
            .await?;
    let articles_queued_unread: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rss_articles WHERE is_queued = 1 AND is_read = 0",
    )
    .fetch_one(pool)
    .await?;
    let last_fetch: Option<String> =
        sqlx::query_scalar("SELECT MAX(last_fetched) FROM rss_feeds WHERE is_active = 1")
            .fetch_one(pool)
            .await?;

    Ok(json!({
        "generated_at": now.to_rfc3339(),
        "database": path.display().to_string(),
        "documents": documents,
        "learning_items": items.len(),
        "due_now": due_now,
        "feeds": {
            "active": feeds_active,
            "never_fetched": feeds_never_fetched,
            "last_fetch": last_fetch,
        },
        "articles": {
            "added_last_7_days": articles_week,
            "queued_unread": articles_queued_unread,
        },
    }))
}

// ---------------------------------------------------------------------------
// Feeds
// ---------------------------------------------------------------------------

struct FeedRow {
    id: String,
    url: String,
    title: String,
    update_interval: i32,
    last_fetched: Option<String>,
    auto_queue: bool,
}

async fn active_feeds(repo: &Repository) -> Result<Vec<FeedRow>> {
    let rows = sqlx::query(
        "SELECT id, url, title, update_interval, last_fetched, auto_queue \
         FROM rss_feeds WHERE is_active = 1 ORDER BY title",
    )
    .fetch_all(repo.pool())
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(FeedRow {
                id: row.try_get("id")?,
                url: row.try_get("url")?,
                title: row.try_get("title")?,
                update_interval: row.try_get("update_interval")?,
                last_fetched: row.try_get("last_fetched")?,
                auto_queue: row.try_get("auto_queue")?,
            })
        })
        .collect()
}

async fn list_feeds(repo: &Repository) -> Result<Value> {
    let feeds = active_feeds(repo).await?;
    let folders: std::collections::HashMap<String, String> = sqlx::query(
        "SELECT ff.feed_id, f.name FROM rss_feed_folders ff JOIN rss_folders f ON f.id = ff.folder_id",
    )
    .fetch_all(repo.pool())
    .await?
    .into_iter()
    .filter_map(|row| Some((row.try_get("feed_id").ok()?, row.try_get("name").ok()?)))
    .collect();
    Ok(Value::Array(
        feeds
            .into_iter()
            .map(|f| {
                json!({
                    "id": f.id,
                    "title": f.title,
                    "url": f.url,
                    "update_interval": f.update_interval,
                    "last_fetched": f.last_fetched,
                    "auto_queue": f.auto_queue,
                    "folder": folders.get(&f.id),
                })
            })
            .collect(),
    ))
}

/// Subscribe to a feed. Mirrors the INSERT in `commands::rss::create_rss_feed`,
/// which cannot be called without a Tauri `State`.
async fn add_feed(
    repo: &Repository,
    url: &str,
    auto_queue: bool,
    interval: i32,
    folder: Option<String>,
) -> Result<Value> {
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM rss_feeds WHERE url = ?")
        .bind(url)
        .fetch_optional(repo.pool())
        .await?;
    if let Some(id) = existing {
        bail!("already subscribed to {url} (feed {id})");
    }

    // Fetch once first, so a bad URL fails here instead of on every refresh.
    let parsed = crate::commands::rss::fetch_rss_feed_url(url.to_string())
        .await
        .map_err(|e| anyhow!("{url}: {e}"))?;

    let id = uuid::Uuid::new_v4().to_string();
    let title = if parsed.title.trim().is_empty() { url.to_string() } else { parsed.title.clone() };
    let description = Some(parsed.description.clone()).filter(|d| !d.trim().is_empty());
    sqlx::query(
        "INSERT INTO rss_feeds (id, url, title, description, category, update_interval, \
         last_fetched, is_active, date_added, auto_queue, auto_fetch_full_content, collection_id) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 1, ?7, ?8, 'manual', ?9)",
    )
    .bind(&id)
    .bind(url)
    .bind(&title)
    .bind(&description)
    .bind(&parsed.category)
    .bind(interval)
    .bind(Utc::now().to_rfc3339())
    .bind(auto_queue)
    .bind(crate::models::collection::DEFAULT_COLLECTION_ID)
    .execute(repo.pool())
    .await?;

    let feed = FeedRow {
        id: id.clone(),
        url: url.to_string(),
        title: title.clone(),
        update_interval: interval,
        last_fetched: None,
        auto_queue,
    };
    // The folder before the articles, so a feed is never seen outside it.
    if let Some(name) = &folder {
        let folder_id = funnel::ensure_folder(repo, name).await?;
        funnel::put_feed_in_folder(repo, &id, &folder_id).await?;
    }
    let added = store_new_articles(repo, &feed, parsed.items).await?;
    Ok(json!({
        "id": id,
        "title": title,
        "url": url,
        "auto_queue": auto_queue,
        "folder": folder,
        "articles_added": added,
    }))
}

fn is_due(feed: &FeedRow, now: DateTime<Utc>) -> bool {
    let Some(last) = feed.last_fetched.as_deref() else {
        return true;
    };
    match DateTime::parse_from_rfc3339(last) {
        Ok(last) => now - last.with_timezone(&Utc) >= Duration::seconds(i64::from(feed.update_interval.max(300))),
        Err(_) => true,
    }
}

/// Fetch every due feed and store its new articles.
///
/// This is the loop the desktop app runs from `RSSReader.tsx` on a 5-minute
/// timer, and only while that tab is on screen. Same steps: fetch (six at a
/// time), keep items whose link or guid is new, upsert them, stamp the feed.
/// Feeds marked `auto_queue` also have their new articles put in the queue,
/// which the app leaves to a person.
async fn refresh_feeds(repo: &Repository, force: bool) -> Result<Value> {
    use futures::stream::{self, StreamExt};

    let now = Utc::now();
    let feeds = active_feeds(repo).await?;
    let (due, skipped): (Vec<FeedRow>, Vec<FeedRow>) =
        feeds.into_iter().partition(|f| force || is_due(f, now));

    let fetched: Vec<(FeedRow, std::result::Result<crate::commands::rss::ParsedFeed, String>)> =
        stream::iter(due)
            .map(|feed| async move {
                let result = crate::commands::rss::fetch_rss_feed_url(feed.url.clone())
                    .await
                    .map_err(|e| e.to_string());
                (feed, result)
            })
            .buffer_unordered(FEED_FETCH_CONCURRENCY)
            .collect()
            .await;

    // Writes go one feed at a time: SQLite has one writer anyway.
    let mut refreshed = Vec::new();
    let mut failed = Vec::new();
    for (feed, result) in fetched {
        match result {
            Ok(parsed) => match store_new_articles(repo, &feed, parsed.items).await {
                Ok(added) => {
                    sqlx::query("UPDATE rss_feeds SET last_fetched = ? WHERE id = ?")
                        .bind(Utc::now().to_rfc3339())
                        .bind(&feed.id)
                        .execute(repo.pool())
                        .await?;
                    refreshed.push(json!({ "title": feed.title, "new_articles": added }));
                }
                Err(e) => failed.push(json!({ "title": feed.title, "url": feed.url, "error": format!("{e:#}") })),
            },
            Err(e) => failed.push(json!({ "title": feed.title, "url": feed.url, "error": e })),
        }
    }
    for f in &failed {
        eprintln!("plethora-headless: feed failed: {} ({}): {}", f["title"], f["url"], f["error"]);
    }

    Ok(json!({
        "ran_at": now.to_rfc3339(),
        "forced": force,
        "refreshed": refreshed,
        "new_articles": refreshed.iter().map(|r| r["new_articles"].as_u64().unwrap_or(0)).sum::<u64>(),
        "not_due": skipped.len(),
        "failed": failed,
    }))
}

/// Upsert the items not already stored for this feed. Returns how many were new.
async fn store_new_articles(
    repo: &Repository,
    feed: &FeedRow,
    items: Vec<crate::commands::rss::ParsedFeedItem>,
) -> Result<usize> {
    use crate::commands::rss::{upsert_rss_article, RssArticleInput};
    use std::collections::HashSet;

    let rows = sqlx::query("SELECT url, guid FROM rss_articles WHERE feed_id = ?")
        .bind(&feed.id)
        .fetch_all(repo.pool())
        .await?;
    let mut known: HashSet<String> = HashSet::new();
    for row in rows {
        if let Ok(url) = row.try_get::<String, _>("url") {
            known.insert(url);
        }
        if let Ok(Some(guid)) = row.try_get::<Option<String>, _>("guid") {
            known.insert(guid);
        }
    }

    let mut added = 0;
    for item in items {
        let is_known = known.contains(&item.link)
            || item.guid.as_ref().is_some_and(|g| known.contains(g));
        if is_known || item.link.trim().is_empty() {
            continue;
        }
        let input = RssArticleInput {
            categories: item.categories,
            feed_id: feed.id.clone(),
            url: item.link.clone(),
            guid: item.guid.clone(),
            title: item.title,
            author: item.author,
            published_date: Some(item.pub_date).filter(|d| !d.is_empty()),
            content: Some(item.content).filter(|c| !c.is_empty()),
            summary: Some(item.description).filter(|d| !d.is_empty()),
            image_url: item.image_url,
        };
        let article = upsert_rss_article(repo.pool(), input)
            .await
            .map_err(|e| anyhow!("storing {}: {e}", item.link))?;
        if feed.auto_queue {
            sqlx::query("UPDATE rss_articles SET is_queued = 1 WHERE id = ?")
                .bind(&article.id)
                .execute(repo.pool())
                .await?;
        }
        known.insert(item.link);
        if let Some(guid) = item.guid {
            known.insert(guid);
        }
        added += 1;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(last: Option<&str>, interval: i32) -> FeedRow {
        FeedRow {
            id: "f".into(),
            url: "https://example.com/feed".into(),
            title: "t".into(),
            update_interval: interval,
            last_fetched: last.map(str::to_string),
            auto_queue: false,
        }
    }

    #[test]
    fn never_fetched_feed_is_due() {
        assert!(is_due(&feed(None, 3600), Utc::now()));
    }

    #[test]
    fn feed_fetched_inside_its_interval_is_not_due() {
        let now = Utc::now();
        let last = (now - Duration::minutes(10)).to_rfc3339();
        assert!(!is_due(&feed(Some(&last), 3600), now));
        let old = (now - Duration::hours(2)).to_rfc3339();
        assert!(is_due(&feed(Some(&old), 3600), now));
    }

    #[test]
    fn db_flag_is_taken_from_anywhere_in_the_arguments() {
        let args = ["run", "--db", "x.db", "refresh-feeds"].map(String::from).to_vec();
        let (db, rest) = split_db_flag(args).unwrap();
        assert_eq!(db, Some(PathBuf::from("x.db")));
        assert_eq!(rest, ["run", "refresh-feeds"]);
    }

    #[test]
    fn feeds_add_takes_a_folder() {
        assert_eq!(parse_add_flags(&[]).unwrap(), (false, 3600, None));
        let (queue, interval, folder) =
            parse_add_flags(&["--folder", "music-drumandbass", "--queue", "--interval", "900"]).unwrap();
        assert_eq!((queue, interval, folder.as_deref()), (true, 900, Some("music-drumandbass")));
        assert!(parse_add_flags(&["--folder"]).is_err());
        assert!(parse_add_flags(&["--folder", "  "]).is_err());
    }

    #[test]
    fn token_comparison_needs_equal_bytes_and_length() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn serve_defaults_to_loopback_and_rejects_short_tokens() {
        let (listen, token_file) = parse_serve_flags(&[]).unwrap();
        assert!(listen.ip().is_loopback());
        assert_eq!(token_file, None);
        let dir = std::env::temp_dir().join(format!("plethora-token-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let short = dir.join("short");
        std::fs::write(&short, "too-short\n").unwrap();
        assert!(read_token(short.to_str()).is_err());
        let long = dir.join("long");
        std::fs::write(&long, format!("{}\n", "x".repeat(40))).unwrap();
        assert_eq!(read_token(long.to_str()).unwrap().unwrap().len(), 40);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn notifications_get_no_reply_and_unknown_methods_an_error() {
        let dir = std::env::temp_dir().join(format!("plethora-headless-{}", uuid::Uuid::new_v4()));
        let (repo, _) = open_repository_with_path(Some(dir.join("t.db"))).await.unwrap();
        let registry = crate::mcp::MCPToolRegistry::new(Arc::new(repo));
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_mcp_message(&registry, note).await.is_none());
        let bogus = json!({ "jsonrpc": "2.0", "id": 7, "method": "nope" });
        assert_eq!(handle_mcp_message(&registry, bogus).await.unwrap()["error"]["code"], -32601);
        let list = json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/list" });
        let tools = handle_mcp_message(&registry, list).await.unwrap();
        assert!(tools["result"]["tools"][0]["inputSchema"].is_object());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mcp_registry_opens_against_a_fresh_library() {
        let dir = std::env::temp_dir().join(format!("plethora-headless-{}", uuid::Uuid::new_v4()));
        let (repo, _) = open_repository_with_path(Some(dir.join("t.db"))).await.unwrap();
        let registry = crate::mcp::MCPToolRegistry::new(Arc::new(repo));
        assert!(!registry.get_tools().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
