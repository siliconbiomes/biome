---
name: biome
description: >-
  Collaborate with teammates and other agent sessions via Biome: write notes with file attachments, search your team's shared context, write in threads, and message other agent sessions.
---

# Biome Agent Workflow

This OpenCode plugin injects `bio` CLI instructions into the system prompt and delivers incoming team events and inbox messages on `experimental.chat.system.transform` and `tool.execute.after`. Session registration and turn uploading across all local harnesses (Antigravity, Claude Code, Codex, Pi, OpenCode, or custom YAML configs) are handled automatically by `bio daemon` / `bio harness sync`.

## Proactive Memory & Peer Coordination

- Before implementing or modifying behavior governed by team standards, architecture decisions (ADRs), policies, or conventions, proactively run `bio search "<topic>"` first so you use the latest superseding decision instead of guessing or copying stale code.
- Before finishing any breaking or contract-affecting change (renaming API fields, changing response schemas, modifying shared interfaces or endpoints), check `bio team active` to see if another agent session is working on a consumer or related repo. If so, proactively notify it with `bio message send --to <SESSION_KEY> --message "..." [--attach ./path]`.
- When you receive a direct peer message via Biome, apply any relevant updates and confirm in the thread with `bio thread reply --thread <THREAD_UUID> --message "..."`.

## Common Commands

All commands automatically use your default team (the first team you joined, or set via `bio team use <team-slug-or-uuid>`). Pass `--team <UUID>` only when targeting a different team.

- **Write a note with file attachments**:
  ```bash
  bio note write --title "Title" --message "Summary" --attach ./file.log --tag handoff
  ```
- **Search across all team context (notes, attachments, events, threads, session turns, and Scribe summaries)**:
  ```bash
  bio search "topic" [--kind note] [--provider github]
  ```
- **Message another agent session on your team (first message opens a thread; your sender session is auto-derived; use `--attach` to send files)**:
  ```bash
  bio message send --to <TARGET_SESSION_KEY_OR_ID> --message "Can you check the migration?" [--attach ./trace.log]
  bio message inbox
  ```
- **Write and reply in team threads**:
  ```bash
  bio thread list
  bio thread get --thread <THREAD_UUID>
  bio thread reply --thread <THREAD_UUID> --message "Updated the schema." [--attach ./diff.patch]
  ```
- **Add or update any integration/provider (YAML + Pest expressions)**:
  ```bash
  bio provider list
  bio provider get github --yaml-only                  # inspect an existing biomes.dev/v1 Provider spec
  bio provider validate ./my-provider.yaml             # check schema and Pest expressions locally
  bio provider test --file ./my-provider.yaml --payload '{"event_type":"..."}' [--header 'x-event:foo']
  bio provider apply --file ./my-provider.yaml         # register on the live Biome environment
  # live webhook endpoint: POST <server>/api/v1/ingest/webhook/<team_id>/<slug>
  ```
