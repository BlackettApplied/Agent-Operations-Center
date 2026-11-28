import { readFileSync } from "node:fs";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "./schema";

function readSecretFile(path: string | undefined): string | null {
  if (!path) return null;
  return readFileSync(path, "utf8").replace(/[\r\n]+$/, "");
}

function resolveDatabaseUrl(): string {
  if (process.env.DATABASE_URL) {
    return process.env.DATABASE_URL;
  }

  const urlFromFile = readSecretFile(process.env.DATABASE_URL_FILE);
  if (urlFromFile) {
    return urlFromFile;
  }

  const passwordFile =
    process.env.AOC_DB_PASSWORD_FILE ?? process.env.POSTGRES_PASSWORD_FILE;
  if (passwordFile || process.env.PGHOST || process.env.POSTGRES_HOST) {
    const user = process.env.PGUSER ?? process.env.POSTGRES_USER ?? "aoc";
    const password =
      readSecretFile(passwordFile) ??
      process.env.PGPASSWORD ??
      process.env.POSTGRES_PASSWORD ??
      "aoc";
    const host = process.env.PGHOST ?? process.env.POSTGRES_HOST ?? "127.0.0.1";
    const port = process.env.PGPORT ?? process.env.POSTGRES_PORT ?? "5432";
    const database = process.env.PGDATABASE ?? process.env.POSTGRES_DB ?? "aoc";
    return `postgres://${encodeURIComponent(user)}:${encodeURIComponent(password)}@${host}:${port}/${encodeURIComponent(database)}`;
  }

  return "postgres://aoc:aoc@127.0.0.1:5434/aoc";
}

export const DATABASE_URL = resolveDatabaseUrl();

export const sql = postgres(DATABASE_URL, { max: 10 });
export const db = drizzle(sql, { schema });
