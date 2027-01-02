/**
 * The words agents receive. The owner approved this wording; keep it short.
 * The observer recognizes these texts (`is_agent_wake` in adapters/context.rs), so that a turn one
 * of them starts is not taken for the owner's own prompt. Change both together.
 */

/** Part of a text, never with half an emoji at an end: the observer can't read that. */
export const cut = (text: string, from: number, to: number) =>
  text.slice(from, to).replace(/^[\uDC00-\uDFFF]|[\uD800-\uDBFF]$/g, "");

const list = (names: string[]) => names.length < 2 ? names.join("")
  : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;

/** `drive` only when the machine has more than one. */
export function diskText(machine: string, freeMb: number, drive: string | null, others: string[]): string {
  const on = drive ? ` on ${drive}` : "";
  const too = others.length === 0 ? ""
    : ` ${list(others.map((t) => `"${t}"`))} ${others.length === 1 ? "is" : "are"} working on this machine too.`;
  return `AOC: ${machine} is down to ${Math.floor(freeMb / 1024)} GB of free disk space${on}. Please clean up what you no longer need, such as old worktrees, scratch folders and review files.${too}`;
}

/** A caution, not an alarm: using nearly all the memory is fine, a script that never stops growing is not. */
export const memoryText = (machine: string, freeMb: number) =>
  `AOC: ${machine} is down to ${Math.round(freeMb)} MB of free memory. That's fine if you expect it, for example during a big build. If not, check whether one of your scripts keeps using more and more.`;

export const checkInText = (minutes: number) =>
  `AOC: it's been ${minutes} minutes since your last turn. Check in on your tasks and make sure they're still making progress.`;

export function agentText(from: { title: string; machine: string; reply: string | null } | null, machine: string, body: string): string {
  const sender = from ? `"${from.title}" on ${from.machine}` : machine;
  const reply = from?.reply ? `\n\nReply with \`aoc message "${from.reply}" "..."\`` : "";
  return `AOC message from ${sender}:\n\n${body}${reply}`;
}
