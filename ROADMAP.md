# Plethora fork roadmap

**What this is.** Erik's fork of [melpomenex/Plethora](https://github.com/melpomenex/Plethora), the
reading and learning app, made into his information funnel: what he follows comes in on an always-on
box with no window open, lands sorted in one Plethora library, is ranked against his taste, and the
best of each slice goes to the Discord channel it belongs in, on HomeSpiral and DownSpiral. The app
and its direction (`openspec/`) are upstream's; this roadmap covers what the fork adds:
`plethora-headless`, the funnel's commands on it, and the weekly build that publishes it. Three
constraints shape it. **A library is the same library whichever binary opens it** (the same SQLite
file, migrations and repository code), so whatever the funnel sorts and ranks can be read and
corrected in the desktop app. **Taste lives in the library**: the ranking uses the app's own feed
rules, ratings and tags, never a copy kept beside them, so changing an outlet loses nothing. **The
`headless` branch stays a clean pull request against upstream**, touching upstream's code as little
as it can (two places today: `pub mod headless;` in lib.rs and `pub(crate)` on `upsert_rss_article`),
with everything fork-only on `main`.

**Status.** [WIP](https://www.repostatus.org/#wip). The funnel's first half shipped on 2026-12-18:
folders, taste rules, `picks` and sent-marks are in release `headless-2026.12.18-6f62b4d-f965ff8`
(eight releases since 2026-11-16), and colclank's digest reads them from its v0.1355.0. Delivery
goes through colclank (Erik, 2026-12-15: "Through colclank"). Nothing on ARISTOPHANATIK runs the
binary yet and no Discord channel has a Plethora feed switched on: that is the One channel fed
milestone's last step, and it is configuration, not code.

## Sources

What comes in, and how it lands sorted.

- Every source as a feed: YouTube channels, Substack, podcasts, arXiv listings and subreddits through their feed URLs, with `feeds add --folder` so each lands in its slice on arrival, and `feeds import` for an OPML file.
- Erik's own links: `import links` takes a list of urls with where each was shared and keeps them as rated-up items; the first list is his backlog in colclank's log, and each link he shares after that follows.
- The same story from several feeds shows once: the app's story clusters, run after every refresh.

## Taste

Ranking what came in against what Erik likes, slice by slice.

- `rate <item> up|down`: a rating from any outlet, kept as the library's own, so a thumbs-down on a post lowers that author and feed next time.
- Music slices weigh artists by his listening: the Last.fm history colclank already holds (264,855 scrobbles), read in as like rules on artist names.
- `taste like|dislike <author|title|tag|feed> <value>`: the app's own feed rules from the command line, so the same rules rank in the app and headless. — SHIPPED
- `picks <folder> --outlet <name>`: the slice's items from the last few days, ranked by his like/dislike rules and the app's thumbs, anything thumbed down or ruled net-negative left out, the same story from two feeds shown once, as JSON with the rules that lifted each one; `sent <outlet> <ids>` marks what went out, and that outlet is never handed it again. — SHIPPED

## Discord

Each slice's picks into the channel it belongs in. The posting is colclank's, so Plethora never holds a Discord credential.

- A slice for each channel with a home, HomeSpiral first: a folder per channel (`books-*`, `gaming-*`, `music-*`, `video-*`, `programming` and the rest), and a channel with no folder gets nothing.
- Reactions on a posted pick come back as `rate`: colclank reads them, Plethora keeps them.
- colclank's daily digest takes a slice as a feed, `plethora:<folder>`: its `picks` go to the curate call first, one batched post a channel a day, at most its cap, nothing when nothing clears the bar, never a link already in the channel, and `sent` marks what was posted (colclank v0.1355.0, with a line on its own roadmap). — SHIPPED

## Headless

The second binary: the library's upkeep, the funnel's commands and the MCP tools, with no window.

- Running on the always-on box: `run refresh-feeds` on a schedule, so feeds stay current with no app open, and `serve` for colclank and for Claude Code on the other PCs.
- `headless` offered upstream as a pull request, so the fork carries only its build.
- `plethora-headless mcp`: the app's existing MCP tools over stdio, from the same library and migrations the desktop app uses — SHIPPED
- `status`, `feeds list`, `feeds add` and `run refresh-feeds`: library counts as JSON, and feed upkeep from a scheduler instead of the RSS tab's 5-minute timer that runs only while the tab is on screen — SHIPPED
- `serve`: the MCP tools over HTTP for a client on another machine, on loopback by default; any other address needs a bearer token of 32+ characters, and a request carrying a browser Origin is refused — SHIPPED

## Weekly build

The fork-only workflow on `main` that turns `headless` plus upstream's latest main into a release, so the machine that runs it only ever downloads.

- Every week: replay `headless` onto upstream's main, build plethora-headless.exe on a Windows runner, smoke-test it on a fresh library (migrations, the MCP handshake, a real feed) and publish a release; nothing is published when the build or the test fails or when nothing moved — SHIPPED
- The smoke test covers `serve`: no token, a wrong token and a browser Origin refused; initialize, a notification and tools/list over HTTP; serving on 0.0.0.0 with no token refuses to start — SHIPPED

## Milestones

- **One channel fed.** One HomeSpiral channel gets a daily roundup picked from the library by Erik's rules, with no app open and nothing posted twice. Rolls up: Sources, Taste, Discord.
- **The funnel learns.** A reaction in Discord changes what comes next, and his own links and listening seed each slice's taste. Rolls up: Taste, Discord.
- **The library keeps itself.** Feeds refresh on the always-on box with no app open, and colclank and Claude Code on any PC reach the library through `serve`. Rolls up: Headless.

## Postponed

- **A model reading every item.** The rules, ratings and clusters come first and cost nothing to run; an LLM pass (the app's smart tagging has one) is for what they measurably miss, once a channel's reactions show where that is.

## Not doing

- **Posting each item as it arrives.** That is the feed-bot flood colclank's digest was built against: one batched post a channel a day, or none.
- **A Discord bot or webhooks in Plethora.** colclank is the house's Discord bot and already holds the token, both servers' channel lists and every link posted there; a second poster would need its own credentials, and a webhook cannot see reactions.
- **Fork-only files on `headless`.** The funnel's commands are generic (feeds, rules, picks, ratings) and go on `headless` for upstream; the workflow and this roadmap live on `main`, so `headless` stays commits that apply to upstream as they are.
- **Upstream's `mcp::server::MCPServer`.** Nothing starts it and MCP clients would reject it (it sends `input_schema`/`is_error` where MCP requires `inputSchema`/`isError`, answers notifications and loops after stdin closes); the binary reuses `MCPToolRegistry` instead.
- **Browser access to `serve`.** No browser page belongs there, and a request with an Origin header is the DNS-rebinding route, so it is refused.
- **The app's own direction.** Upstream's plans are upstream's, in `openspec/`; this file tracks only the fork.

---
*Last reviewed: 2026-12-18*
