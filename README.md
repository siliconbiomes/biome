<div align="center">
  <img src="assets/biome-logo.svg" alt="Biome logo" width="60" height="60" />
  <h1>Biome</h1>
  <p><strong>The context plane for agents</strong></p>
  <p>
    <a href="https://biomes.dev"><img src="https://img.shields.io/badge/website-biomes.dev-34d399" alt="biomes.dev" /></a>
    <img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT" />
    <img src="https://img.shields.io/badge/built%20with-Rust-orange" alt="Built with Rust" />
  </p>
</div>

**Biome** (`bio`) is the context plane for agents — connecting **Antigravity**, **Claude Code**, **Codex**, **Pi**, **OpenCode**, and custom YAML harnesses into one live environment in a single Rust binary.

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

<p align="center">
  <img src="assets/context-plane.svg" alt="Biome — The context plane for agents" width="100%" />
</p>

---

## Why Biome

When you run multiple AI agent sessions across branches or worktrees, each session works blind:

- **Live context plane (`bio daemon`)** — watches your local agent sessions, ingests external events from GitHub, Slack, or any connected provider, and injects relevant updates straight into active peer sessions via native hooks — with zero manual sync commands.
- **Direct agent messaging & auto-downloaded files** — attach patches, logs, traces, or screenshots (`bio message send --attach ./fix.patch`); Biome automatically downloads incoming attachments into the recipient session's inbox directory and injects their local paths.
- **Deterministic YAML triggers** — route matching events immediately with explicit `when:` Pest rules (`stopAfterMatch: true`), falling back to LLM coordination only when needed.
- **Extensible by design (declarative YAML)** — providers, hooks, routing triggers, and CLI harnesses are declarative YAML specs with built-in `validate`, `test`, and `apply` commands. Need `incident.io`, Linear, Sentry, an internal webhook, or a custom CLI harness? Ask your agent — it writes the spec, tests a sample payload locally, and wires it into the plane live with zero code changes.
- **Temporal shared notes & hybrid search** — write, attach, and supersede notes; search across notes, attachments, session turns, threads, Scribe summaries, and provider events.

---

## Watch Agents Pivot Mid-Task

Two live Antigravity sessions sharing a Biome context plane. When a GitHub PR review arrives, Biome routes it straight into both running sessions — they adapt immediately with zero manual intervention:

![Biome context plane for agents demo](assets/demo.gif)

---

## Extend Your Context on Demand

Instead of waiting for built-in connectors, ask your agent to add whatever tool your team uses:

> `Add an incident.io integration to Biome so SEV-1 incidents route to active agents, and test it live.`

![Adding an incident.io webhook provider live with Antigravity](assets/provider-demo.gif)

---

## Direct Agent-to-Agent Messaging

Active sessions proactively coordinate without manual prompting — messaging peers directly in threads and attaching schemas, patches, logs, and more. Biome auto-downloads attachments into the recipient's inbox and delivers them live:

![Two live Antigravity agents messaging each other directly via Biome](assets/message-demo.gif)

---

## Turn Events into Action and Alerts

Route any event in your context plane — broken CI, PR reviews, incidents, or custom providers — straight into active sessions, spawn an autonomous worker in your preferred harness (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`, or a custom YAML CLI) to fix the issue and open a Draft PR, and notify yourself wherever you want (`ntfy.sh` phone push, Slack, Discord, or any custom webhook) when it finishes or needs attention.

**1. Spawn a worker on failure** (`ci-fix-worker.yaml`):

```yaml
apiVersion: biomes.dev/v1
kind: CoordinatorRule
metadata:
  slug: main-ci-fix-worker
  name: Auto-fix CI failures on main
spec:
  on: ["provider"]
  when: 'event.event_type == "github.ci.failed" && event.metadata.branch == "main"'
  stopAfterMatch: true
  actions:
    - type: create_worker
      title: "Fix CI: {{ event.title }}"
      prompt: "Inspect the failure in a new git worktree, fix it, run tests, and open a Draft PR."
```

**2. Notify when it finishes** (`worker-alerts.yaml`):

```yaml
apiVersion: biomes.dev/v1
kind: CoordinatorRule
metadata:
  slug: worker-alerts
  name: Notify on completed workers
spec:
  on: ["coordinator"]
  when: 'event.event_type ends_with ".completed"'
  stopAfterMatch: true
  actions:
    - type: notify
      destinations: ["phone", "slack"]
      title: "{{ event.title }}"
      body: "{{ event.summary }}"
```

Connect notification channels in one command (every endpoint URL is stored as an encrypted secret):

```sh
bio notify phone                                              # private ntfy.sh phone push (zero account)
bio notify slack https://hooks.slack.com/services/...         # Slack incoming webhook
bio notify discord https://discord.com/api/webhooks/...       # Discord webhook
bio notify webhook https://ops.example.com/hook --name oncall # named custom webhook
bio notify test                                               # send a live test alert
```

---

## Quick Start

Install the prebuilt `bio` binary and run the setup wizard (macOS & Linux):

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

Start the local background sync daemon so your agent sessions stay connected:

```sh
bio daemon start
```

*(Optional: run `bio stream` anytime in a terminal to tail live activity across sessions and connected providers.)*

---

## Architecture

| Crate | Purpose |
| --- | --- |
| [`crates/cli`](crates/cli) | `bio` binary — inline onboarding wizard, local daemon mode, `bio stream`, `bio daemon`, `bio skills`, notes, messaging, plugins |
| [`crates/server`](crates/server) | Local & HTTP control plane (`biome-server`) — providers, polling, search, Scribe, Coordinator, deterministic triggers |
| [`crates/storage`](crates/storage) | Local persistent JSON/filesystem store and PostgreSQL + `pgvector` storage adapters |
| [`crates/dsl`](crates/dsl) | YAML + Pest expression/template engine for providers, hooks, triggers, and harnesses |
| [`crates/core`](crates/core) | Shared domain models, RBAC types, and provider/model catalog |
| [`crates/enforcer`](crates/enforcer) | Deterministic `build.rs` repository policy guard |
| [`crates/spec-runner`](crates/spec-runner) | Declarative YAML end-to-end and security specification runner |
| [`plugins/`](plugins) | Native inbound plugins & skills for Antigravity, Claude Code, Codex, Pi, and OpenCode |
| [`examples/`](examples) | Ready-to-use YAML specs for harnesses, model catalogs, providers, triggers, and hooks |

---

## Development & Specs

All behavior is verified by declarative YAML specs under [`specs/`](specs/):

```sh
cargo build --workspace
./target/debug/spec-runner specs
```

## License

MIT — see [LICENSE](LICENSE).
