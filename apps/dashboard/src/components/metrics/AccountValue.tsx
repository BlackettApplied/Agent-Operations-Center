/**
 * Account value: what each account's weekly quota bought, priced at public API list rates.
 *
 * One band per account, read left to right: who, this quota week (dollars so far, dollars per 1%
 * of the quota, and what a whole week comes to at that rate), which models the dollars went to,
 * and dollars per 1% for each past week. That last chart is the one that tells a heavy week from
 * a plan that got worse: a heavy week costs more dollars at the same rate; a worse plan (or a
 * deliberate change of plan) moves the rate itself.
 *
 * Pointing at a past week in the chart shows that week in the rest of the band. Under the account's
 * name sits its last 30 days at API prices, the figure to set beside a plan billed monthly; it stays
 * put while the weeks are scrubbed.
 *
 * Grey marks carry amounts; the hues only ever name a model.
 */
import type {
  AccountsUsageResponse,
  AccountUsageModel,
  AccountUsageWindow,
  Provider,
  UsageSpan,
} from "@aoc/protocol";
import { useId, useMemo } from "react";
import { fmtTokens, fmtUsd, fmtUsdCompact, PROVIDER_LABEL } from "../../lib/format";
import { fmtResets } from "../Quota";
import { fmtDay, type TimeDomain, useScrub } from "./charts";

/** Model hues in the palette; a provider's further models share the neutral one. */
const MODEL_HUES = 4;
/** Models listed per week; the rest are summed into one row. */
const MODEL_ROWS = 4;
/** Under this much of the quota used, a rate is only a rough guide (the figure is whole percents). */
const ROUGH_PCT = 10;

type Slots = ReadonlyMap<string, number>;

/**
 * A colour per model by name order, over every week on screen: a model keeps its colour from
 * week to week and from one account to the next, however its share moves.
 */
function modelSlots(windowSets: readonly (readonly AccountUsageWindow[])[]): Slots {
  const names = new Set<string>();
  for (const windows of windowSets) for (const w of windows) for (const m of w.models) names.add(m.model);
  return new Map([...names].sort().map((name, i) => [name, i]));
}

function hueClass(slots: Slots, model: string): string {
  const slot = slots.get(model);
  return slot !== undefined && slot < MODEL_HUES ? `av-m${slot}` : "av-mx";
}

/** A rate, short enough to sit on a column: "$15", "$9.3", "$1.2k". Never "$0" for something. */
function fmtRate(v: number): string {
  if (v >= 1000) return fmtUsdCompact(v);
  if (v >= 10) return `$${Math.round(v)}`;
  if (v >= 0.05) return `$${v.toFixed(1)}`;
  return v > 0 ? "<$0.1" : "$0";
}

const fmtPct = (v: number): string => (v > 0 && v < 1 ? "<1%" : `${Math.round(v)}%`);

/** "Nov 30" on the UTC calendar, for weeks cut at Monday 00:00 UTC (the viewer's own date can be a day off). */
const fmtDayUtc = (epochMs: number): string =>
  new Date(epochMs).toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" });

/**
 * A band is `rated` when its weeks are the account's own quota weeks. Otherwise they are UTC
 * calendar weeks (usage with no account, or an account whose reset time is unknown): those do
 * not line up with a quota week, so they get dollars and tokens but never a rate or a full-week
 * estimate, and their dates are UTC dates.
 */
const dayFmt = (rated: boolean): ((epochMs: number) => string) => (rated ? fmtDay : fmtDayUtc);

function fmtWeek(w: AccountUsageWindow, rated: boolean): string {
  const day = dayFmt(rated);
  return `${day(w.start)} – ${day(w.end)}`;
}

/** A round axis maximum at or above `v`. */
function niceCeil(v: number): number {
  if (!(v > 0)) return 1;
  const pow = 10 ** Math.floor(Math.log10(v));
  const n = v / pow;
  const step = n <= 1 ? 1 : n <= 2 ? 2 : n <= 4 ? 4 : n <= 5 ? 5 : n <= 8 ? 8 : 10;
  return step * pow;
}

const hasUsage = (w: AccountUsageWindow): boolean => w.totals.totalTokens > 0;

/** Usage, none of it with a list price: the week's dollar value is unknown, not zero. */
const isUnpriced = (w: AccountUsageWindow): boolean => hasUsage(w) && !w.models.some((m) => m.usd !== null);

/** Some of the week's tokens have no list price: its dollar figures are lower bounds. */
const isAtLeast = (w: AccountUsageWindow): boolean => w.unpricedTokens > 0 && !isUnpriced(w);

