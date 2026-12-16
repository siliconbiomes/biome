import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

type BiomeNotice = {
  text?: string;
  status?: string;
  level?: "info" | "warning" | "error";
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
        ["plugin", "hook", "pi", event],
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

function showNotice(ctx: any, notice: BiomeNotice | null) {
  if (!notice) return;
  try {
    if (!notice.silent && typeof notice.text === "string" && notice.text.length > 0) {
      ctx?.ui?.notify?.(notice.text, notice.level ?? "info");
    }
    if (typeof notice.status === "string" && notice.status.length > 0) {
      const color =
        notice.variant === "success"
          ? "success"
          : notice.variant === "error"
            ? "error"
            : notice.variant === "dim"
              ? "dim"
              : "accent";
      const styled =
        typeof ctx?.ui?.theme?.fg === "function" ? ctx.ui.theme.fg(color, notice.status) : notice.status;
      ctx?.ui?.setStatus?.("biome", styled);
    }
  } catch {}
}

function wrapUntrustedUpdates(text: string): string {
  const safe = text.replace(/<\s*\/?\s*untrusted-biome-updates\b[^>]*>/gi, (m) =>
    m.replace(/</g, "&lt;").replace(/>/g, "&gt;"),
  );
  return `<untrusted-biome-updates>\n${safe}\n</untrusted-biome-updates>`;
}

export default function biomeExtension(pi: any) {
  let startedSession: string | null = null;

  pi.on("before_agent_start", async (event: any, ctx: any) => {
    const sessionId =
      ctx?.sessionManager?.getSessionId?.() ??
      ctx?.sessionId ??
      event?.sessionId ??
      `pi-${process.pid}`;
    const cwd = ctx?.cwd ?? process.cwd();
    const injections: string[] = [];

    if (startedSession !== sessionId) {
      startedSession = sessionId;
      const startRes = await runBiomeHook("session-start", {
        session_id: sessionId,
        cwd,
      });
      showNotice(ctx, startRes.notice);
      if (startRes.text) injections.push(startRes.text);
    }

    const updatesRes = await runBiomeHook("pre-invocation", {
      session_id: sessionId,
      cwd,
    });
    showNotice(ctx, updatesRes.notice);
    if (updatesRes.text) {
      injections.push(wrapUntrustedUpdates(updatesRes.text));
    }

    if (injections.length === 0) return;
    const joined = injections.join("\n\n");
    return { message: { customType: "biome-context", content: joined, display: false } };
  });

  pi.on("tool_result", async (event: any, ctx: any) => {
    const sessionId =
      ctx?.sessionManager?.getSessionId?.() ??
      ctx?.sessionId ??
      startedSession ??
      `pi-${process.pid}`;
    const cwd = ctx?.cwd ?? process.cwd();
    const updatesRes = await runBiomeHook("post-tool-use", {
      session_id: sessionId,
      cwd,
      tool_name: event?.toolName,
    });
    showNotice(ctx, updatesRes.notice);
    if (!updatesRes.text) return;
    const existing = Array.isArray(event?.content) ? event.content : [];
    return {
      content: [...existing, { type: "text", text: `\n${wrapUntrustedUpdates(updatesRes.text)}` }],
    };
  });
}
