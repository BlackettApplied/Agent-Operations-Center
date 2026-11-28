/**
 * Copy text, reporting whether it actually worked.
 *
 * The deployed wall is served over plain HTTP on the tailnet, where `navigator.clipboard`
 * is unavailable (not a secure context). Fall back to a selected textarea + `execCommand`,
 * which still works there on desktop and iOS/Android browsers.
 */
export async function copyText(text: string): Promise<boolean> {
  if (window.isSecureContext && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // fall through to the legacy path
    }
  }
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.setAttribute("readonly", "");
  ta.style.position = "fixed";
  ta.style.top = "0";
  ta.style.left = "0";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  try {
    ta.focus();
    ta.select();
    ta.setSelectionRange(0, text.length);
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    document.body.removeChild(ta);
  }
}

/** Copy, or show the text in a prompt so it can be selected by hand. */
export async function copyOrShow(text: string, label: string): Promise<boolean> {
  const ok = await copyText(text);
  if (!ok) window.prompt(`Copy ${label}`, text);
  return ok;
}
