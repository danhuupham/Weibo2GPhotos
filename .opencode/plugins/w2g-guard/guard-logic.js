import { spawnSync } from "node:child_process";
import { statSync } from "node:fs";
import { join } from "node:path";

// Shell and file-write tools mapped by tool_kind in
// crates/w2g-guard-hook/src/guard_hook/evaluate.rs (lowercased). Read/search tools are
// governed natively by opencode.json permissions to avoid per-read spawns.
export const FORWARDED_TOOLS = new Set([
  "run_command", "shell", "bash", "powershell", "pwsh", "execute",
  "write_file", "edit_file", "write", "edit", "multiedit", "multi_edit", "apply_patch",
  "write_to_file", "replace_file_content", "multi_replace_file_content",
]);

export function normalizeHookCall(first, second) {
  // V2: event { tool, input }. V1: (input { tool }, output { args }).
  if (first && typeof first.tool === "string" && first.input != null) {
    return { tool: first.tool, input: first.input };
  }
  if (second && second.args != null) {
    return { tool: first?.tool ?? "", input: second.args };
  }
  return { tool: first?.tool ?? "", input: {} };
}

function newestGuardExe(cwd) {
  let bestPath = null;
  let bestMtime = -1;
  for (const rel of [
    join("target", "release", "w2g-guard-hook.exe"),
    join("target", "debug", "w2g-guard-hook.exe"),
  ]) {
    const candidate = join(cwd, rel);
    try {
      const st = statSync(candidate);
      if (st.isFile() && st.mtimeMs > bestMtime) {
        bestPath = candidate;
        bestMtime = st.mtimeMs;
      }
    } catch {
      // Binary not built in this profile yet.
    }
  }
  return bestPath;
}

function parseDecision(result) {
  if (result.error || result.status !== 0) {
    return null;
  }
  const lastLine = (result.stdout ?? "").trim().split(/\r?\n/).filter(Boolean).pop();
  if (!lastLine) {
    return null;
  }
  return JSON.parse(lastLine);
}

export function runGuard(cwd, tool, input) {
  const payload = JSON.stringify({ tool_name: tool, tool_input: input });
  const opts = { input: payload, encoding: "utf8", timeout: 10000, cwd, windowsHide: true };

  const exe = newestGuardExe(cwd);
  if (exe) {
    const direct = parseDecision(spawnSync(exe, [], opts));
    if (direct) {
      return direct;
    }
  }

  const shim = join(cwd, ".agents", "hooks", "guard_command.ps1");
  const fallback = spawnSync(
    "pwsh",
    ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", shim],
    opts,
  );
  const parsed = parseDecision(fallback);
  if (!parsed) {
    throw new Error(`guard hook unavailable (fail-closed): ${fallback.error?.message ?? "no decision"}`);
  }
  return parsed;
}

export function makeBeforeHook(cwd) {
  return async (...args) => {
    const { tool, input } = normalizeHookCall(args[0], args[1]);
    const lowered = String(tool).toLowerCase();
    if (!FORWARDED_TOOLS.has(lowered)) {
      return;
    }
    const decision = runGuard(cwd, lowered, input ?? {});
    if (decision.decision === "deny") {
      throw new Error(decision.reason || "Blocked by guard hook.");
    }
    if (decision.decision === "force_ask") {
      // OpenCode has no interactive ask in a before-hook; throwing blocks
      // the tool, so force_ask behaves as a hard block with this reason.
      throw new Error(
        `${decision.reason || "Guard requires confirmation."} Confirm with the user before retrying.`,
      );
    }
  };
}
