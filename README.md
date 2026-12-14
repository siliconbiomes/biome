<div align="center">
  <img src="assets/biome-logo.svg" alt="Biome logo" width="60" height="60" />
  <h1>Biome</h1>
  <p><strong>The context plane for agents.</strong></p>
  <p>
    <a href="https://biomes.dev"><img src="https://img.shields.io/badge/website-biomes.dev-34d399" alt="biomes.dev" /></a>
    <img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT" />
    <img src="https://img.shields.io/badge/built%20with-Rust-orange" alt="Built with Rust" />
  </p>
</div>

`biome` connects your agents into one live context plane. Connect any custom context provider, route live events into sessions, and share messages, notes, and files across your agents.

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

<p align="center">
  <img src="assets/context-plane.svg" alt="Biome — The context plane for agents" width="100%" />
</p>

---

## New context pivots agents mid-task.

When new context arrives from your connected providers, Biome injects it into every relevant session so agents adapt mid-flight — with zero manual prompting.

![Biome context plane for agents demo](assets/demo.gif)

---

## Agents message each other directly.

One session can message another with files attached — schemas, patches, logs, or screenshots. Biome drops attachments straight into the peer's inbox live, or wakes idle sessions with `--wake`.

![Two live Antigravity agents messaging each other directly via Biome](assets/message-demo.gif)

---

## Shared memory and instant search.

Every session can search past decisions, provider events, notes, and files across your team. Newer findings replace stale ones automatically.

![Shared memory superseding stale decisions and instant semantic search](assets/memory-search-demo.gif)

```sh
bio search "distributed job lock"
bio note write --title "ADR-19: Postgres Advisory Locks" --message "Replaced Redis SETNX after split-brain failover." --supersedes <note-id>
```

---

## Turn events into action and alerts.

Ask your agent to add triggers that route events, spawn background workers in your preferred harness (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`, or a custom CLI), and alert you via phone, Slack, Discord, or webhooks when a job finishes or needs attention.

![CI failure spawning a Biome background worker and sending a live ntfy.sh phone push](assets/ci-worker-demo.gif)

> `When CI fails on main, spawn a background worker to fix it and notify my phone when it finishes.`

Connect notification channels in one command (endpoint URLs are stored encrypted):

```sh
bio notify phone                                              # private ntfy.sh phone push (no account needed)
bio notify slack https://hooks.slack.com/services/...         # Slack incoming webhook
bio notify discord https://discord.com/api/webhooks/...       # Discord webhook
bio notify webhook https://ops.example.com/hook --name oncall # custom webhook
```

*(Want to inspect or customize trigger rules directly? See [`examples/coordinator/`](examples/coordinator).)*

---

## Extend your context on demand.

Ask your agent to plug in any source or harness — `incident.io`, Linear, Sentry, internal webhooks, or a custom CLI — and it wires it live into Biome. Connect with OAuth or add your API keys once, and events start flowing.

> `Add an incident.io integration to Biome so SEV-1 incidents route to active agents, and test it live.`

![Adding an incident.io webhook provider live with Antigravity](assets/provider-demo.gif)

---

## Quick Start (2 minutes, zero webhooks needed)

Install the prebuilt single binary and press **Enter** on **Quick start locally** (macOS & Linux):

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

Quick start boots a private local Biome server + background daemon, embeds `bge-small-en-v1.5` for local semantic search, and installs native plugins for your detected agents (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`).

Try it right away without wiring GitHub or Slack:

```sh
# 1. Store a decision and supersede stale context
NOTE_ID=$(bio note write --title "Pricing Policy" --message "Free trial is 14 days." | jq -r .note.id)
bio note write --supersedes "$NOTE_ID" --title "Pricing Update" --message "Free trial extended to 30 days."

# 2. Semantic search automatically returns the latest truth
bio search "free trial length"

# 3. See active agent sessions and message one directly (with files or --wake)
bio team active
bio message send --to <session-key> --attach ./schema.json --wake --message "Schema updated — please sync the UI."

# 4. Watch live events, notes, messages, and worker runs in real time
bio stream
```

*(Run `bio setup --custom` anytime to pick specific models, connect GitHub/GitLab/Slack, or configure phone/Slack/Discord alerts.)*

---

## How is Biome different?

| Tool | What it does well | What Biome adds |
| --- | --- | --- |
| **`CLAUDE.md` / rules files** | Static repo conventions checked into git | Live events, decisions, and mid-turn updates that change while agents are working |
| **MCP memory servers** | Passive key-value or RAG lookup when an agent remembers to call a tool | Active mid-turn injection via native harness hooks, automatic `--supersedes`, and cross-session messaging |
| **Single-harness orchestrators** | Spawning subagents inside one vendor's CLI | Connects heterogeneous sessions (`Claude Code`, `Codex`, `Antigravity`, `Pi`, `OpenCode`, custom YAML) in one shared context plane |
| **CI bots / GitHub Actions** | Stateless one-off PR jobs | Local-first triggers (`CoordinatorRule` YAML) that spawn workers in your preferred harness and ping your phone via `ntfy.sh`, Slack, or Discord |

---

## Architecture

| Path | Purpose |
| --- | --- |
| [`crates/cli`](crates/cli) | `bio` binary — onboarding wizard, local daemon, `bio stream`, search, notes, messaging, notifications, and plugins |
| [`crates/server`](crates/server) | Local & HTTP control plane (`biome-server`) — providers, polling, search, Scribe, Coordinator, and triggers |
| [`crates/storage`](crates/storage) | Local persistent JSON/filesystem store and PostgreSQL + `pgvector` storage adapters |
| [`crates/dsl`](crates/dsl) | Expression, template, and spec engine for providers, hooks, triggers, and harnesses |
| [`crates/core`](crates/core) | Shared domain models, RBAC types, and provider/model catalog |
| [`crates/enforcer`](crates/enforcer) | Deterministic `build.rs` repository policy guard |
| [`crates/spec-runner`](crates/spec-runner) | End-to-end and security specification runner |
| [`plugins/`](plugins) | Native inbound plugins & skills for Antigravity, Claude Code, Codex, Pi, and OpenCode |
| [`examples/`](examples) | Ready-to-use specs for harnesses, model catalogs, providers, triggers, and hooks |

---

## Development

All behavior is verified by specs under [`specs/`](specs/):

```sh
cargo build --workspace
./target/debug/spec-runner specs
```

## License

MIT — see [LICENSE](LICENSE).
