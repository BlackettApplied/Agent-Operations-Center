import { getTableColumns } from "drizzle-orm";
import { db, sql } from "../db";
import { quotaDecisions } from "../db/schema";
import { quotaEnabled } from "./config";
import { PROVIDERS } from "./ranking";
import { currentRanking, decisionLine } from "./simulation";

try {
  if (!quotaEnabled()) {
    console.log("Quota simulation is off.");
  } else {
    const { figures, ...summary } = getTableColumns(quotaDecisions);
    const decisions = await db.select(summary).from(quotaDecisions).orderBy(quotaDecisions.changedAt);
    console.log("Recorded decisions");
    for (const d of decisions) console.log(decisionLine(d));
    const now = new Date();
    for (const provider of PROVIDERS) {
      const { choice, reason, ranking } = await currentRanking(db, provider, now);
      console.log(`\n${provider} at ${now.toISOString()} — ${choice?.slice(0, 6) ?? "-"} (${reason})`);
      for (const r of ranking) {
        const limits = r.limits.map((l) => `${l.kind} ${l.used_pct}%`).join(", ");
        const blocked = r.blockedModels.length ? ` excluding ${r.blockedModels.join(", ")}` : "";
        const extra = r.extraUsage ? ` extra usage ${r.extraUsage.enabled ? "on" : "off"}` : "";
        console.log(`  ${r.account.slice(0, 6)} ${r.role} week resets ${Number.isFinite(r.resetsAt) ? new Date(r.resetsAt).toISOString() : "after first use"}  ${limits}  ${r.out ?? "room"}${blocked}${extra}`);
      }
    }
  }
} finally {
  await sql.end();
}
