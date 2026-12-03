import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { createAgent } from "@ui-sdk/react/agent";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Span } from "@/api/generated/Span";
import type { SpanPage } from "@/api/generated/SpanPage";
import type { TraceDetail as TraceDetailBody } from "@/api/generated/TraceDetail";
import type { TraceSummary } from "@/api/generated/TraceSummary";
import { createQueryClient } from "@/components/providers";
import { ENDS_WITH_ZONE } from "@/test/render";
import { TraceDetail } from "./trace-detail";

vi.mock("next/navigation", () => import("@/test/navigation"));

const fetchMock = vi.fn<typeof fetch>();
const agent = createAgent();
const TRACE = "4bf92f3577b34da6a3ce929d0e0e4736";

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  window.history.replaceState(null, "", `/trace/?project=p-1&trace=${TRACE}`);
});

afterEach(() => {
  fetchMock.mockReset();
  vi.unstubAllGlobals();
});

function renderPage() {
  const client = createQueryClient();
  client.setDefaultOptions({
    queries: { ...client.getDefaultOptions().queries, retry: false },
  });
  return render(
    <QueryClientProvider client={client}>
      <TraceDetail />
    </QueryClientProvider>,
  );
}

const json = (body: unknown, status = 200, type = "application/json") =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": type } });

function span(fields: Partial<Span>): Span {
  return {
    span_id: "00f067aa0ba902b7",
    parent_span_id: null,
    name: "agent run",
    service_name: null,
    service_version: null,
    observation_type: "agent",
    start_time: "2026-11-17T14:00:00.000000Z",
    end_time: "2026-11-17T14:00:01.250000Z",
    duration_us: 1_250_000,
    completion_start_time: null,
    status_code: "ok",
    status_message: null,
    level: "default",
    model: "",
    model_requested: null,
    provider: null,
    finish_reasons: null,
    prompt_name: null,
    prompt_version: null,
    version: null,
    total_cost_usd: 0,
    cost_source: null,
    input_tokens: 0,
    output_tokens: 0,
    total_tokens: 0,
    child_count: null,
    io_shape: null,
    input_truncated: null,
    output_truncated: null,
    saturated: false,
    ...fields,
  };
}

const usage = (input: number, output: number, cost: number): Partial<Span> => ({
  input_tokens: input,
  output_tokens: output,
  total_tokens: input + output,
  total_cost_usd: cost,
});

const SPANS = [
  span({ total_cost_usd: 0.0042 }),
  span({
    span_id: "00f067aa0ba902b8",
    parent_span_id: "00f067aa0ba902b7",
    name: "search tool",
    observation_type: "tool",
    start_time: "2026-11-17T14:00:00.012500Z",
    duration_us: 300,
    status_code: "error",
    level: "error",
  }),
  span({
    span_id: "00f067aa0ba902b9",
    parent_span_id: "00f067aa0ba902b7",
    name: "",
    observation_type: "generation",
    model: "gpt-x",
    start_time: "2026-11-17T14:00:00.900000Z",
    duration_us: 40_000,
    status_code: "unset",
    input_tokens: 1_200,
    output_tokens: 300,
    total_tokens: 1_500,
  }),
];

// What the server says of SPANS as a whole.
function summary(fields: Partial<TraceSummary> = {}): TraceSummary {
  return {
    name: "agent run",
    trace_name: "",
    head_kind: "root",
    start_time: "2026-11-17T14:00:00.000000Z",
    duration_us: 1_250_000,
    status_code: "ok",
    level: "default",
    span_count: SPANS.length,
    error_count: 1,
    total_cost_usd: 0.0042,
    input_tokens: 1_200,
    output_tokens: 300,
    total_tokens: 1_500,
    user_id: "",
    session_id: "",
    environment: "default",
    release: "",
    service_name: "",
    service_version: "",
    saturated: false,
    ...fields,
  };
}

