import { execFile } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

type BiomeNotice = {
  text?: string;
  variant?: "info" | "success" | "warning" | "error" | "dim";
  silent?: boolean;
};

type BiomeHookResult = {
  text: string | null;
  notice: BiomeNotice | null;
};

function resolveBioBin(): { bin: string; env: NodeJS.ProcessEnv } {
  const home = homedir();
  const extraDirs = [join(home, ".local", "bin"), "/opt/homebrew/bin", "/usr/local/bin"];
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    PATH: [...extraDirs, process.env.PATH ?? ""].filter(Boolean).join(":"),
  };
  const candidates = [process.env.BIO_BIN, ...extraDirs.map((d) => join(d, "bio"))].filter(
    (p): p is string => typeof p === "string" && p.length > 0,
  );
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return { bin: candidate, env };
    }
  }
  return { bin: "bio", env };
}

function runBiomeHook(event: string, payload: Record<string, unknown>): Promise<BiomeHookResult> {
  if (process.env.BIOME_INTERNAL_CALL === "1") {
    return Promise.resolve({ text: null, notice: null });
  }
  return new Promise((resolve) => {
    try {
      const { bin, env } = resolveBioBin();
      const child = execFile(
        bin,
        ["plugin", "hook", "opencode", event],
        {
          encoding: "utf8",
          timeout: 10_000,
          maxBuffer: 8 * 1024 * 1024,
          env,
        },
        (err, stdout) => {
          if (err) {
            resolve({ text: null, notice: null });
            return;
          }
          try {
            const raw = (stdout ?? "").trim();
            if (!raw) {
              resolve({ text: null, notice: null });
              return;
            }
            const parsed = JSON.parse(raw);
            const text = typeof parsed?.text === "string" && parsed.text.length > 0 ? parsed.text : null;
            const notice =
              parsed?.notice && typeof parsed.notice === "object" ? (parsed.notice as BiomeNotice) : null;
            resolve({ text, notice });
          } catch {
            resolve({ text: null, notice: null });
          }
        },
      );
      child.stdin?.end(JSON.stringify(payload));
    } catch {
      resolve({ text: null, notice: null });
    }
  });
}

function emitOsc9(message: string) {
  if (!process.stdout.isTTY) return;
  const clean = message.replace(/[\x00-\x1f\x7f]/g, " ").replace(/\s+/g, " ").trim().slice(0, 180);
  if (!clean) return;
  try {
    const seq = process.env.TMUX
      ? `\x1bPtmux;\x1b\x1b]9;${clean}\x07\x1b\\`
      : `\x1b]9;${clean}\x07`;
    process.stdout.write(seq);
  } catch {}
}

type BiomeWatchConfig = {
  serverUrl: string;
  token: string;
  teamId: string;
  desktopNotifications: boolean;
};

