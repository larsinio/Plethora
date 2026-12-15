# Plethora fork roadmap

**What this is.** Erik's fork of [melpomenex/Plethora](https://github.com/melpomenex/Plethora), the
reading and learning app. The app is upstream's, and so is its direction (`openspec/`): this roadmap
covers only what the fork adds. That is `plethora-headless`, a second binary that keeps a Plethora
library current on an always-on box with no window open and serves its MCP tools to Claude Code on
other PCs, and the weekly build that publishes it. Two constraints shape it: **a library is the same
library whichever binary opens it** (the same SQLite file, migrations and repository code), and **the
`headless` branch stays a clean pull request against upstream**, touching upstream's code in two places
(`pub mod headless;` in lib.rs and `pub(crate)` on `upsert_rss_article`), with everything fork-only on
`main`.

**Status.** [Active](https://www.repostatus.org/#active). The weekly build has published seven releases
since 2026-11-16, the newest on 2026-12-15; the fork's own code last moved on 2026-11-15. Nothing on
ARISTOPHANATIK runs the binary yet.

## Headless

The second binary: the library's upkeep and its MCP tools, with no window.

- Running on the always-on box: `run refresh-feeds` on a schedule, so feeds stay current with no app open, and `serve` for Claude Code on the other PCs.
- `headless` offered upstream as a pull request, so the fork carries only its build.
- `plethora-headless mcp`: the app's existing MCP tools over stdio, from the same library and migrations the desktop app uses — SHIPPED
- `status`, `feeds list`, `feeds add` and `run refresh-feeds`: library counts as JSON, and feed upkeep from a scheduler instead of the RSS tab's 5-minute timer that runs only while the tab is on screen — SHIPPED
- `serve`: the MCP tools over HTTP for a client on another machine, on loopback by default; any other address needs a bearer token of 32+ characters, and a request carrying a browser Origin is refused — SHIPPED

## Weekly build

The fork-only workflow on `main` that turns `headless` plus upstream's latest main into a release, so the machine that runs it only ever downloads.

- Every week: replay `headless` onto upstream's main, build plethora-headless.exe on a Windows runner, smoke-test it on a fresh library (migrations, the MCP handshake, a real feed) and publish a release; nothing is published when the build or the test fails or when nothing moved — SHIPPED
- The smoke test covers `serve`: no token, a wrong token and a browser Origin refused; initialize, a notification and tools/list over HTTP; serving on 0.0.0.0 with no token refuses to start — SHIPPED

## Milestones

- **The library keeps itself.** Feeds refresh on the always-on box with no app open, and Claude Code on any PC reaches the library through `serve`. Rolls up: Headless.

## Not doing

- **Fork-only files on `headless`.** The workflow and this roadmap live on `main`, so `headless` stays two commits that apply to upstream as they are.
- **Upstream's `mcp::server::MCPServer`.** Nothing starts it and MCP clients would reject it (it sends `input_schema`/`is_error` where MCP requires `inputSchema`/`isError`, answers notifications and loops after stdin closes); the binary reuses `MCPToolRegistry` instead.
- **Browser access to `serve`.** No browser page belongs there, and a request with an Origin header is the DNS-rebinding route, so it is refused.
- **The app's own direction.** Upstream's plans are upstream's, in `openspec/`; this file tracks only the fork.

---
*Last reviewed: 2026-12-15*
