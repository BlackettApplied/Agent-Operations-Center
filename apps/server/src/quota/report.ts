/** Prints the moves the planner asked for and what it would do now. Changes nothing. */
import { desc, isNotNull } from "drizzle-orm";
import { db, sql } from "../db";
import { machines, quotaDecisions } from "../db/schema";
import { quotaEnabled } from "./config";
import { makePlan } from "./planning";
import { PROVIDERS } from "./ranking";

const hours = (n = 0) => Number.isFinite(n) ? `${n.toFixed(1)} h` : "until its reset";
const short = (account: string | null) => account?.slice(0, 6) ?? "-";

try {
  if (!quotaEnabled()) {
    console.log("Quota is off.");
  } else {
    const rows = await db.select({ id: machines.id, alias: machines.alias }).from(machines);
    const name = (id: string | null) => rows.find((m) => m.id === id)?.alias ?? "-";
    const d = quotaDecisions;
    const moves = await db.select({
      at: d.changedAt, provider: d.provider, machine: d.machineId, from: d.fromAccount, to: d.toAccount, reason: d.reason, outcome: d.outcome,
    }).from(d).where(isNotNull(d.machineId)).orderBy(desc(d.changedAt)).limit(50);
    console.log("Latest moves");
    for (const m of moves.reverse()) {
      console.log(`  ${m.at.toISOString()} ${m.provider} ${name(m.machine)} ${short(m.from)} -> ${short(m.to)} (${m.reason}, ${m.outcome ?? "on its way"})`);
    }
    for (const provider of PROVIDERS) {
      const plan = await makePlan(db, provider, new Date());
      console.log(`\n${provider}`);
      for (const r of plan.ranking) {
        const limits = r.limits.map((l) => `${l.kind} ${l.used_pct}%`).join(", ");
        const reset = Number.isFinite(r.resetsAt) ? new Date(r.resetsAt).toISOString() : "after first use";
        const state = r.out ? `out (${r.out})` : `lasts ${hours(plan.lasts.get(r.account))}`;
        const on = [...plan.order].filter(([, order]) => order[0] === r.account).map(([id]) => name(id));
        console.log(`  ${short(r.account)} ${limits}, resets ${reset}, 1% = $${plan.sizes.get(r.account)?.toFixed(2)}, ` +
          `leave at ${plan.leaveAt(r.account, "week").toFixed(1)}%, ${state}: ${on.join(", ") || "nobody"}`);
      }
      for (const [id, order] of plan.order) {
        console.log(`  ${name(id)} $${plan.rates.get(id)?.toFixed(1)}/h: ${order.map(short).join(" > ")}`);
      }
      for (const m of plan.moves) {
        console.log(`  would move ${name(m.machine)} ${short(m.from)} -> ${short(m.to)} (${m.reason})`);
      }
    }
  }
} finally {
  await sql.end();
}