/** A span shorter than 30 days (a minute's slack): counting began inside it. */
const isWholeMonth = (s: UsageSpan): boolean => s.end - s.start >= 30 * 86_400_000 - 60_000;

/** What a monthly figure covers: "last 30 days", or "since Nov 16" when counting began later. */
export function monthWhen(s: UsageSpan): string {
  return isWholeMonth(s) ? "last 30 days" : `since ${fmtDay(s.start)}`;
}

/** Usage, none of it with a list price: the value is unknown, not zero. */
const isUnpricedSpan = (s: UsageSpan): boolean => s.totalTokens > 0 && s.unpricedTokens >= s.totalTokens;

/** A lower bound in dollars: never "≥<$0.01". */
const floorUsd = (v: number): string => (v < 0.01 ? "$0" : fmtUsd(v));

/** A monthly figure, "≥" in front when some tokens have no list price. */
export function monthUsd(s: UsageSpan): string {
  if (isUnpricedSpan(s)) return "–";
  return s.unpricedTokens > 0 ? `≥${floorUsd(s.totalUsd)}` : fmtUsd(s.totalUsd);
}

/** The last 30 days at API prices, under the account's name. */
function MonthFig({ span }: { span: UsageSpan }) {
  const unpriced = isUnpricedSpan(span);
  const atLeast = span.unpricedTokens > 0 && !unpriced;
  const raw = [`${fmtTokens(span.totalTokens)} tokens`];
  if (unpriced) raw.push("no list price for any of it");
  else if (atLeast) raw.push(`excl. ${fmtTokens(span.unpricedTokens)} unpriced tokens`);
  if (!isWholeMonth(span)) raw.push("counting began then");
  return (
    <div className="av-month" title={`${fmtDay(span.start)} – ${fmtDay(span.end)} · ${raw.join(" · ")}`}>
      {unpriced ? (
        <b className="none">–</b>
      ) : (
        <b>
          {atLeast && <i>≥</i>}
          {atLeast ? floorUsd(span.totalUsd) : fmtUsd(span.totalUsd)}
        </b>
      )}
      <span>{`API-equivalent, ${monthWhen(span)}`}</span>
    </div>
  );
}

/** The element id of an account's band, so the wall's account cards can link straight to it. */
export function accountBandId(provider: string, account: string): string {
  return `av-${provider}:${account}`;
}

/** Whether there is anything to show outside the accounts. */
function hasUnattributed(usage: AccountsUsageResponse): boolean {
  return usage.unattributed.windows.some(hasUsage) || usage.unattributed.last30Days.totalTokens > 0;
}

export function hasAccountValue(usage: AccountsUsageResponse): boolean {
  return usage.accounts.length > 0 || hasUnattributed(usage);
}

// --- this week ------------------------------------------------------------------------------

