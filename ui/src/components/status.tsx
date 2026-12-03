import type { Level } from "@/api/generated/Level";
import type { Meta } from "@/api/generated/Meta";
import type { StatusCode } from "@/api/generated/StatusCode";
import { AlertIcon, CheckIcon, UnsetIcon, WarningIcon } from "./icons";

const ICONS = { error: AlertIcon, ok: CheckIcon, unset: UnsetIcon, warning: WarningIcon } as const;

// Status is never carried by color: each state has its own icon, and the label says it in words.
export function StatusLabel({
  status,
  label,
  title,
}: {
  status: StatusCode | "warning";
  label: string;
  title?: string;
}) {
  const Icon = ICONS[status];
  return (
    <span data-status={status} title={title} className="flex items-center gap-1.5">
      <Icon className="shrink-0" />
      {label}
    </span>
  );
}

// "OK" is kept for a span that reported success; one that set no status only reported no error.
export function SpanStatusLabel({ status, level }: { status: StatusCode; level?: Level }) {
  if (status === "error" || level === "error") return <StatusLabel status="error" label="Error" />;
  if (level === "warning") return <StatusLabel status="warning" label="Warning" />;
  if (status === "ok") return <StatusLabel status="ok" label="OK" />;
  return <StatusLabel status="unset" label="No error" title="The span reported no status" />;
}

export function TraceStatusLabel({
  errors,
  status,
  level,
}: {
  errors: number;
  status: StatusCode;
  level?: Level;
}) {
  if (errors > 0) {
    return <StatusLabel status="error" label={errors === 1 ? "1 error" : `${errors} errors`} />;
  }
  return <SpanStatusLabel status={status} level={level} />;
}

// A response can be whole, or say that rows may be missing (the store didn't answer) or that the newest
// rows may not be shown yet (ingest is catching up).
export function isWhole(meta: Meta): boolean {
  return !meta.partial && meta.consistency === "strong";
}

export function MetaNotice({ meta, noun }: { meta: Meta; noun: string }) {
  let text: string | null = null;
  if (meta.partial) text = `Some ${noun} may be missing. Part of the data couldn't be read.`;
  else if (meta.consistency === "lagging") text = `The newest ${noun} may not be shown yet.`;
  if (text === null) return null;
  return (
    <p data-notice className="mb-3 flex items-center gap-1.5 text-label text-ink-soft">
      <AlertIcon className="shrink-0" />
      {text}
    </p>
  );
}