function detail(fields: Partial<TraceDetailBody> = {}): TraceDetailBody {
  return {
    trace_id: TRACE,
    span_count: SPANS.length,
    paged: false,
    summary: summary(),
    spans: SPANS,
    facts: { tags: [], bookmarked: false, public: null, scores: [], correction: null },
    meta: { as_of: "2026-11-17T14:00:05.000000Z", partial: false, consistency: "strong" },
    saturated: false,
    ...fields,
  };
}

const lagging = () =>
  detail({
    spans: [],
    span_count: 0,
    summary: null,
    meta: { as_of: "2026-11-17T14:00:05.000000Z", partial: false, consistency: "lagging" },
  });

// The value of one fact in the trace header.
function headerFact(label: string): string | null | undefined {
  const facts = screen.getAllByRole("definition")[0]?.closest("dl") as HTMLElement;
  return within(facts).getByText(label).nextElementSibling?.textContent;
}

function rows(): string[][] {
  return within(screen.getByRole("treegrid", { name: "Spans" }))
    .getAllByRole("row")
    .slice(1)
    .map((row) =>
      [...row.querySelectorAll('[role="rowheader"], [role="gridcell"]')].map(
        (cell) => cell.textContent ?? "",
      ),
    );
}

describe("the trace page", () => {
  test("without a trace in the URL, it points back to the list", () => {
    window.history.replaceState(null, "", "/trace/?project=p-1");
    renderPage();
    expect(screen.getByText("No trace selected.")).toBeTruthy();
    const href = screen.getByRole("link", { name: "Open the traces list" }).getAttribute("href");
    expect(href).toMatch(/^\/traces\/?\?project=p-1$/);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  test("a trace id that isn't 32 hex characters is an invalid link, and nothing is fetched", () => {
    window.history.replaceState(null, "", "/trace/?project=p-1&trace=not-a-trace");
    renderPage();
    expect(screen.getByText("This trace link isn't valid.")).toBeTruthy();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  test("the spans form a tree with type, name, error marker and duration", async () => {
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    await screen.findByRole("treegrid", { name: "Spans" });
    expect(rows()).toEqual([
      ["Agent agent run", "", "1.3 s"],
      ["Tool search tool Error", "", "<1 ms"],
      ["Generation Unnamed span", "", "40 ms"],
    ]);
    const bars = within(screen.getByRole("treegrid")).getAllByRole("gridcell");
    expect(bars[0]?.getAttribute("aria-label")).toBe("Starts at 0 ms, lasts 1.3 s");
    const url = new URL(String(fetchMock.mock.calls[0]?.[0]), "http://localhost");
    expect(url.pathname).toBe(`/api/v1/projects/p-1/traces/${TRACE}`);
    expect(url.search).toBe("");
  });

  test("the summary totals the trace, and status reads as icon and label", async () => {
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    const errors = await screen.findByText("1 error");
    expect(errors.getAttribute("data-status")).toBe("error");
    expect(errors.querySelector("svg")).toBeTruthy();
    expect(screen.getByText("$0.0042")).toBeTruthy();
    expect(screen.getByText("1,500")).toBeTruthy();
  });

  test("the header's start names its zone, and hovering it shows the time in UTC", async () => {
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    await screen.findByText("1 error");
    const facts = screen.getAllByRole("definition")[0]?.closest("dl") as HTMLElement;
    const started = facts.querySelector("time");
    expect(started?.getAttribute("datetime")).toBe("2026-11-17T14:00:00.000Z");
    expect(started?.getAttribute("title")).toBe("2026-11-17 14:00:00 UTC");
    expect(started?.textContent).toMatch(ENDS_WITH_ZONE);
  });

  test("the header's cost and tokens are the server's, which counts an agent span that repeats its calls once", async () => {
    // An invoke_agent root that reports the run's total usage, and the two chat calls that make it up: the
    // span rows add up to twice the run.
    const chat = (spanId: string, fields: Partial<Span>) =>
      span({
        span_id: spanId,
        parent_span_id: "00f067aa0ba902b7",
        name: "chat gpt-4o-mini",
        observation_type: "generation",
        ...fields,
      });
    const spans = [
      span({ name: "invoke_agent support", ...usage(3_300, 505, 0.000798) }),
      chat("00f067aa0ba902b8", usage(1_800, 280, 0.000438)),
      chat("00f067aa0ba902b9", usage(1_500, 225, 0.00036)),
    ];
    const run = summary({
      name: "invoke_agent support",
      error_count: 0,
      total_cost_usd: 0.000798,
      input_tokens: 3_300,
      output_tokens: 505,
      total_tokens: 3_805,
    });
    fetchMock.mockResolvedValue(json(detail({ spans, summary: run })));
    renderPage();
    expect(await screen.findByText("$0.0008")).toBeTruthy();
    expect(screen.getByText("3,805")).toBeTruthy();
    expect(screen.queryByText("$0.0016")).toBeNull();
    expect(screen.queryByText("7,610")).toBeNull();
  });

  test("the header is titled with the trace name, names the root span, and shows who and where", async () => {
    const named = summary({
      name: "run_agent",
      trace_name: "research assistant",
      user_id: "user-42",
      session_id: "sess-migrate-1",
      environment: "staging",
      release: "2.7.0",
    });
    fetchMock.mockResolvedValue(json(detail({ summary: named })));
    renderPage();
    const title = await screen.findByText("research assistant");
    expect(title.tagName).toBe("P");
    expect(document.querySelector("[data-head-span]")?.textContent).toBe("Root span run_agent");
    const facts = within(screen.getAllByRole("definition")[0]?.closest("dl") as HTMLElement);
    expect(facts.getByRole("link", { name: "user-42" }).getAttribute("href")).toMatch(
      /^\/user\/?\?project=p-1&user=user-42$/,
    );
    expect(facts.getByRole("link", { name: "sess-migrate-1" }).getAttribute("href")).toMatch(
      /^\/session\/?\?project=p-1&session=sess-migrate-1$/,
    );
    expect(facts.getByText("staging")).toBeTruthy();
    expect(facts.getByText("2.7.0")).toBeTruthy();
  });

  test("the header names the service that sent the head span, with its version when it named one", async () => {
    fetchMock.mockResolvedValue(
      json(
        detail({
          summary: summary({ service_name: "go-orders-service", service_version: "1.4.2" }),
        }),
      ),
    );
    const { unmount } = renderPage();
    await screen.findByText("1 error");
    expect(headerFact("Service")).toBe("go-orders-service 1.4.2");
    unmount();

    fetchMock.mockResolvedValue(
      json(
        detail({ summary: summary({ service_name: "go-orders-service", service_version: "" }) }),
      ),
    );
    renderPage();
    await screen.findByText("1 error");
    expect(headerFact("Service")).toBe("go-orders-service");
  });

  test("without a trace name the header is titled with the root span's name alone", async () => {
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    await screen.findByText("1 error");
    const header = screen.getByText("1 error").closest("div")?.parentElement as HTMLElement;
    expect(within(header).getByText("agent run")).toBeTruthy();
    expect(document.querySelector("[data-head-span]")).toBeNull();
    expect(screen.queryByText("User")).toBeNull();
    expect(screen.queryByText("Release")).toBeNull();
    expect(screen.queryByText("Service")).toBeNull();
  });

  test("the header reads a head that set no status as No error, and a warning-level head as Warning", async () => {
    fetchMock.mockResolvedValue(
      json(detail({ summary: summary({ error_count: 0, status_code: "unset" }) })),
    );
    const { unmount } = renderPage();
    const unset = await screen.findByText("No error");
    expect(unset.getAttribute("data-status")).toBe("unset");
    expect(unset.getAttribute("title")).toBe("The span reported no status");
    unmount();

    fetchMock.mockResolvedValue(
      json(detail({ summary: summary({ error_count: 0, status_code: "ok", level: "warning" }) })),
    );
    renderPage();
    const warned = await screen.findByText("Warning");
    expect(warned.getAttribute("data-status")).toBe("warning");
    expect(warned.querySelector("svg")).toBeTruthy();
    expect(screen.queryByText("OK")).toBeNull();
  });

  test("choosing a span writes it to the URL and fills the span panel", async () => {
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    const panel = (await screen.findByText("Select a span.")).closest("section");
    if (!panel) throw new Error("the span panel is not a section");
    expect(panel.getAttribute("aria-busy")).toBeNull();
    const row = screen.getByRole("row", { name: /Unnamed span/ });
    await act(async () => {
      row.focus();
      fireEvent.keyDown(row, { key: "Enter" });
    });
    expect(new URLSearchParams(window.location.search).get("span")).toBe("00f067aa0ba902b9");
    expect(row.getAttribute("aria-selected")).toBe("true");
    expect(within(panel).getByText("gpt-x")).toBeTruthy();
    expect(within(panel).getByText("1,200 in, 300 out, 1,500 total")).toBeTruthy();
    // The overview is open; the payload tabs ask for nothing until one is chosen.
    expect(within(panel).getByRole("tab", { name: "Overview" }).getAttribute("aria-selected")).toBe(
      "true",
    );
    expect(within(panel).getByRole("tab", { name: "Input" })).toBeTruthy();
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/payload"))).toBe(false);
    expect(within(panel).getByRole("tab", { name: "Media" })).toBeTruthy();
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/media"))).toBe(false);

    // An agent opens the Media tab as a person would, and the span's media are asked for then.
    fetchMock.mockImplementation(async (input) =>
      String(input).includes(`/spans/${TRACE}/`) ? json({ data: [] }) : json(detail()),
    );
    const opened = await agent.act({
      steps: [{ ref: "Span details", action: "setValue", args: ["media"] }],
    });
    expect(opened.ok, opened.error?.message).toBe(true);
    expect(new URLSearchParams(window.location.search).get("tab")).toBe("media");
    expect(await within(panel).findByText("This span references no media.")).toBeTruthy();
  });

  test("a paged trace says its totals cover the whole trace, and expanding fetches children", async () => {
    const parent = span({ child_count: 2 });
    const child = span({
      span_id: "00f067aa0ba902c1",
      parent_span_id: "00f067aa0ba902b7",
      name: "child one",
      child_count: 4,
    });
    const page: SpanPage = {
      data: [
        span({
          span_id: "00f067aa0ba902d1",
          parent_span_id: "00f067aa0ba902c1",
          name: "grandchild",
        }),
      ],
      next_cursor: null,
      has_more: false,
      meta: { as_of: "2026-11-17T14:00:05.000000Z", partial: false, consistency: "strong" },
    };
    fetchMock.mockImplementation(async (input) =>
      String(input).includes("/spans?")
        ? json(page)
        : json(
            detail({
              paged: true,
              span_count: 12_000,
              summary: summary({ span_count: 12_000, total_tokens: 96_000 }),
              spans: [parent, child],
            }),
          ),
    );
    renderPage();
    expect(
      await screen.findByText(
        "This trace is large, so the timeline loads its spans as you expand them. Duration, cost and tokens cover the whole trace.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("96,000")).toBeTruthy();
    expect(screen.getByText("12,000")).toBeTruthy();
    const row = screen.getByRole("row", { name: /child one/ });
    await act(async () => {
      row.focus();
      fireEvent.keyDown(row, { key: "ArrowRight" });
    });
    expect(await screen.findByRole("row", { name: /grandchild/ })).toBeTruthy();
    const childCalls = fetchMock.mock.calls
      .map(([input]) => new URL(String(input), "http://localhost"))
      .filter((url) => url.pathname.endsWith("/spans"));
    expect(childCalls.map((url) => url.searchParams.get("parent_span_id"))).toContain(
      "00f067aa0ba902c1",
    );
  });

  test("an empty answer that may be incomplete offers to check again, distinct from not found", async () => {
    fetchMock.mockResolvedValueOnce(json(lagging()));
    fetchMock.mockResolvedValueOnce(json(detail()));
    renderPage();
    const empty = await screen.findByText("This trace has no spans to show yet.");
    expect(empty.closest("[data-empty]")?.getAttribute("data-empty")).toBe("incomplete");
    expect(screen.queryByText("This isn't in this project.")).toBeNull();
    await act(async () => screen.getByRole("button", { name: "Check again" }).click());
    expect(await screen.findByRole("row", { name: /agent run/ })).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  test("an agent finds the page's controls by name, can check again and choose a span", async () => {
    fetchMock.mockResolvedValueOnce(json(lagging()));
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    await screen.findByRole("button", { name: "Check again" });
    const components = () =>
      agent.snapshot().filter((entry) => !entry.offPage && entry.component !== "more");
    for (const entry of components()) {
      expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
    }
    expect(components().map((entry) => entry.label)).toContain("Check again");

    const checked = await agent.act({ steps: [{ ref: "Check again", action: "press" }] });
    expect(checked.ok, checked.error?.message).toBe(true);
    await screen.findByRole("treegrid", { name: "Spans" });
    for (const entry of components()) {
      expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
    }
    expect(components().map((entry) => entry.label)).toContain("Spans");

    const chosen = await agent.act({
      steps: [{ ref: "Spans", action: "setValue", args: ["search tool"] }],
    });
    expect(chosen.ok, chosen.error?.message).toBe(true);
    expect(new URLSearchParams(window.location.search).get("span")).toBe("00f067aa0ba902b8");
  });

  test("a partial trace says spans may be missing", async () => {
    fetchMock.mockResolvedValue(
      json(
        detail({
          meta: {
            as_of: "2026-11-17T14:00:05.000000Z",
            partial: true,
            partial_reason: "store_unavailable",
            consistency: "strong",
          },
        }),
      ),
    );
    renderPage();
    expect(
      await screen.findByText("Some spans may be missing. Part of the data couldn't be read."),
    ).toBeTruthy();
  });

  test("a trace that does not exist uses the not-found copy", async () => {
    fetchMock.mockResolvedValue(
      json(
        { code: "not_found", title: "Not found", request_id: "r2" },
        404,
        "application/problem+json",
      ),
    );
    renderPage();
    expect(await screen.findByText("This isn't in this project.")).toBeTruthy();
    expect(screen.queryByText("r2")).toBeNull();
  });

  test("a store outage is one section error with a retry, and the panel stands aside", async () => {
    fetchMock.mockResolvedValue(
      json(
        { code: "telemetry_store_unavailable", status: 503, request_id: "r3" },
        503,
        "application/problem+json",
      ),
    );
    renderPage();
    expect(await screen.findByText("This section couldn't load.")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^Retry/ }).map((b) => b.textContent)).toEqual([
      "Retry spans",
    ]);
    expect(screen.queryByRole("region", { name: "Span" })).toBeNull();
  });
});

describe("the agent graph view", () => {
  test("an agent finds the graph's nodes, and choosing one filters the timeline", async () => {
    window.history.replaceState(null, "", `/trace/?project=p-1&trace=${TRACE}&view=graph`);
    fetchMock.mockResolvedValue(json(detail()));
    renderPage();
    const graph = await screen.findByRole("listbox", { name: "Agent graph" });
    // Flow order: left to right, then top to bottom.
    expect(
      within(graph)
        .getAllByRole("option")
        .map((option) => option.textContent),
    ).toEqual([
      "Agent agent run 1 span ",
      "Model gpt-x 1 span ",
      "Tool search tool 1 span 1 error",
    ]);
    const tool = within(graph).getByRole("option", { name: /search tool/ });
    const description = document.getElementById(tool.getAttribute("aria-describedby") ?? "");
    expect(description?.textContent).toBe("Called by agent run 1 time.");

    const components = agent
      .snapshot()
      .filter((entry) => !entry.offPage && entry.component !== "more");
    for (const entry of components) {
      expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
    }
    expect(components.map((entry) => entry.label)).toEqual(
      expect.arrayContaining(["View", "Agent graph"]),
    );
    const chosen = await agent.act({
      steps: [{ ref: "Agent graph", action: "setValue", args: ["Tool search tool"] }],
    });
    expect(chosen.ok, chosen.error?.message).toBe(true);
    expect(tool.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByText("The timeline shows the 1 span of tool search tool.")).toBeTruthy();

    await act(async () => screen.getByRole("button", { name: "Show in timeline" }).click());
    expect(new URLSearchParams(window.location.search).get("view")).toBeNull();
    expect(rows().map(([name]) => name)).toEqual(["Agent agent run", "Tool search tool Error"]);
    await act(async () => screen.getByRole("button", { name: "Show all spans" }).click());
    expect(rows()).toHaveLength(3);
  });
});

// Opens the trace with one span chosen and returns the span panel.
async function openSpan(spanId: string, body: TraceDetailBody = detail()): Promise<HTMLElement> {
  window.history.replaceState(null, "", `/trace/?project=p-1&trace=${TRACE}&span=${spanId}`);
  fetchMock.mockResolvedValue(json(body));
  renderPage();
  const panel = await screen.findByRole("region", { name: "Span" });
  await within(panel).findByRole("tab", { name: "Overview" });
  return panel;
}

// The overview's rows, label to value, as the panel shows them.
function overview(panel: HTMLElement): Map<string, string> {
  const labels = within(panel).getAllByRole("term");
  return new Map(
    labels.map((term) => [term.textContent ?? "", term.nextElementSibling?.textContent ?? ""]),
  );
}

// The value of one overview row.
function field(panel: HTMLElement, label: string): HTMLElement {
  const term = within(panel)
    .getAllByRole("term")
    .find((candidate) => candidate.textContent === label);
  if (!term?.nextElementSibling) throw new Error(`the overview has no ${label} row`);
  return term.nextElementSibling as HTMLElement;
}

// The overview rows a generation may add.
const GENERATION_ROWS = [
  "Model",
  "Requested model",
  "Provider",
  "Finish reasons",
  "Prompt",
  "Version",
  "Time to first token",
];

// The generation rows the overview shows, label and value, in order.
function generationRows(panel: HTMLElement): [string, string][] {
  return [...overview(panel)].filter(([label]) => GENERATION_ROWS.includes(label));
}

// SPANS' failed tool span and its generation span.
const FAILED = "00f067aa0ba902b8";
const GENERATION = "00f067aa0ba902b9";

// The trace with one of SPANS changed.
function withSpan(spanId: string, fields: Partial<Span>): TraceDetailBody {
  return detail({
    spans: SPANS.map((candidate) =>
      candidate.span_id === spanId ? { ...candidate, ...fields } : candidate,
    ),
  });
}

describe("the span panel", () => {
  test("a span that set no status reads No error, and says why on hover", async () => {
    const panel = await openSpan("00f067aa0ba902b9");
    const status = within(panel).getByText("No error");
    expect(status.getAttribute("data-status")).toBe("unset");
    expect(status.getAttribute("title")).toBe("The span reported no status");
    expect(overview(panel).get("Status")).toBe("No error");
  });
});

describe("the span panel's payload tabs", () => {
  test("the System tab comes before Input, asks for the system instructions, and says when none were recorded", async () => {
    const panel = await openSpan("00f067aa0ba902b9");
    expect(
      within(panel)
        .getAllByRole("tab")
        .map((tab) => tab.textContent),
    ).toEqual(["Overview", "System", "Input", "Output", "Attributes", "Events", "Media"]);
    fetchMock.mockImplementation(async (input) =>
      String(input).includes("/payload") ? new Response("", { status: 200 }) : json(detail()),
    );
    await act(async () => within(panel).getByRole("tab", { name: "System" }).click());
    expect(await within(panel).findByText("No system instructions were recorded.")).toBeTruthy();
    expect(new URLSearchParams(window.location.search).get("tab")).toBe("system_instructions");
    const payload = fetchMock.mock.calls
      .map(([input]) => new URL(String(input), "http://localhost"))
      .find((url) => url.pathname.endsWith("/payload"));
    expect(payload?.pathname).toBe(`/api/v1/projects/p-1/spans/${TRACE}/00f067aa0ba902b9/payload`);
    expect(payload?.searchParams.get("field")).toBe("system_instructions");
  });
});

describe("the span overview", () => {
  test("the start names its zone, and hovering it shows the time in UTC", async () => {
    const panel = await openSpan("00f067aa0ba902b9");
    const started = panel.querySelector("dd time");
    expect(started?.getAttribute("datetime")).toBe("2026-11-17T14:00:00.900Z");
    expect(started?.getAttribute("title")).toBe("2026-11-17 14:00:00 UTC");
    expect(started?.textContent).toMatch(ENDS_WITH_ZONE);
    expect(overview(panel).get("Started")).toMatch(/\(\+900 ms\)$/);
  });

  test("a failed span's status message follows Status whole, and points to the Events tab", async () => {
    const panel = await openSpan(
      FAILED,
      withSpan(FAILED, { status_message: "disk quota exceeded\n  at write()" }),
    );
    expect([...overview(panel).keys()].slice(0, 3)).toEqual(["Status", "Message", "Level"]);
    const message = field(panel, "Message");
    // The message keeps its line breaks and indentation, and wraps instead of being cut.
    const text = message.querySelector("p") as HTMLElement;
    expect(text.textContent).toBe("disk quota exceeded\n  at write()");
    expect(text.className).toContain("whitespace-pre-wrap");
    expect(text.className).toContain("break-words");
    expect(message.querySelector(".truncate")).toBeNull();
    expect(message.textContent).toContain("Any exception the span recorded is in the Events tab.");

    fetchMock.mockImplementation(async (input) =>
      String(input).includes("/payload") ? new Response("", { status: 200 }) : json(detail()),
    );
    await act(async () =>
      within(message).getByRole("button", { name: "Open the Events tab" }).click(),
    );
    const events = within(panel).getByRole("tab", { name: "Events" });
    expect(events.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(events);
    expect(new URLSearchParams(window.location.search).get("tab")).toBe("events");
    expect(await within(panel).findByText("No events were recorded.")).toBeTruthy();
  });

  test("a failed span without a status message says so, and still points to the Events tab", async () => {
    const panel = await openSpan(FAILED, withSpan(FAILED, { status_message: "" }));
    const message = field(panel, "Message");
    expect(message.querySelector("p")?.textContent).toBe("The span set no status message.");
    expect(message.textContent).toContain("Any exception the span recorded is in the Events tab.");
    expect(within(message).getByRole("button", { name: "Open the Events tab" })).toBeTruthy();
  });

  test("a message on a span that did not fail shows alone; no message, or one not read yet, shows no row", async () => {
    let panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, { status_message: "retried once" }),
    );
    expect(field(panel, "Message").textContent).toBe("retried once");
    expect(within(panel).queryByRole("button", { name: "Open the Events tab" })).toBeNull();
    cleanup();

    panel = await openSpan(GENERATION, withSpan(GENERATION, { status_message: "" }));
    expect(overview(panel).has("Message")).toBe(false);
    cleanup();

    // Null while only the recent index holds the span, even when it failed.
    panel = await openSpan(FAILED, withSpan(FAILED, { status_message: null }));
    expect(overview(panel).has("Message")).toBe(false);
  });

  test("the service that sent the span, with its version when it named one", async () => {
    let panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, { service_name: "go-orders-service", service_version: "1.4.2" }),
    );
    expect(overview(panel).get("Service")).toBe("go-orders-service 1.4.2");
    cleanup();

    panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, { service_name: "go-orders-service", service_version: "" }),
    );
    expect(overview(panel).get("Service")).toBe("go-orders-service");
    cleanup();

    // A resource that named no service, and a span only the recent index holds.
    panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, { service_name: "", service_version: "1.4.2" }),
    );
    expect(overview(panel).has("Service")).toBe(false);
    cleanup();
    panel = await openSpan(GENERATION);
    expect(overview(panel).has("Service")).toBe(false);
  });

  test("cost says where it came from, and usage the price table could not price reads Not priced", async () => {
    const tokens = { total_tokens: 30 };
    const cases: [Partial<Span>, string | undefined][] = [
      [
        { ...tokens, cost_source: "calculated", total_cost_usd: 0.00018 },
        "$0.00018 (from the price table)",
      ],
      [
        { ...tokens, cost_source: "provided", total_cost_usd: 0.00018 },
        "$0.00018 (sent with the span)",
      ],
      [
        { ...tokens, cost_source: "none", model: "gpt-x" },
        "Not priced (model not in the price table)",
      ],
      [
        { ...tokens, cost_source: "none", model: "", model_requested: "my-model" },
        "Not priced (model not in the price table)",
      ],
      [
        { ...tokens, cost_source: "none", model: "", model_requested: "" },
        "Not priced (no model named)",
      ],
      [
        { ...tokens, cost_source: "none", model: "", model_requested: null },
        "Not priced (no model named)",
      ],
      // Without usage there is nothing to price, and a span only the recent index holds says nothing
      // of where its cost came from: both read as before.
      [{ cost_source: "none", total_tokens: 0 }, undefined],
      [{ ...tokens, cost_source: null, total_cost_usd: 0.0042 }, "$0.0042"],
      [{ ...tokens, cost_source: null, total_cost_usd: 0 }, undefined],
    ];
    for (const [fields, cost] of cases) {
      const panel = await openSpan(GENERATION, withSpan(GENERATION, fields));
      expect(overview(panel).get("Cost"), JSON.stringify(fields)).toBe(cost);
      cleanup();
    }
  });

  test("a generation shows its model, then the requested model, provider, finish reasons, prompt, version and time to first token", async () => {
    const panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, {
        model: "gpt-4o-2024-08-06",
        model_requested: "gpt-4o",
        provider: "openai",
        finish_reasons: ["stop", "length"],
        prompt_name: "support-reply",
        prompt_version: "3",
        version: "2.7.0",
        // The span starts at 14:00:00.900000.
        completion_start_time: "2026-11-17T14:00:01.150000Z",
      }),
    );
    expect(generationRows(panel)).toEqual([
      ["Model", "gpt-4o-2024-08-06"],
      ["Requested model", "gpt-4o"],
      ["Provider", "openai"],
      ["Finish reasons", "stop, length"],
      ["Prompt", "support-reply@3"],
      ["Version", "2.7.0"],
      ["Time to first token", "250 ms"],
    ]);
  });

  test("each generation field shows only when the span set it", async () => {
    const unset: Partial<Span> = {
      provider: "",
      finish_reasons: [],
      prompt_name: "",
      prompt_version: "",
      version: "",
      completion_start_time: null,
    };

    // A generation that named only the request model.
    let panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, { ...unset, model: "", model_requested: "gpt-4o" }),
    );
    expect(generationRows(panel)).toEqual([["Model", "gpt-4o (requested)"]]);
    cleanup();

    // The same model requested and reported, a prompt without a version, a first token at the start.
    panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, {
        ...unset,
        model: "gpt-x",
        model_requested: "gpt-x",
        prompt_name: "support-reply",
        completion_start_time: "2026-11-17T14:00:00.900000Z",
      }),
    );
    expect(generationRows(panel)).toEqual([
      ["Model", "gpt-x"],
      ["Prompt", "support-reply"],
      ["Time to first token", "<1 ms"],
    ]);
    cleanup();

    // No model at all, a prompt version without a name, and a first token before the span started.
    panel = await openSpan(
      GENERATION,
      withSpan(GENERATION, {
        ...unset,
        model: "",
        model_requested: null,
        prompt_version: "3",
        completion_start_time: "2026-11-17T14:00:00.800000Z",
      }),
    );
    expect(generationRows(panel)).toEqual([]);
    cleanup();

    // A span only the recent index holds.
    panel = await openSpan(GENERATION);
    expect(generationRows(panel)).toEqual([["Model", "gpt-x"]]);
  });
});