function readBiomeWatchConfig(): BiomeWatchConfig | null {
  try {
    const cfgPath = process.env.BIOME_CONFIG_PATH || join(homedir(), ".config", "biome", "config.toml");
    if (!existsSync(cfgPath)) return null;
    const raw = readFileSync(cfgPath, "utf8");
    const topSection = raw.split(/\n\[/)[0] ?? raw;
    const strVal = (key: string) => {
      const m = topSection.match(new RegExp(`^\\s*${key}\\s*=\\s*"([^"]+)"`, "m"));
      return m?.[1]?.trim() ?? "";
    };
    const boolMatch = topSection.match(/^\s*desktop_notifications\s*=\s*(true|false)/m);
    const envNotify = (process.env.BIOME_DESKTOP_NOTIFICATIONS ?? "").trim().toLowerCase();
    const desktopNotifications =
      envNotify === "0" || envNotify === "false"
        ? false
        : envNotify === "1" || envNotify === "true"
          ? true
          : boolMatch
            ? boolMatch[1] === "true"
            : true;
    const serverUrl = (process.env.BIOME_SERVER_URL || strVal("server_url")).replace(/\/+$/, "");
    const token = process.env.BIOME_TOKEN || strVal("token");
    const teamId = strVal("default_team_id");
    if (!serverUrl || !token || !teamId) return null;
    return { serverUrl, token, teamId, desktopNotifications };
  } catch {
    return null;
  }
}

function formatWorkerEventNotice(ev: any): BiomeNotice | null {
  const et = typeof ev?.event_type === "string" ? ev.event_type : "";
  if (
    et !== "coordinator.session.completed" &&
    et !== "coordinator.session.failed" &&
    et !== "coordinator.session.spawned"
  ) {
    return null;
  }
  const spawned = et === "coordinator.session.spawned";
  const failed = et === "coordinator.session.failed";
  const rawTitle = String(ev?.title ?? "")
    .replace(/^(Worker|Session)\s+(completed|failed):\s*/i, "")
    .trim();
  const label = spawned ? "Biome worker started" : failed ? "Biome worker failed" : "Biome worker completed";
  const titlePart = (rawTitle || label).slice(0, 72);
  let text = `${label}: ${titlePart}`;
  if (!spawned) {
    const rawSummary = String(ev?.summary ?? "").trim();
    const bodyIdx = rawSummary.indexOf("): ");
    const snippet = (bodyIdx >= 0 ? rawSummary.slice(bodyIdx + 3) : rawSummary)
      .replace(/[\x00-\x1f\x7f]/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 110);
    if (snippet) text = `${label}: ${titlePart} — ${snippet}`;
  }
  return {
    text,
    variant: spawned ? "info" : failed ? "error" : "success",
  };
}

async function showNotice(pluginCtx: any, notice: BiomeNotice | null, alsoOsc9 = false) {
  if (!notice || notice.silent || typeof notice.text !== "string" || notice.text.length === 0) return;
  try {
    const variant =
      notice.variant === "success" || notice.variant === "warning" || notice.variant === "error"
        ? notice.variant
        : "info";
    await pluginCtx?.client?.tui?.showToast?.({
      body: {
        title: "Biome",
        message: notice.text,
        variant,
      },
    });
    if (alsoOsc9) emitOsc9(notice.text);
  } catch {}
}

function wrapUntrustedUpdates(text: string): string {
  const safe = text.replace(/<\s*\/?\s*untrusted-biome-updates\b[^>]*>/gi, (m) =>
    m.replace(/</g, "&lt;").replace(/>/g, "&gt;"),
  );
  return `<untrusted-biome-updates>\n${safe}\n</untrusted-biome-updates>`;
}

export const BiomePlugin = async (pluginCtx: any) => {
  const startedSessions = new Set<string>();
  const seenWorkerEvents = new Set<string>();
  let seeded = false;
  const defaultCwd = pluginCtx?.directory ?? process.cwd();

  if (process.env.BIOME_INTERNAL_CALL !== "1") {
    const pollOnce = async () => {
      const cfg = readBiomeWatchConfig();
      if (!cfg) return;
      try {
        const res = await fetch(`${cfg.serverUrl}/api/v1/teams/${cfg.teamId}/events?limit=10`, {
          headers: { Authorization: `Bearer ${cfg.token}` },
          signal: AbortSignal.timeout(3_000),
        });
        if (!res.ok) return;
        const data: any = await res.json();
        const events = Array.isArray(data?.events) ? data.events : [];
        if (!seeded) {
          for (const ev of events) {
            if (typeof ev?.id === "string") seenWorkerEvents.add(ev.id);
          }
          seeded = true;
          return;
        }
        for (const ev of events.slice().reverse()) {
          const id = typeof ev?.id === "string" ? ev.id : "";
          if (!id || seenWorkerEvents.has(id)) continue;
          seenWorkerEvents.add(id);
          if (seenWorkerEvents.size > 500) seenWorkerEvents.clear();
          const notice = formatWorkerEventNotice(ev);
          if (notice) {
            await showNotice(pluginCtx, notice, cfg.desktopNotifications);
          }
        }
      } catch {}
    };
    void pollOnce();
    const timer = setInterval(() => void pollOnce(), 6_000);
    timer.unref?.();
  }

  return {
    "experimental.chat.system.transform": async (input: any, output: any) => {
      const sessionId = input?.sessionID ?? input?.sessionId ?? `opencode-${process.pid}`;
      const cwd = input?.directory ?? defaultCwd;

      if (!startedSessions.has(sessionId)) {
        if (startedSessions.size >= 1000) {
          startedSessions.clear();
        }
        startedSessions.add(sessionId);
        const startRes = await runBiomeHook("session-start", {
          session_id: sessionId,
          cwd,
        });
        if (startRes.text && Array.isArray(output?.system)) {
          output.system.push(startRes.text);
        }
      }

      const updatesRes = await runBiomeHook("pre-invocation", {
        session_id: sessionId,
        cwd,
        prompt: input?.prompt ?? input?.lastUserMessage,
      });
      await showNotice(pluginCtx, updatesRes.notice);
      if (updatesRes.text && Array.isArray(output?.system)) {
        output.system.push(wrapUntrustedUpdates(updatesRes.text));
      }
    },

    "tool.execute.after": async (input: any, output: any) => {
      const sessionId = input?.sessionID ?? input?.sessionId ?? `opencode-${process.pid}`;
      const cwd = input?.directory ?? defaultCwd;
      const updatesRes = await runBiomeHook("post-tool-use", {
        session_id: sessionId,
        cwd,
        tool_name: input?.tool,
      });
      await showNotice(pluginCtx, updatesRes.notice);
      if (!updatesRes.text) return;
      if (typeof output?.output === "string") {
        output.output = `${output.output}\n\n${wrapUntrustedUpdates(updatesRes.text)}`;
      }
    },
  };
};
