import { useLayoutEffect, useRef, type RefObject } from "react";

const SAID_SELECTOR = ".row:is(.wk, .ym) > .ev > .said";

function fitQuote(
  said: HTMLElement,
  quote: HTMLElement,
  normalWidth: number,
  maxWidth: number,
  twoLines: number,
): number {
  const setWidth = (width: number) => {
    said.style.setProperty("--said-max-width", `${width}px`);
  };
  const fits = (width: number) => {
    setWidth(width);
    return quote.getBoundingClientRect().height <= twoLines + 0.1;
  };

  // Measure the full height with the quote and inline age in their usual flex layout.
  quote.style.webkitLineClamp = "none";
  let width = normalWidth;
  if (!fits(normalWidth) && maxWidth > normalWidth) {
    width = maxWidth;
    if (fits(maxWidth)) {
      let tooSmall = normalWidth;
      while (width - tooSmall > 2) {
        const mid = (tooSmall + width) / 2;
        if (fits(mid)) width = mid;
        else tooSmall = mid;
      }
    }
  }
  setWidth(width);
  quote.style.removeProperty("-webkit-line-clamp");
  return width;
}

function fitMessages(board: HTMLElement, measured: WeakMap<HTMLElement, string>) {
  const messages = board.querySelectorAll<HTMLElement>(SAID_SELECTOR);
  if (!matchMedia("(min-width: 601px)").matches) {
    for (const said of messages) {
      said.style.removeProperty("--said-max-width");
      said.parentElement?.style.removeProperty("--said-act-space");
      measured.delete(said);
    }
    return;
  }

  const columnGap = parseFloat(getComputedStyle(board).columnGap);
  const actionGap = 1.2 * parseFloat(getComputedStyle(document.documentElement).fontSize);
  const changes = [];
  // Read every row's geometry before changing any of the widths.
  for (const said of messages) {
    const evidence = said.parentElement!;
    const row = evidence.parentElement!;
    const quote = said.querySelector("q");
    const where = row.querySelector(":scope > .where");
    const buttons = row.querySelector(":scope > .btns");
    if (!quote || !where || !buttons) continue;

    const left = said.getBoundingClientRect().left;
    const buttonsRight = buttons.getBoundingClientRect().right;
    const action = row.querySelector(":scope > .act")?.getBoundingClientRect();
    const maxRight = action?.width ? Math.min(buttonsRight, action.left - actionGap) : buttonsRight;
    const normalRight = where.getBoundingClientRect().left - columnGap;
    const maxWidth = Math.max(0, maxRight - left);
    const normalWidth = Math.max(0, Math.min(normalRight, maxRight) - left);
    const actionSpace = buttonsRight - maxRight;
    const twoLines = 2 * parseFloat(getComputedStyle(quote).lineHeight);
    const key = JSON.stringify([
      normalWidth,
      maxWidth,
      actionSpace,
      twoLines,
      quote.textContent,
      quote.nextElementSibling?.textContent,
    ]);
    if (measured.get(said) === key) continue;

    measured.set(said, key);
    changes.push({ evidence, said, quote, left, buttonsRight, normalWidth, maxWidth, actionSpace, twoLines });
  }

  for (const c of changes) {
    // Measure with the whole reachable width, then end the line where the message ends (never
    // short of the normal edge): the extra room is the message's alone, so the evidence after
    // it stays out of the machine column.
    c.evidence.style.setProperty("--said-act-space", `${c.actionSpace}px`);
    const width = fitQuote(c.said, c.quote, c.normalWidth, c.maxWidth, c.twoLines);
    const end = c.left + Math.max(c.normalWidth, width);
    c.evidence.style.setProperty("--said-act-space", `${Math.max(0, c.buttonsRight - end)}px`);
  }
}

export function useSaidFit(boardRef: RefObject<HTMLElement | null>) {
  const measured = useRef(new WeakMap<HTMLElement, string>());

  useLayoutEffect(() => {
    if (boardRef.current) fitMessages(boardRef.current, measured.current);
  });

  useLayoutEffect(() => {
    const board = boardRef.current;
    if (!board) return;

    let active = true;
    const fit = () => fitMessages(board, measured.current);
    const observer = new ResizeObserver(fit);
    observer.observe(board);
    void document.fonts.ready.then(() => {
      if (!active) return;
      measured.current = new WeakMap();
      fit();
    });
    return () => {
      active = false;
      observer.disconnect();
    };
  }, [boardRef]);
}
