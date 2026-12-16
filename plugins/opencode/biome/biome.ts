import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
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

async function showNotice(pluginCtx: any, notice: BiomeNotice | null) {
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
  const defaultCwd = pluginCtx?.directory ?? process.cwd();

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
