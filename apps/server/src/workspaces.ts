/**
 * Which workspace a thread belongs to. Its folder's GitHub organization says so for most; the owner
 * can give an organization a friendlier name, or put a folder in a workspace by hand. Folders go by
 * name, so one choice holds on every machine. Agents never set any of this.
 */
import type { Hono } from "hono";
import { and, eq } from "drizzle-orm";
import { db } from "./db";
import { workspaceNames } from "./db/schema";
import type { DbTx } from "./projection/engine";

export type WorkspaceNames = ReadonlyMap<string, string>;
const NAME_MAX = 60;
const KEY_MAX = 200;
const keyOf = (kind: "org" | "folder", key: string) => `${kind}:${key.toLowerCase()}`;

export async function workspaceNamesOf(tx: Pick<DbTx, "select">): Promise<WorkspaceNames> {
  const rows = await tx.select().from(workspaceNames);
  return new Map(rows.map((r) => [keyOf(r.kind, r.key), r.name]));
}

export const workspaceOf = (names: WorkspaceNames, folder: string, org: string | null): string | null =>
  names.get(keyOf("folder", folder)) ?? (org ? names.get(keyOf("org", org)) ?? org : null);

/** The owner's menu on the wall. `name: null` goes back to the automatic workspace. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function registerWorkspaceRoutes(app: Hono<any>, changed: () => void): void {
  app.get("/api/v1/admin/workspaces", async (c) => c.json({ names: await db.select({
    kind: workspaceNames.kind, key: workspaceNames.key, name: workspaceNames.name,
  }).from(workspaceNames) }));

  app.put("/api/v1/admin/workspaces", async (c) => {
    const body: unknown = await c.req.json().catch(() => null);
    const { kind, key: rawKey, name: rawName } = (body && typeof body === "object" ? body : {}) as Record<string, unknown>;
    // A folder's name is kept as it is: it can hold any spacing.
    const key = typeof rawKey === "string" ? rawKey.toLowerCase() : "";
    const name = typeof rawName === "string" ? rawName.replace(/\s+/g, " ").trim() : null;
    if ((kind !== "org" && kind !== "folder") || !key.trim() || key.length > KEY_MAX || name === "" || (name?.length ?? 0) > NAME_MAX
      || (name === null && rawName !== null)) {
      return c.json({ error: "BAD_REQUEST", message: `Give a kind, a key and a name of up to ${NAME_MAX} characters` }, 400);
    }
    if (name === null) {
      await db.delete(workspaceNames).where(and(eq(workspaceNames.kind, kind), eq(workspaceNames.key, key)));
    } else {
      await db.insert(workspaceNames).values({ kind, key, name })
        .onConflictDoUpdate({ target: [workspaceNames.kind, workspaceNames.key], set: { name, updatedAt: new Date() } });
    }
    changed();
    return c.json({ ok: true });
  });
}
