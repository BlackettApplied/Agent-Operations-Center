import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "./schema";

export const DATABASE_URL =
  process.env.DATABASE_URL ?? "postgres://aoc:aoc@127.0.0.1:5434/aoc";

export const sql = postgres(DATABASE_URL, { max: 10 });
export const db = drizzle(sql, { schema });
