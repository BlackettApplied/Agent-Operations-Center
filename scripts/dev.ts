// Runs Hono API server (--watch) and Vite dashboard (HMR) together in dev.
// Forwards signals so Ctrl+C shuts both processes down cleanly.

const procs = [
  Bun.spawn(["bun", "run", "--cwd", "apps/server", "dev"], {
    stdout: "inherit",
    stderr: "inherit",
    stdin: "inherit",
  }),
  Bun.spawn(["bun", "run", "--cwd", "apps/dashboard", "dev"], {
    stdout: "inherit",
    stderr: "inherit",
    stdin: "inherit",
  }),
];

let shuttingDown = false;

function shutdown(signal: NodeJS.Signals) {
  if (shuttingDown) return;
  shuttingDown = true;
  for (const proc of procs) {
    try {
      proc.kill(signal);
    } catch {
      // Process may have already exited
    }
  }
}

process.on("SIGINT", () => shutdown("SIGINT"));
process.on("SIGTERM", () => shutdown("SIGTERM"));

const exitCodes = await Promise.all(
  procs.map(async (proc) => {
    const code = await proc.exited;
    shutdown("SIGTERM");
    return code;
  }),
);

process.exit(exitCodes.find((c) => c !== 0) ?? 0);