function WeekCell({
  w,
  current,
  rated,
  partial,
}: {
  w: AccountUsageWindow;
  current: boolean;
  /** See `dayFmt`: only a band on quota weeks gets a rate. */
  rated: boolean;
  /** The first week on record: see `Column.partial`. */
  partial: boolean;
}) {
  const label = (
    <div className="av-label">
      {current ? (
        <span>{rated ? "this quota week so far" : "this UTC calendar week so far"}</span>
      ) : (
        <span className="sel">{`week of ${fmtWeek(w, rated)}${rated ? "" : " (UTC)"}`}</span>
      )}
    </div>
  );
  const pct = rated ? w.peakUsedPct : null;
  if (!hasUsage(w) && pct === null) {
    return (
      <div className="av-week">
        {label}
        <p className="av-none">{current ? "No usage recorded yet this week." : "No usage recorded."}</p>
      </div>
    );
  }

  const unpriced = isUnpriced(w);
  const atLeast = isAtLeast(w);
  const rate = rated && !unpriced ? w.usdPerPct : null;
  const floor = atLeast ? <i>≥</i> : null;

  const total = w.totals.totalTokens;
  const raw: string[] = [`${fmtTokens(total)} tokens`];
  if (rated && w.tokensPerPct !== null) raw.push(`${fmtTokens(w.tokensPerPct)} per 1%`);
  if (total > 0) raw.push(`${Math.round((w.totals.cacheRead / total) * 100)}% cache reads`);
  if (unpriced) raw.push("no list price for any of it");
  else if (atLeast) raw.push(`excl. ${fmtTokens(w.unpricedTokens)} unpriced tokens`);

  const rough = current && pct !== null && pct < ROUGH_PCT;
  // A week that used the whole quota is its own full week: nothing to extrapolate.
  const whole = pct !== null && pct >= 99.5;
  return (
    <div className="av-week">
      {label}
      <div className="av-figs">
        <div className="av-fig">
          {unpriced ? (
            <b className="none">–</b>
          ) : (
            <b>
              {floor}
              {fmtUsd(w.totalUsd)}
            </b>
          )}
          <span>
            {unpriced ? "API-equivalent: no list price" : current ? "API-equivalent so far" : "API-equivalent"}
          </span>
        </div>
        {rated && (
          <div className="av-fig">
            {rate !== null ? (
              <b>
                {floor}
                {fmtRate(rate)}
              </b>
            ) : (
              <b className="none">–</b>
            )}
            <span>per 1% of quota</span>
          </div>
        )}
      </div>
      {rated && (
        <>
          <div
            className={`av-meter${pct === null ? " none" : ""}`}
            role="img"
            aria-label={
              pct === null ? "No quota figure for this week" : `${fmtPct(pct)} of the weekly quota used`
            }
          >
            {pct !== null && pct > 0 && <i style={{ width: `${Math.min(100, pct)}%` }} />}
          </div>
          <div className="av-cap">
            {pct === null ? (
              <span>{`no quota figure ${current ? "this" : "that"} week, so no rate`}</span>
            ) : (
              <span>
                <b>{fmtPct(pct)}</b> of quota used
              </span>
            )}
            {rate !== null ? (
              whole ? (
                <span>
                  {`full week ${atLeast ? "≥ " : ""}`}
                  <b>{fmtUsdCompact(rate * 100)}</b>
                </span>
              ) : (
                <span
                  title={`An estimate: ${fmtRate(rate)} per 1%, times 100. It assumes the rest of the week costs quota at the same rate.`}
                >
                  {`full week ${atLeast ? "≥" : "≈"} `}
                  <b>{fmtUsdCompact(rate * 100)}</b>{" "}
                  <i>{rough ? `est., rough at ${fmtPct(pct ?? 0)}` : "est."}</i>
                </span>
              )
            ) : unpriced ? (
              pct !== null && <span>no list price, so no rate</span>
            ) : (
              pct !== null && <span>too little used to rate</span>
            )}
          </div>
        </>
      )}
      {partial && (
        <p className="av-caveat">
          First week on record. If counting began partway through it, this rate reads low.
        </p>
      )}
      <p className="av-raw">{raw.join(" · ")}</p>
    </div>
  );
}

// --- model mix ------------------------------------------------------------------------------

interface MixRow {
  key: string;
  name: string;
  hue: string;
  tokens: number;
  usd: number | null;
}

function mixRows(models: readonly AccountUsageModel[], slots: Slots): MixRow[] {
  const rows: MixRow[] = models.slice(0, MODEL_ROWS).map((m) => ({
    key: m.model,
    name: m.model,
    hue: hueClass(slots, m.model),
    tokens: m.totalTokens,
    usd: m.usd,
  }));
  const rest = models.slice(MODEL_ROWS);
  if (rest.length > 0) {
    const priced = rest.filter((m) => m.usd !== null);
    rows.push({
      key: "\0rest",
      name: `${rest.length} more`,
      hue: "av-mx",
      tokens: rest.reduce((sum, m) => sum + m.totalTokens, 0),
      usd: priced.length > 0 ? priced.reduce((sum, m) => sum + (m.usd ?? 0), 0) : null,
    });
  }
  return rows;
}

