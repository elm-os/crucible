import { formatTime, formatUtc } from "@/lib/format";

// A time in the reader's zone, which it names; hovering it shows the time in UTC. HTML allows at most
// milliseconds in `dateTime`, and the API sends microseconds.
export function Timestamp({ iso }: { iso: string }) {
  const date = new Date(iso);
  return (
    <time dateTime={Number.isNaN(date.getTime()) ? iso : date.toISOString()} title={formatUtc(iso)}>
      {formatTime(iso)}
    </time>
  );
}
