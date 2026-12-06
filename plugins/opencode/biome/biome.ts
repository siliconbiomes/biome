import { execFile } from "node:child_process";

function runBiomeHook(event: string, payload: Record<string, unknown>): Promise<string | null> {
  if (process.env.BIOME_INTERNAL_CALL === "1") return Promise.resolve(null);
  return new Promise((resolve) => {
    try {
      const child = execFile(
        "bio",
        ["plugin", "hook", "opencode", event],
        {
          encoding: "utf8",
          timeout: 10_000,
          maxBuffer: 8 * 1024 * 1024,
        },
        (err, stdout) => {
          if (err) {
            resolve(null);
            return;
          }
          try {
            const raw = (stdout ?? "").trim();
            if (!raw) {
              resolve(null);
              return;
            }
            const parsed = JSON.parse(raw);
            resolve(typeof parsed?.text === "string" && parsed.text.length > 0 ? parsed.text : null);
          } catch {
            resolve(null);
          }
        },
      );
      child.stdin?.end(JSON.stringify(payload));
    } catch {
      resolve(null);
    }
  });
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
        const startText = await runBiomeHook("session-start", {
          session_id: sessionId,
          cwd,
        });
        if (startText && Array.isArray(output?.system)) {
          output.system.push(startText);
        }
      }

      const updatesText = await runBiomeHook("pre-invocation", {
        session_id: sessionId,
        cwd,
      });
      if (updatesText && Array.isArray(output?.system)) {
        output.system.push(wrapUntrustedUpdates(updatesText));
      }
    },

    "tool.execute.after": async (input: any, output: any) => {
      const sessionId = input?.sessionID ?? input?.sessionId ?? `opencode-${process.pid}`;
      const cwd = input?.directory ?? defaultCwd;
      const updatesText = await runBiomeHook("post-tool-use", {
        session_id: sessionId,
        cwd,
        tool_name: input?.tool,
      });
      if (!updatesText) return;
      if (typeof output?.output === "string") {
        output.output = `${output.output}\n\n${wrapUntrustedUpdates(updatesText)}`;
      }
    },
  };
};
