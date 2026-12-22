import { and, desc, eq, gte, sql } from "drizzle-orm";
import { db } from "../db";
import { quotaDecisions, quotaSamples } from "../db/schema";
import type { DbTx } from "../projection/engine";
import { quotaEnabled } from "./config";
import { MINUTE, PROVIDERS, rankAccounts, type Provider } from "./ranking";

type Decision = typeof quotaDecisions.$inferInsert;

export function decisionLine(d: Omit<Decision, "figures">): string {
  return `[quota simulation] ${d.changedAt.toISOString()} ${d.provider} ${d.fromAccount?.slice(0, 6) ?? "-"} -> ${d.toAccount.slice(0, 6)} (${d.reason})`;
}

export async function currentRanking(ex: Pick<DbTx, "select">, provider: Provider, now: Date) {
  const d = quotaDecisions;
  const recent = await ex.select({ from: d.fromAccount, to: d.toAccount, at: d.changedAt })
    .from(d).where(eq(d.provider, provider)).orderBy(desc(d.changedAt)).limit(2);
  const last = recent[0];
  const follower = last ? {
    account: last.to, since: last.at.getTime(),
    switches: recent.filter((r) => r.from !== null).map((r) => r.at.getTime()),
  } : null;
  const samples = await ex.select().from(quotaSamples).where(and(
    eq(quotaSamples.provider, provider), gte(quotaSamples.observedAt, new Date(now.getTime() - 60 * MINUTE)),
  ));
  const result = rankAccounts(provider, now.getTime(),
    samples.map((s) => ({ ...s, observedAt: s.observedAt.getTime() })), follower);
  return { from: last?.to ?? null, ...result };
}

export async function simulate(tx: DbTx, provider: Provider, now: Date): Promise<Decision | null> {
  if (!quotaEnabled()) return null;
  // Serialize the read and append even if server processes overlap during restart.
  await tx.execute(sql`SELECT pg_advisory_xact_lock(hashtext(${"quota:" + provider}))`);
  const { from, choice, reason, ranking } = await currentRanking(tx, provider, now);
  if (!choice || choice === from) return null;
  const decision = { provider, changedAt: now, fromAccount: from, toAccount: choice, reason, figures: ranking };
  await tx.insert(quotaDecisions).values(decision);
  return decision;
}

export function startQuotaSimulation() {
  if (!quotaEnabled()) return;
  async function tick() {
    for (const provider of PROVIDERS) {
      try {
        const change = await db.transaction((tx) => simulate(tx, provider, new Date()));
        if (change) console.log(decisionLine(change));
      } catch {
        console.error(`[quota simulation] ${provider} evaluation failed`);
      }
    }
    setTimeout(tick, MINUTE);
  }
  void tick();
}
