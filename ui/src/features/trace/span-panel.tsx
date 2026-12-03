import { Button } from "@ui-sdk/react/button";
import { createTabsController, Tabs, TabsList, TabsPanel, TabsTab } from "@ui-sdk/react/tabs";
import { type ReactNode, useState } from "react";
import { flushSync } from "react-dom";
import type { Level } from "@/api/generated/Level";
import type { PayloadField } from "@/api/generated/PayloadField";
import type { Span } from "@/api/generated/Span";
import { EmptyState } from "@/components/empty-state";
import { useLoadingPhase } from "@/components/section";
import { SpanStatusLabel } from "@/components/status";
import { Timestamp } from "@/components/timestamp";
import { PayloadViewer } from "@/features/payload/payload-viewer";
import { SpanMedia } from "@/features/payload/span-media";
import {
  formatCost,
  formatCount,
  formatDuration,
  formatModel,
  formatOffset,
  formatService,
  parseMicros,
} from "@/lib/format";
import { useUrlParam } from "@/lib/url-state";
import { TYPE_LABEL } from "./span-waterfall";
import type { TraceNode, TraceTree } from "./trace-tree";

const LEVEL_LABEL: Record<Level, string> = {
  debug: "Debug",
  default: "Default",
  warning: "Warning",
  error: "Error",
};

// The payload tabs: the field each reads, and the noun its copy uses and whether that noun is plural.
const PAYLOAD_TABS: { field: PayloadField; label: string; noun: string; plural: boolean }[] = [
  { field: "system_instructions", label: "System", noun: "system instructions", plural: true },
  { field: "input", label: "Input", noun: "input", plural: false },
  { field: "output", label: "Output", noun: "output", plural: false },
  { field: "attributes", label: "Attributes", noun: "attributes", plural: true },
  { field: "events", label: "Events", noun: "events", plural: true },
];

// Whether the span reported the field cut at the size limit; only input and output carry the flag.
function truncatedOf(span: Span, field: PayloadField): boolean | null {
  if (field === "input") return span.input_truncated;
  if (field === "output") return span.output_truncated;
  return null;
}

export function SpanPanelBody({
  project,
  trace,
  tree,
  paged,
  requested,
  selected,
}: {
  project: string;
  trace: string;
  tree: TraceTree;
  paged: boolean;
  requested: string | null;
  selected: string | null;
}) {
  if (requested === null) {
    return (
      <EmptyState kind="filtered" title="Select a span.">
        Choose a span in the timeline to see its timing, status, model, tokens and cost.
      </EmptyState>
    );
  }
  if (selected === null) {
    return (
      <EmptyState kind="filtered" title="This span link isn't valid.">
        A span id is 16 hexadecimal characters. Choose a span in the timeline instead.
      </EmptyState>
    );
  }
  const node = tree.nodes.get(selected);
  if (!node) {
    return paged ? (
      <EmptyState kind="incomplete" title="This span isn't loaded yet.">
        This trace is large, so its spans load as you expand them. Expand the spans above it in the
        timeline to find it.
      </EmptyState>
    ) : (
      <EmptyState kind="filtered" title="This span isn't in this trace.">
        It may belong to another trace. Choose a span in the timeline instead.
      </EmptyState>
    );
  }
  return <SpanDetails project={project} trace={trace} node={node} tree={tree} />;
}

function SpanDetails({
  project,
  trace,
  node,
  tree,
}: {
  project: string;
  trace: string;
  node: TraceNode;
  tree: TraceTree;
}) {
  const { span } = node;
  const [tabParam, setTab] = useUrlParam("tab");
  const [tabs] = useState(() => createTabsController());
  const tab =
    tabParam === "media" || PAYLOAD_TABS.some((t) => t.field === tabParam) ? tabParam : "overview";
  const payloadSpan = { traceId: trace, spanId: span.span_id, startTime: span.start_time };
  // The button that opens the tab leaves with the overview, so focus moves to the tab it opened, once
  // the selection has rendered.
  const openEvents = () => {
    flushSync(() => tabs.select("events"));
    tabs.focus();
  };
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-0.5">
        <p className="text-body font-medium break-words">{span.name || "Unnamed span"}</p>
        <p className="text-label text-ink-soft">{TYPE_LABEL[span.observation_type]}</p>
      </div>
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next === "overview" || next === null ? null : next)}
        controller={tabs}
        className="flex flex-col gap-3"
      >
        <TabsList aria-label="Span details" className="flex flex-wrap gap-1 text-data">
          <TabsTab value="overview">Overview</TabsTab>
          {PAYLOAD_TABS.map((t) => (
            <TabsTab key={t.field} value={t.field}>
              {t.label}
            </TabsTab>
          ))}
          <TabsTab value="media">Media</TabsTab>
        </TabsList>
        <TabsPanel value="overview">
          <SpanOverview node={node} tree={tree} onOpenEvents={openEvents} />
        </TabsPanel>
        {PAYLOAD_TABS.map((t) => (
          <TabsPanel key={t.field} value={t.field} className="flex flex-col gap-4">
            <PayloadViewer
              key={`${span.span_id}/${t.field}`}
              project={project}
              span={payloadSpan}
              field={t.field}
              noun={t.noun}
              plural={t.plural}
              truncated={truncatedOf(span, t.field)}
              ioShape={span.io_shape}
            />
          </TabsPanel>
        ))}
        <TabsPanel value="media">
          <SpanMedia key={`${span.span_id}/media`} project={project} span={payloadSpan} />
        </TabsPanel>
      </Tabs>
    </div>
  );
}

