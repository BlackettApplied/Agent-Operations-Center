import { resolve } from "node:path";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import { DATABASE_URL } from "./index";

const MAX_ATTEMPTS = 15;
const RETRY_DELAY_MS = 1_000;

/**
 * Applies pending Drizzle SQL migrations at server startup.
 * Retries transient connection errors briefly so container startups survive Postgres warm-up.
 */
export async function runStartupMigrations(): Promise<void> {
  const migrationsFolder = resolve(import.meta.dir, "../../drizzle");

  for (let attempt = 1; attempt <= MAX_ATTEMPTS; attempt++) {
    const migrationSql = postgres(DATABASE_URL, {
      max: 1,
      onnotice: () => {},
    });
    try {
      const migrationDb = drizzle(migrationSql);
      await migrate(migrationDb, { migrationsFolder });
      console.log("[aoc-server] Database migrations up to date.");
      return;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      if (attempt < MAX_ATTEMPTS) {
        console.warn(
          `[aoc-server] Migration attempt ${attempt}/${MAX_ATTEMPTS} failed (${message}); retrying in ${RETRY_DELAY_MS}ms...`,
        );
        await Bun.sleep(RETRY_DELAY_MS);
      } else {
        throw err;
      }
    } finally {
      await migrationSql.end({ timeout: 5 }).catch(() => {});
    }
  }
}
