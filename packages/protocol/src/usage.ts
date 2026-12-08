/**
 * Per-account token usage and API-equivalent value per weekly quota window.
 *
 * GET /api/v1/usage/accounts?weeks=N (default 8, max 26) -> AccountsUsageResponse
 *
 * Protected by the owner session (same auth as the wall and metrics routes). Covers Claude Code
 * and Codex only (Antigravity is out of scope).
 */

import type { Provider } from "../generated/index";

/** Token totals across all channels. `reasoning` is already inside `output` and never added to `totalTokens`. */
export interface TokenChannelTotals {
  uncachedInput: number;
  cacheRead: number;
  cacheWrite5m: number;
  cacheWrite1h: number;
  output: number;
  /** Informational subset of `output` (already included in `output`). */
  reasoning: number;
  /** `uncachedInput + cacheRead + cacheWrite5m + cacheWrite1h + output`. */
  totalTokens: number;
  requests: number;
}

export interface AccountUsageModel extends TokenChannelTotals {
  model: string;
  /** API-equivalent USD (fast multiplier applied to `fast` buckets), or null when the model is unpriced. */
  usd: number | null;
}

/** One 7-day window `[start, end)`, either aligned to the account's quota week or UTC calendar week. */
export interface AccountUsageWindow {
  /** Inclusive window start, epoch ms. */
  start: number;
  /** Exclusive window end, epoch ms. */
  end: number;
  totals: TokenChannelTotals;
  /** Per-model breakdown for this window (ordered by USD desc, then totalTokens desc). */
  models: AccountUsageModel[];
  /** Sum of API-equivalent USD across priced models in this window. */
  totalUsd: number;
  /** Total tokens belonging to models without a price in `model_prices`. */
  unpricedTokens: number;
  /** Peak weekly quota share used in this window from `account_quota_minutes` (0-100), or null when unknown. */
  peakUsedPct: number | null;
  /** `totalUsd / peakUsedPct`, or null when `peakUsedPct` is null or < 1. */
  usdPerPct: number | null;
  /** `totals.totalTokens / peakUsedPct`, or null when `peakUsedPct` is null or < 1. */
  tokensPerPct: number | null;
}

/**
 * API-equivalent value over the trailing 30 days `[start, end)`: a monthly figure to set beside a
 * subscription billed monthly. Counted from the same minute buckets as the weeks.
 */
export interface UsageSpan {
  /** Inclusive start, epoch ms: 30 days before `end`, or later when the fleet's token counting began later. */
  start: number;
  /** Exclusive end, epoch ms (the response's `generatedAt`). */
  end: number;
  totalTokens: number;
  /** Sum of API-equivalent USD across priced models. */
  totalUsd: number;
  /** Tokens of models without a price: when above zero, `totalUsd` is a lower bound. */
  unpricedTokens: number;
}

export interface AccountUsage {
  provider: Provider;
  /** Stable, opaque account key (matches `account_quotas.account`). */
  account: string;
  /** Account email/label from `account_quotas`, when known. */
  label: string | null;
  /** Plan name from `account_quotas`, when known. */
  plan: string | null;
  /** Whether weekly windows follow the account's quota reset time or UTC Monday calendar weeks. */
  windowAlignedTo: "quota" | "utc_week";
  /** Latest known quota reset time (epoch ms), when known. */
  resetsAt: number | null;
  /** Ordered chronologically, oldest window first (current window last). */
  windows: AccountUsageWindow[];
  /** The last 30 days, whatever the quota weeks. */
  last30Days: UsageSpan;
}

export interface UnattributedUsage {
  /** Ordered chronologically, oldest UTC calendar week first (current week last). */
  windows: AccountUsageWindow[];
  last30Days: UsageSpan;
}

export interface AccountsUsageResponse {
  weeks: number;
  /** Server time when this response was computed, epoch ms. */
  generatedAt: number;
  /** Most recent `fetched_at` in `model_prices` (epoch ms), or null if no prices are stored yet. */
  pricesFetchedAt: number | null;
  accounts: AccountUsage[];
  unattributed: UnattributedUsage;
  /** The whole fleet's last 30 days: every account plus usage with no account. */
  last30Days: UsageSpan;
}
