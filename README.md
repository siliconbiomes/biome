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

`biome` installs wherever your agents run — your laptop, cloud VMs, or across your entire team — so every agent shares one live context plane, messages peers directly, and automatically receives relevant context without manual prompting.

- **Install everywhere your agents run:** Connect sessions across local machines, remote VMs, and teammates (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`, or custom CLIs).
- **Safe & zero-token local control plane:** Runs local `bge-small-en-v1.5` embeddings + our prompt-injection-hardened [`biome-router-gemma4-e2b`](https://huggingface.co/siliconbiomes/biome-router-gemma4-e2b-gguf) (`Q4_K_M`, 299/300 noisy routing benchmark, 35/35 injection defense) so frontier tokens are spent only on actual coding work.
- **Built-in Context Explorer (`bio ui`):** Open a clean browser UI directly from `bio` to visualize connected providers and agents, inspect routing decisions, and search, create, supersede, pin, or delete notes.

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

## Turn events into action.

Ask your agent to add triggers that route events and spawn background workers in your preferred harness (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`, or a custom CLI).

![CI failure spawning a Biome background worker](assets/ci-worker-demo.gif)

> `When CI fails on main, spawn a background worker to fix it and open a draft PR.`

*(Want to inspect or customize trigger rules directly? See [`examples/coordinator/`](examples/coordinator).)*

---

## Extend your context on demand.

Ask your agent to plug in any source or harness — `incident.io`, Linear, Sentry, internal webhooks, or a custom CLI — and it wires it live into Biome. Connect with OAuth or add your API keys once, and events start flowing.

> `Add an incident.io integration to Biome so SEV-1 incidents route to active agents, and test it live.`

![Adding an incident.io webhook provider live with Antigravity](assets/provider-demo.gif)

---

## Quick Start

Install the prebuilt single binary and press **Enter** on **Quick start locally** (macOS & Linux):

```sh
curl -fsSL https://biomes.dev/install.sh | sh
```

Quick start boots a private local Biome server + background daemon, embeds `bge-small-en-v1.5` for local semantic search, pulls our local `biome-router-gemma4-e2b` zero-token router, and installs native plugins for your detected agents (`Antigravity`, `Claude Code`, `Codex`, `Pi`, `OpenCode`).

Try it right away without wiring GitHub or Slack:

```sh
# 1. Open the built-in Context Explorer UI (live map, notes CRUD, routing inspector)
bio ui

# 2. Store a decision and supersede stale context
NOTE_ID=$(bio note write --title "Pricing Policy" --message "Free trial is 14 days." | jq -r .note.id)
bio note write --supersedes "$NOTE_ID" --title "Pricing Update" --message "Free trial extended to 30 days."

# 3. Semantic search automatically returns the latest truth (and auto-injects into new turns)
bio search "free trial length"

# 4. See active agent sessions across VMs/teammates and message one directly
bio team active
bio message send --to <session-key> --attach ./schema.json --wake --message "Schema updated — please sync the UI."

# 5. Watch live events, notes, messages, and worker runs in the terminal
bio stream
```

*(Run `bio setup --custom` anytime to pick specific models or connect GitHub/GitLab/Slack.)*

---

## Local GGUF Models

Biome runs two local GGUF models so semantic search, auto-recall filtering, and event routing cost **$0 in frontier tokens**:

| Model | Purpose | Runtime | Size |
| --- | --- | --- | --- |
| `bge-small-en-v1.5-q8_0.gguf` | Vector embeddings (384-dim semantic search) | Built-in Rust Candle (embedded in `bio`, zero extra download) | ~35 MB |
| [`biome-router-gemma4-e2b`](https://huggingface.co/siliconbiomes/biome-router-gemma4-e2b-gguf) (`Q4_K_M`) | Event routing, worker spawning & auto-recall filtering (fine-tuned, prompt-injection hardened) | Managed `llama-server` (`llama.cpp`), downloaded in the background on `bio setup` | ~3.2 GB |

- **Cache paths:** Models are downloaded from HuggingFace and cached in `~/.local/share/biome/models/` (Linux) or `~/Library/Application Support/biome/models/` (macOS), overridable via `BIOME_MODELS_DIR`. The managed `llama-server` runtime is stored alongside them in `bin/llama.cpp/`.
- **Control or swap anytime:** Check progress with `bio router status`, stop or cancel with `bio router stop`, or run `bio setup --custom` to use Ollama or any cloud/OpenAI-compatible endpoint instead.

---

## How is Biome different?

| Tool | What it does well | What Biome adds |
| --- | --- | --- |
| **`CLAUDE.md` / rules files** | Static repo conventions checked into git | Live events, decisions, and mid-turn updates that change while agents are working |
| **MCP memory servers** | Passive key-value or RAG lookup when an agent remembers to call a tool | Active mid-turn injection via native harness hooks, automatic `--supersedes`, and cross-session messaging |
| **Single-harness orchestrators** | Spawning subagents inside one vendor's CLI | Connects heterogeneous sessions (`Claude Code`, `Codex`, `Antigravity`, `Pi`, `OpenCode`, custom YAML) in one shared context plane |
| **CI bots / GitHub Actions** | Stateless one-off PR jobs | Local-first triggers (`CoordinatorRule` YAML) that route live events and spawn workers in your preferred harness |

---

## Architecture

| Path | Purpose |
| --- | --- |
| [`crates/cli`](crates/cli) | `bio` binary — onboarding wizard, local daemon, local router, `bio stream`, search, notes, messaging, and plugins |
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
