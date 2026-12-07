/**
 * Single switch (`AOC_QUOTA`) controlling weekly-quota collection across the server and every
 * connected observer.
 *
 * `off`, `false`, or `0` (case-insensitive) disables quota collection; anything else or unset
 * keeps it enabled (default).
 */

const DISABLED_VALUES = new Set(["off", "false", "0"]);

export function quotaEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const raw = env.AOC_QUOTA?.trim().toLowerCase();
  return !raw || !DISABLED_VALUES.has(raw);
}
