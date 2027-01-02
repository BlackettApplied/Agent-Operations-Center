import type { Provider, QuotaProvider } from "@aoc/protocol";

export const SESSION_PROVIDERS: readonly Provider[] = ["claude_code", "codex", "grok"];
export const VALID_PROVIDERS = new Set<string>(SESSION_PROVIDERS);

export const PROVIDER_LABEL: Record<QuotaProvider, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  grok: "Grok",
  antigravity: "Antigravity",
};

export const SHORT_LABEL = { ...PROVIDER_LABEL, claude_code: "Claude" };
