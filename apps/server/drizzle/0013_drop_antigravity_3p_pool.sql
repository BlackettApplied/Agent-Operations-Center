-- Antigravity's Claude + GPT pool ("3p") is no longer tracked (see IGNORED_POOLS in
-- src/quota/store.ts); remove what was stored so it leaves the wall and the trend chart.
DELETE FROM "account_quota_minutes" WHERE "provider" = 'antigravity' AND "pool" = '3p';
--> statement-breakpoint
DELETE FROM "machine_accounts" WHERE "provider" = 'antigravity' AND "pool" = '3p';
--> statement-breakpoint
DELETE FROM "account_quotas" WHERE "provider" = 'antigravity' AND "pool" = '3p';