function MixCell({ w, slots }: { w: AccountUsageWindow; slots: Slots }) {
  const rows = mixRows(w.models, slots);
  const share = (r: MixRow): number | null =>
    r.usd !== null && w.totalUsd > 0 ? (r.usd / w.totalUsd) * 100 : null;
  const inBar = rows.filter((r) => (r.usd ?? 0) > 0);
  return (
    <div className="av-mix">
      <span className="av-h">model mix</span>
      <span className="av-h num">tokens</span>
      <span className="av-h num">API $</span>
      <span className="av-h num">share</span>
      {rows.length === 0 ? (
        <p className="av-none">–</p>
      ) : (
        <>
          {inBar.length > 0 && (
            <div
              className="av-bar"
              role="img"
              aria-label={`Share of API-equivalent dollars: ${inBar
                .map((r) => `${r.name} ${fmtPct(share(r) ?? 0)}`)
                .join(", ")}`}
            >
              {inBar.map((r) => (
                <i
                  key={r.key}
                  className={r.hue}
                  style={{ flexGrow: r.usd ?? 0 }}
                  title={`${r.name} · ${fmtUsd(r.usd ?? 0)} (${fmtPct(share(r) ?? 0)}) · ${fmtTokens(r.tokens)} tokens`}
                />
              ))}
            </div>
          )}
          {rows.map((r) => {
            const s = share(r);
            return (
              <div key={r.key} className="av-row">
                <span className="av-model" title={r.name}>
                  <i className={`av-sw ${r.hue}`} aria-hidden="true" />
                  <span>{r.name}</span>
                </span>
                <span className="num tok">{fmtTokens(r.tokens)}</span>
                {r.usd !== null ? (
                  <span className="num usd">{fmtUsd(r.usd)}</span>
                ) : (
                  <span className="num quiet" title="No list price on record for this model">
                    no price
                  </span>
                )}
                <span className="num quiet">{s !== null ? fmtPct(s) : "–"}</span>
              </div>
            );
          })}
        </>
      )}
    </div>
  );
}

// --- history --------------------------------------------------------------------------------

type ColumnState = "value" | "norate" | "empty";

interface Column {
  w: AccountUsageWindow;
  state: ColumnState;
  value: number | null;
  /**
   * The first week with any usage, when the weeks before it are empty: counting most likely
   * began partway through it, while the quota figure covers the whole week, so its rate reads
   * low. Drawn hollow, so it is not taken for a step in the trend.
   */
  partial: boolean;
  /** Some of the week's tokens have no list price: `value` is a lower bound. */
  atLeast: boolean;
}

function buildColumns(windows: readonly AccountUsageWindow[], rated: boolean): Column[] {
  const firstUsed = windows.findIndex(hasUsage);
  return windows.map((w, i) => {
    // Nothing priced that week: the value is unknown, so it gets a stub and not a zero.
    const value = isUnpriced(w) ? null : rated ? w.usdPerPct : hasUsage(w) ? w.totalUsd : null;
    const state: ColumnState =
      value !== null ? "value" : hasUsage(w) || (rated && w.peakUsedPct !== null) ? "norate" : "empty";
    // Never this week: live counting covers it from its start.
    const partial = rated && value !== null && i === firstUsed && i > 0 && i < windows.length - 1;
    return { w, state, value, partial, atLeast: value !== null && isAtLeast(w) };
  });
}

/** The figure on a column, and in its spoken and hover text. */
function columnValue(c: Column, rated: boolean, compact: boolean): string {
  const v = c.value ?? 0;
  const text = rated ? fmtRate(v) : compact ? fmtUsdCompact(v) : fmtUsd(v);
  return c.atLeast ? `≥${text}` : text;
}

function columnTitle(c: Column, rated: boolean): string {
  const week = `${fmtWeek(c.w, rated)}${rated ? "" : " (UTC)"}`;
  if (c.state === "empty") return `${week} · no usage recorded`;
  if (isUnpriced(c.w)) return `${week} · ${fmtTokens(c.w.totals.totalTokens)} tokens with no list price, so no value`;
  const excl = c.atLeast ? ` · at least: excludes ${fmtTokens(c.w.unpricedTokens)} unpriced tokens` : "";
  if (!rated) return `${week} · ${columnValue(c, false, false)} API-equivalent${excl}`;
  if (c.value === null) {
    const why = c.w.peakUsedPct === null ? "no quota figure" : "under 1% of quota used";
    return `${week} · ${fmtUsd(c.w.totalUsd)} API-equivalent · ${why}, so no rate`;
  }
  const rate = `${week} · ${columnValue(c, true, false)} per 1% · ${fmtUsd(c.w.totalUsd)} for ${fmtPct(c.w.peakUsedPct ?? 0)} of quota${excl}`;
  return c.partial ? `${rate} · first week on record: the rate reads low if counting began partway through` : rate;
}