function SpanOverview({
  node,
  tree,
  onOpenEvents,
}: {
  node: TraceNode;
  tree: TraceTree;
  onOpenEvents: () => void;
}) {
  const { span } = node;
  const childCount = Math.max(span.child_count ?? 0, node.children.length);
  const failed = span.status_code === "error";
  const message = span.status_message;
  const cost = costOf(span);
  const model = formatModel(span.model, span.model_requested);
  const requested =
    span.model && span.model_requested && span.model_requested !== span.model
      ? span.model_requested
      : "";
  const firstToken = firstTokenUs(span);
  return (
    <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-data">
      <Field label="Status">
        <SpanStatusLabel status={span.status_code} />
      </Field>
      {message || (message === "" && failed) ? (
        <Field label="Message">
          <div className="flex flex-col items-start gap-1.5">
            <p className={message ? "w-full break-words whitespace-pre-wrap" : "text-ink-soft"}>
              {message || "The span set no status message."}
            </p>
            {failed ? (
              <>
                <p className="text-ink-soft">
                  Any exception the span recorded is in the Events tab.
                </p>
                <Button onClick={onOpenEvents}>Open the Events tab</Button>
              </>
            ) : null}
          </div>
        </Field>
      ) : null}
      <Field label="Level">{LEVEL_LABEL[span.level]}</Field>
      <Field label="Started">
        <Timestamp iso={span.start_time} />{" "}
        <span className="text-ink-soft">({formatOffset(node.startUs - tree.startUs)})</span>
      </Field>
      <Field label="Duration">{formatDuration(span.duration_us)}</Field>
      {span.service_name ? (
        <Field label="Service">{formatService(span.service_name, span.service_version)}</Field>
      ) : null}
      {model ? <Field label="Model">{model}</Field> : null}
      {requested ? <Field label="Requested model">{requested}</Field> : null}
      {span.provider ? <Field label="Provider">{span.provider}</Field> : null}
      {span.finish_reasons?.length ? (
        <Field label="Finish reasons">{span.finish_reasons.join(", ")}</Field>
      ) : null}
      {span.prompt_name ? (
        <Field label="Prompt">
          {span.prompt_version ? `${span.prompt_name}@${span.prompt_version}` : span.prompt_name}
        </Field>
      ) : null}
      {span.version ? <Field label="Version">{span.version}</Field> : null}
      {firstToken === null ? null : (
        <Field label="Time to first token">{formatDuration(firstToken)}</Field>
      )}
      {span.total_tokens > 0 ? (
        <Field label="Tokens">
          {formatCount(span.input_tokens)} in, {formatCount(span.output_tokens)} out,{" "}
          {formatCount(span.total_tokens)} total
        </Field>
      ) : null}
      {cost === null ? null : <Field label="Cost">{cost}</Field>}
      <Field label="Child spans">{formatCount(childCount)}</Field>
      <Field label="Span id">
        <span className="font-mono break-all">{span.span_id}</span>
      </Field>
      <Field label="Parent span">
        {span.parent_span_id ? (
          <span className="font-mono break-all">{span.parent_span_id}</span>
        ) : (
          "None, this is a root span"
        )}
      </Field>
    </dl>
  );
}

// The cost and where it came from. A span only the recent index holds has no source, and one without
// usage has nothing to price: those show a cost only when there is one.
function costOf(span: Span): string | null {
  const amount = formatCost(span.total_cost_usd);
  if (span.cost_source === "calculated") return `${amount} (from the price table)`;
  if (span.cost_source === "provided") return `${amount} (sent with the span)`;
  if (span.cost_source === "none" && span.total_tokens > 0) {
    return span.model || span.model_requested
      ? "Not priced (model not in the price table)"
      : "Not priced (no model named)";
  }
  return span.total_cost_usd > 0 ? amount : null;
}

// From the span's start to its first output token; none when the span did not say, or said a time
// before its start.
function firstTokenUs(span: Span): number | null {
  if (span.completion_start_time === null) return null;
  const first = parseMicros(span.completion_start_time);
  const start = parseMicros(span.start_time);
  return first === null || start === null || first < start ? null : first - start;
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-ink-soft">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </>
  );
}

export function SpanPanelSkeleton({ loading }: { loading: boolean }) {
  const phase = useLoadingPhase(loading);
  return (
    <div
      aria-hidden="true"
      className={`flex flex-col gap-3 py-1 ${phase === "hidden" ? "invisible" : ""}`}
    >
      <div className="skeleton h-4 w-1/2" />
      <div className="skeleton h-3 w-1/4" />
      {["status", "level", "started", "duration", "id"].map((row) => (
        <div key={row} className="flex gap-4">
          <div className="skeleton h-3 w-16" />
          <div className="skeleton h-3 w-2/5" />
        </div>
      ))}
    </div>
  );
}
