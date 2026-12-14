// Shared token & date formatting utilities used across Overview, Menu Bar, and History.
// All totals are computed from exact integers before display formatting.

export function formatTokenCompact(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n) || n < 0) return "—";
  const rounded = Math.round(n);
  if (rounded < 10_000) return rounded.toLocaleString("en-US");
  const hundredthsM = Math.round(rounded / 10_000);
  if (hundredthsM >= 100_000) {
    const hundredthsB = Math.round(rounded / 10_000_000);
    return `${Number((hundredthsB / 100).toFixed(2))}B`;
  }
  return `${Number((hundredthsM / 100).toFixed(2))}M`;
}

export function formatExactTokens(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n) || n < 0) return "—";
  return Math.round(n).toLocaleString("en-US");
}

export function formatExactTokensLabel(
  n: number | null | undefined,
): string | undefined {
  if (n == null || !Number.isFinite(n) || n < 0) return undefined;
  return `${Math.round(n).toLocaleString("en-US")} Token`;
}

export function formatShortDateRange(
  start: string | null | undefined,
  end: string | null | undefined,
): string {
  if (!start || !end) return "";
  const fmt = (iso: string) => {
    const parts = iso.split("-");
    if (parts.length !== 3) return iso;
    return `${Number(parts[1])}/${Number(parts[2])}`;
  };
  if (start === end) return fmt(start);
  const sy = start.slice(0, 4);
  const ey = end.slice(0, 4);
  if (sy !== ey) {
    return `${start.slice(2).replace(/-/g, "/")}–${end.slice(2).replace(/-/g, "/")}`;
  }
  return `${fmt(start)}–${fmt(end)}`;
}

export async function copyExactValue(n: number | null | undefined): Promise<boolean> {
  if (n == null || !Number.isFinite(n) || n < 0) return false;
  const text = String(Math.round(n));
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below
  }
  if (typeof document !== "undefined") {
    const el = document.createElement("textarea");
    el.value = text;
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(el);
    return ok;
  }
  return false;
}