function HistoryCell({
  columns,
  rated,
  selected,
  hovering,
  bind,
  trackRef,
}: {
  columns: readonly Column[];
  rated: boolean;
  selected: number;
  hovering: boolean;
  bind: ReturnType<typeof useScrub>["bind"];
  trackRef: ReturnType<typeof useScrub>["trackRef"];
}) {
  const last = columns.length - 1;
  const top = columns.reduce((max, c) => Math.max(max, c.value ?? 0), 0);
  // Headroom above the tallest column, for the figure that sits on it.
  const yMax = niceCeil(top * 1.2);
  const first = columns.findIndex((c) => c.state !== "empty");
  const before = first === -1 ? columns.length : first;
  const what = rated ? "$ per 1% of quota" : "API-equivalent $";
  const density = columns.length > 16 ? " denser" : columns.length > 8 ? " dense" : "";
  const day = dayFmt(rated);
  const hintId = useId();

  return (
    <div
      className={`av-hist${density}`}
      role="group"
      aria-label={`${what}, by week. ${columns
        .filter((c) => c.value !== null)
        .map((c) => `${day(c.w.start)}: ${columnValue(c, rated, false)}`)
        .join(", ")}`}
      aria-describedby={hintId}
      {...bind}
    >
      <span id={hintId} className="av-sr">
        Left and right arrow keys step through the weeks and show each one in this row. Escape returns
        to this week.
      </span>
      {/* The week the keys (or the pointer) picked, spoken as it changes. */}
      <span className="av-sr" role="status" aria-live="polite">
        {hovering ? columnTitle(columns[selected], rated) : ""}
      </span>
      <div className="av-label">
        <span>{`${what}, by week${rated ? "" : " (UTC)"}`}</span>
      </div>
      <div className="av-chart">
        <div className="av-scale" aria-hidden="true">
          <span style={{ bottom: "0%" }}>0</span>
          <span style={{ bottom: "50%" }}>{fmtRate(yMax / 2)}</span>
          <span style={{ bottom: "100%" }}>{fmtRate(yMax)}</span>
        </div>
        <div className="av-plot" ref={trackRef}>
          {before > 0 && (
            <span className="av-before" style={{ width: `${(before / columns.length) * 100}%` }}>
              {first === -1 ? (
                <em>no history yet</em>
              ) : (
                before >= 2 && (
                  <em>
                    {before >= 3
                      ? `no history before ${day(columns[first].w.start).replace(" ", "\u00a0")}`
                      : "no history"}
                  </em>
                )
              )}
            </span>
          )}
          {columns.map((c, i) => {
            const h = c.value !== null ? Math.max(1.5, (c.value / yMax) * 100) : 0;
            return (
              <span
                key={c.w.start}
                className={`av-col ${c.state}${c.partial ? " partial" : ""}${i === last ? " now" : ""}${hovering && i === selected ? " sel" : ""}`}
                title={columnTitle(c, rated)}
              >
                {c.value !== null && (
                  <>
                    <b style={{ bottom: `${h}%` }}>{columnValue(c, rated, true)}</b>
                    <i style={{ height: `${h}%` }} />
                  </>
                )}
                {c.state === "norate" && <i className="stub" />}
              </span>
            );
          })}
        </div>
        <div className="av-axis" aria-hidden="true">
          {columns.map((c, i) => {
            const back = last - i;
            const cls = [
              i === last ? "now" : "",
              hovering && i === selected ? "sel" : "",
              back % 2 !== 0 ? "m2" : "",
              back % 4 !== 0 ? "m4" : "",
            ]
              .filter(Boolean)
              .join(" ");
            return (
              <span key={c.w.start} className={cls || undefined}>
                {i === last ? "now" : day(c.w.start)}
              </span>
            );
          })}
        </div>
      </div>
    </div>
  );
}

// --- a band ---------------------------------------------------------------------------------

function Band({
  name,
  tag,
  provider,
  when,
  windows,
  slots,
  rated,
  id,
  month,
}: {
  /** Anchor for a link to this account (an account card on the wall). */
  id?: string;
  month: UsageSpan;
  name: string;
  tag: string;
  provider?: Provider;
  /** How this band's weeks are cut. */
  when: string | null;
  windows: readonly AccountUsageWindow[];
  slots: Slots;
  rated: boolean;
}) {
  const last = windows.length - 1;
  const domain = useMemo<TimeDomain>(
    () => ({
      from: windows[0].start,
      to: windows[windows.length - 1].end,
      stepMs: windows[0].end - windows[0].start,
    }),
    [windows],
  );
  const times = useMemo(() => windows.map((w) => w.start), [windows]);
  const scrub = useScrub(domain, times);
  const hovering = scrub.hover !== null && scrub.hover.index >= 0;
  const selected = scrub.hover !== null && scrub.hover.index >= 0 ? scrub.hover.index : last;
  const shown = windows[selected];

  const columns = useMemo(() => buildColumns(windows, rated), [windows, rated]);

  return (
    <div className="av-band" id={id}>
      <div className="av-id">
        <span className="av-name" title={name}>
          {name}
        </span>
        <span className="av-tag" data-provider={provider}>{tag}</span>
        {when && <span className="av-when">{when}</span>}
        <MonthFig span={month} />
      </div>
      <WeekCell w={shown} current={selected === last} rated={rated} partial={columns[selected].partial} />
      <MixCell w={shown} slots={slots} />
      <HistoryCell
        columns={columns}
        rated={rated}
        selected={selected}
        hovering={hovering}
        bind={scrub.bind}
        trackRef={scrub.trackRef}
      />
    </div>
  );
}

