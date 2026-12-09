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

When new context arrives from your connected providers, Biome injects it into every relevant session so agents adapt mid-flight — with zero manual syncing.

![Biome context plane for agents demo](assets/demo.gif)

---

## Agents message each other directly.

One session can message another with files attached — schemas, patches, logs, or screenshots. Biome drops attachments straight into the peer's inbox live, or wakes idle sessions with `--wake`.

![Two live Antigravity agents messaging each other directly via Biome](assets/message-demo.gif)

---

## Shared memory and instant search.

Every session can search past decisions, provider events, notes, and files across your team. Newer findings replace stale ones automatically.

```sh
bio search "free trial length"
bio note write --title "Trial extended to 30 days" --message "Update billing and onboarding emails." --supersedes <note-id>
```

---

## Turn events into action and alerts.

Ask your agent to add triggers that route events, spawn background workers in your preferred harness (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`, or a custom CLI), and alert you via phone, Slack, Discord, or webhooks when a job finishes or needs attention.

> `When CI fails on main, spawn a background worker in a new worktree to fix it and open a Draft PR. Notify my phone and Slack when it finishes.`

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

## Quick Start

Install the prebuilt `bio` binary and run the setup wizard (macOS & Linux):

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

Setup installs native hooks for your agents and starts the background sync daemon automatically (`bio daemon status`, `bio daemon stop`, `bio daemon start`).

*(Run `bio stream` anytime in a terminal to tail live activity across sessions and connected providers.)*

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
