# Plethora fork roadmap

**What this is.** A personal fork of [melpomenex/Plethora](https://github.com/melpomenex/Plethora),
the reading and learning app, made into an information funnel: what the owner follows comes in on an
always-on machine with no window open, lands sorted in one Plethora library, is ranked against the
owner's taste, and the best of each slice goes to the Discord channel it belongs in. The app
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
(eight releases since 2026-11-16), and the owner's Discord bot, a separate project, reads them.
Delivery goes through that bot. Nothing runs the binary on a schedule yet and no Discord channel is
fed: that is the One channel fed milestone's last step, and it is configuration, not code.

## Sources

What comes in, and how it lands sorted.

- Every source as a feed: YouTube channels, Substack, podcasts, arXiv listings and subreddits through their feed URLs, with `feeds add --folder` so each lands in its slice on arrival, and `feeds import` for an OPML file.
- The owner's own links: `import links` takes a list of urls with where each was shared and keeps them as rated-up items, and each link shared after that follows.
- The same story from several feeds shows once: the app's story clusters, run after every refresh.

## Taste

Ranking what came in against what the owner likes, slice by slice.

- `rate <item> up|down`: a rating from any outlet, kept as the library's own, so a thumbs-down on a post lowers that author and feed next time.
- Seeds from what the owner keeps and plays: `taste import FILE` reads weighted names (artists, directors, games) exported by tools outside this repo, each scoped to a folder or a prefix of folders, kept apart from hand-made rules, never outweighing one, and replaced whole on the next import of the same source. The lists stay in the local library and are never committed here. — SHIPPED
- `taste like|dislike <author|title|tag|feed> <value>`: the app's own feed rules from the command line, so the same rules rank in the app and headless. — SHIPPED
- `picks <folder> --outlet <name>`: the slice's items from the last few days, ranked by the like/dislike rules and the app's thumbs, anything thumbed down or ruled net-negative left out, the same story from two feeds shown once, as JSON with the rules that lifted each one; `sent <outlet> <ids>` marks what went out, and that outlet is never handed it again. — SHIPPED

## Discord

Each slice's picks into the channel it belongs in. The posting is the owner's Discord bot's, so Plethora never holds a Discord credential.

- A slice for each channel with a home: a folder per channel, and a channel with no folder gets nothing.
- Reactions on a posted pick come back as `rate`: the bot reads them, Plethora keeps them.
- The bot's daily digest takes a slice as a feed: its `picks` go first, one batched post a channel a day, at most its cap, nothing when nothing clears the bar, never a link already in the channel, and `sent` marks what was posted (built in the bot, outside this repo). — SHIPPED

## Headless

The second binary: the library's upkeep, the funnel's commands and the MCP tools, with no window.

- Running on an always-on machine: `run refresh-feeds` on a schedule, so feeds stay current with no app open, and `serve` for the bot and for MCP clients on other machines.
- `headless` offered upstream as a pull request, so the fork carries only its build.
- `plethora-headless mcp`: the app's existing MCP tools over stdio, from the same library and migrations the desktop app uses — SHIPPED
- `status`, `feeds list`, `feeds add` and `run refresh-feeds`: library counts as JSON, and feed upkeep from a scheduler instead of the RSS tab's 5-minute timer that runs only while the tab is on screen — SHIPPED
- `serve`: the MCP tools over HTTP for a client on another machine, on loopback by default; any other address needs a bearer token of 32+ characters, and a request carrying a browser Origin is refused — SHIPPED

## Weekly build

The fork-only workflow on `main` that turns `headless` plus upstream's latest main into a release, so the machine that runs it only ever downloads.

- Every week: replay `headless` onto upstream's main, build plethora-headless.exe on a Windows runner, smoke-test it on a fresh library (migrations, the MCP handshake, a real feed) and publish a release; nothing is published when the build or the test fails or when nothing moved — SHIPPED
- The smoke test covers `serve`: no token, a wrong token and a browser Origin refused; initialize, a notification and tools/list over HTTP; serving on 0.0.0.0 with no token refuses to start — SHIPPED

## Milestones

- **One channel fed.** One Discord channel gets a daily roundup picked from the library by the owner's rules, with no app open and nothing posted twice. Rolls up: Sources, Taste, Discord.
- **The funnel learns.** A reaction in Discord changes what comes next, and the owner's own links and collections seed each slice's taste. Rolls up: Taste, Discord.
- **The library keeps itself.** Feeds refresh on an always-on machine with no app open, and the bot and MCP clients on other machines reach the library through `serve`. Rolls up: Headless.

## Postponed

- **A model reading every item.** The rules, ratings and clusters come first and cost nothing to run; an LLM pass (the app's smart tagging has one) is for what they measurably miss, once a channel's reactions show where that is.

## Not doing

- **Posting each item as it arrives.** That is the feed-bot flood the digest was built against: one batched post a channel a day, or none.
- **A Discord bot or webhooks in Plethora.** The owner's bot already holds the Discord token, the channel lists and every link posted there; a second poster would need its own credentials, and a webhook cannot see reactions.
- **Fork-only files on `headless`.** The funnel's commands are generic (feeds, rules, picks, ratings) and go on `headless` for upstream; the workflow and this roadmap live on `main`, so `headless` stays commits that apply to upstream as they are.
- **Upstream's `mcp::server::MCPServer`.** Nothing starts it and MCP clients would reject it (it sends `input_schema`/`is_error` where MCP requires `inputSchema`/`isError`, answers notifications and loops after stdin closes); the binary reuses `MCPToolRegistry` instead.
- **Browser access to `serve`.** No browser page belongs there, and a request with an Origin header is the DNS-rebinding route, so it is refused.
- **The app's own direction.** Upstream's plans are upstream's, in `openspec/`; this file tracks only the fork.

---
*Last reviewed: 2026-12-18*