// --- the section ----------------------------------------------------------------------------

export function AccountValue({
  usage,
  now,
  order,
}: {
  usage: AccountsUsageResponse;
  now: number;
  /** Accounts as the weekly quota chart above lists them, so the two sections read in step. */
  order?: readonly { provider: string; account: string }[];
}) {
  const accounts = useMemo(() => {
    const listed = usage.accounts.filter((a) => a.windows.length > 0);
    if (!order || order.length === 0) return listed;
    const rank = (a: { provider: string; account: string }): number => {
      const at = order.findIndex((o) => o.provider === a.provider && o.account === a.account);
      return at === -1 ? order.length : at;
    };
    // A stable sort: accounts the chart does not list keep the server's order, after the rest.
    return [...listed].sort((a, b) => rank(a) - rank(b));
  }, [usage, order]);

  const slots = useMemo(() => {
    const byProvider = new Map<Provider, Slots>();
    for (const provider of new Set(usage.accounts.map((a) => a.provider))) {
      byProvider.set(
        provider,
        modelSlots(usage.accounts.filter((a) => a.provider === provider).map((a) => a.windows)),
      );
    }
    // Usage with no account keeps each model's colour from its provider's accounts.
    const loose = new Map<string, number>();
    for (const map of byProvider.values()) for (const [name, slot] of map) loose.set(name, slot);
    return { byProvider, loose };
  }, [usage]);

  // The key to the dashed columns is only worth its line when one is on screen.
  const dashed = [
    ...usage.accounts.map((a) => buildColumns(a.windows, a.windowAlignedTo === "quota")),
    buildColumns(usage.unattributed.windows, false),
  ].some((columns) => columns.some((c) => c.state === "norate" || c.partial));

  const prices =
    usage.pricesFetchedAt !== null ? `, as of ${fmtDay(usage.pricesFetchedAt)}` : " (none loaded yet)";

  return (
    <div className="av">
      {accounts.map((a) => {
        const current = a.windows[a.windows.length - 1];
        const plan = a.plan ? ` · ${a.plan}` : "";
        // No reset time on record: the server cut this account's usage into UTC calendar weeks.
        const rated = a.windowAlignedTo === "quota";
        return (
          <Band
            key={`${a.provider}:${a.account}`}
            id={accountBandId(a.provider, a.account)}
            name={a.label ?? a.account}
            provider={a.provider}
            tag={`${PROVIDER_LABEL[a.provider] ?? a.provider}${plan}`}
            when={
              rated
                ? `${fmtWeek(current, true)} · ${fmtResets(current.end, now) ?? ""}`
                : `${fmtWeek(current, false)} · UTC calendar weeks: no quota week known, so no rate`
            }
            windows={a.windows}
            slots={slots.byProvider.get(a.provider) ?? slots.loose}
            rated={rated}
            month={a.last30Days}
          />
        );
      })}
      {hasUnattributed(usage) && (
        <Band
          name="No account on record"
          tag="no quota to rate by"
          when={`${fmtWeek(usage.unattributed.windows[usage.unattributed.windows.length - 1], false)} · UTC calendar weeks`}
          windows={usage.unattributed.windows}
          slots={slots.loose}
          rated={false}
          month={usage.unattributed.last30Days}
        />
      )}
      <div className="av-notes">
        <p>
          {`API-equivalent is what the same tokens cost at public API list prices${prices}. It is a yardstick for what a plan delivers, not a bill.`}
        </p>
        <p>
          Only the fleet's machines are counted. Chats on claude.ai, the phone apps and Codex cloud tasks
          spend quota too, so heavy use outside the fleet makes an account look like worse value.
        </p>
        {dashed && (
          <p>
            Dashed columns: a stub had usage that could not be valued (no quota reading, or no list price);
            a tall one is the first week on record, and reads low if counting began partway through.
          </p>
        )}
      </div>
    </div>
  );
}
