const timeFormat = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  timeZoneName: "short",
});

export function formatTime(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : timeFormat.format(date);
}

export function formatUtc(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const text = date.toISOString();
  return `${text.slice(0, 10)} ${text.slice(11, 19)} UTC`;
}

export function formatDuration(us: number): string {
  if (us < 1_000) return "<1 ms";
  if (us < 1_000_000) return `${Math.round(us / 1_000)} ms`;
  if (us < 60_000_000) return `${(us / 1_000_000).toFixed(1)} s`;
  const seconds = Math.round(us / 1_000_000);
  return `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
}

export function formatOffset(us: number): string {
  return us === 0 ? "0 ms" : `+${formatDuration(us)}`;
}

const smallCost = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumSignificantDigits: 2,
});
const cost = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });

export function formatCost(usd: number): string {
  if (usd === 0) return "$0";
  if (usd < 0.0001) return "<$0.0001";
  return usd < 1 ? smallCost.format(usd) : cost.format(usd);
}

// The service that sent a span, with its version when it named one.
export function formatService(name: string | null, version: string | null): string {
  if (!name) return "";
  return version ? `${name} ${version}` : name;
}

// The model the provider reported, else the model the request named, marked as requested.
export function formatModel(model: string, requested: string | null): string {
  if (model) return model;
  return requested ? `${requested} (requested)` : "";
}

const count = new Intl.NumberFormat("en-US");

export function formatCount(value: number): string {
  return count.format(value);
}

// The API writes times as RFC 3339 UTC with six fractional digits; Date keeps only milliseconds, so the
// microseconds are read from the text.
export function parseMicros(iso: string): number | null {
  const match = /^(.{19})(?:\.(\d{1,6}))?Z$/.exec(iso);
  if (!match) return null;
  const ms = Date.parse(`${match[1]}Z`);
  if (Number.isNaN(ms)) return null;
  return ms * 1_000 + Number((match[2] ?? "").padEnd(6, "0"));
}

/** A duration on a chart axis: round ticks read short, and zero reads as 0. */
export function formatDurationAxis(us: number): string {
  if (us === 0) return "0";
  if (us < 1_000) return `${Math.round(us)} µs`;
  if (us < 1_000_000) return `${Math.round(us / 1_000)} ms`;
  if (us < 60_000_000) return `${Number((us / 1_000_000).toFixed(1))} s`;
  return `${Number((us / 60_000_000).toFixed(1))} min`;
}
