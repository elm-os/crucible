import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import { createAgent } from "@ui-sdk/react/agent";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Dashboard } from "@/api/generated/Dashboard";
import type { MetricsSchema } from "@/api/generated/MetricsSchema";
import { createQueryClient } from "@/components/providers";
import { setAuth } from "@/lib/auth";
import { PROJECT_A, sessionInfo, sessionProject } from "@/test/session";
import { DashboardEditor } from "./dashboard-editor";
import { DashboardList } from "./dashboard-list";
import { DashboardView } from "./dashboard-view";

const navigation = vi.hoisted(() => ({ search: "" }));

vi.mock("next/navigation", async () => ({
  ...(await import("@/test/navigation")),
  useSearchParams: () => new URLSearchParams(navigation.search),
}));

const agent = createAgent({ allow: (step) => !step.confirm });
const fetchMock = vi.fn<typeof fetch>();

type Handler = (init: RequestInit | undefined) => Response;

function serve(routes: Record<string, Handler>) {
  fetchMock.mockImplementation(async (input, init) => {
    const route = `${init?.method ?? "GET"} ${String(input)}`;
    const handler = routes[route];
    if (!handler) throw new Error(`no route for ${route}`);
    return handler(init);
  });
}

function requests(route: string): RequestInit[] {
  return fetchMock.mock.calls
    .filter(([input, init]) => `${init?.method ?? "GET"} ${String(input)}` === route)
    .map(([, init]) => init ?? {});
}

const json =
  (body: unknown, status = 200) =>
  () =>
    new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const ID = "0193a1b2-0000-7000-8000-0000000d0001";
const BASE = `/api/v1/projects/${PROJECT_A}`;

const SCHEMA: MetricsSchema = {
  sources: [
    {
      source: "spans",
      measures: [
        {
          id: "count",
          label: "Spans",
          unit: "count",
          aggregations: ["sum"],
          additive: true,
          tier: "rollup",
        },
        {
          id: "duration",
          label: "Duration",
          unit: "us",
          aggregations: ["p50", "p95"],
          additive: false,
          tier: "rollup",
        },
      ],
      dimensions: [{ id: "model", type: "string", high_cardinality: false }],
      filter_fields: [],
      granularities: ["minute", "hour", "day"],
      limits: {
        max_buckets: 500,
        max_series: 20,
        max_points: 10_000,
        max_measures: 4,
        max_dimensions: 2,
      },
    },
  ],
};

const DASHBOARD: Dashboard = {
  id: ID,
  name: "Checkout health",
  description: "",
  widgets: [
    {
      id: "w-spans",
      query: { source: "spans", measures: [{ measure: "count", aggregation: "sum" }] },
      display: { kind: "stat", title: "Spans" },
      layout: { x: 0, y: 0, w: 3, h: 2 },
    },
  ],
  version: 1,
  created_at: "2026-11-18T09:00:00.000000Z",
  updated_at: "2026-11-18T09:00:00.000000Z",
};

const MCP_SCHEMA: MetricsSchema = {
  sources: [
    ...SCHEMA.sources,
    {
      ...SCHEMA.sources[0],
      source: "mcp_ops",
      measures: [
        {
          id: "mcp.calls",
          label: "MCP calls",
          unit: "count",
          aggregations: ["sum"],
          additive: true,
          tier: "rollup",
        },
      ],
      dimensions: [{ id: "server_name", type: "string", high_cardinality: false }],
    },
  ],
};

const EMPTY_METRICS = {
  series: [],
  granularity: "hour",
  truncated: false,
  source_tier: "rollup",
  as_of: "2026-11-18T10:00:00.000000Z",
  partial_last_bucket: false,
  saturated: false,
  meta: { as_of: "2026-11-18T10:00:00.000000Z", partial: false, consistency: "strong" },
};

const MCP_LABELS = ["Side", "Capture source", "Include caller faults"];

const bodyOf = (init: RequestInit | undefined): unknown => JSON.parse(String(init?.body));
const lastQuery = () => bodyOf(requests(`POST ${BASE}/metrics/query`).at(-1));

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
  const session = sessionInfo({ csrf_token: "csrf-7" });
  setAuth({
    mode: "session",
    session: {
      ...session,
      projects: [sessionProject({ permissions: ["read", "edit_content"] }), session.projects[1]],
    },
  });
});

afterEach(() => {
  fetchMock.mockReset();
  vi.unstubAllGlobals();
});

function renderPage(page: ReactNode) {
  const client = createQueryClient();
  client.setDefaultOptions({ queries: { ...client.getDefaultOptions().queries, retry: false } });
  return render(<QueryClientProvider client={client}>{page}</QueryClientProvider>);
}

function labels(): string[] {
  const components = agent
    .snapshot()
    .filter((entry) => !entry.offPage && entry.component !== "more");
  for (const entry of components) {
    expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
  }
  return components.map((entry) => entry.label ?? "");
}

describe("dashboards for agents", () => {
  test("an agent creates a dashboard from the list: every control has a name", async () => {
    navigation.search = `project=${PROJECT_A}`;
    serve({
      [`GET ${BASE}/dashboards`]: json({
        data: [
          {
            id: "overview",
            builtin_key: "overview",
            name: "Agent overview",
            description: "",
            widget_count: 8,
            version: 1,
            updated_at: null,
          },
        ],
      }),
      [`POST ${BASE}/dashboards`]: json({ ...DASHBOARD, widgets: [] }, 201),
    });
    renderPage(<DashboardList />);
    expect(await screen.findByText("No dashboards yet.")).toBeTruthy();
    const found = labels();
    for (const label of ["New dashboard", "Duplicate Agent overview"]) {
      expect(found, `${label} is missing from the snapshot`).toContain(label);
    }
    const opened = await agent.act({ steps: [{ ref: "New dashboard", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    await screen.findByRole("dialog", { name: "New dashboard" });
    const created = await agent.act({
      steps: [
        { ref: "Name", action: "setValue", args: ["Checkout health"] },
        { ref: "Create", action: "press" },
      ],
    });
    expect(created.ok, created.error?.message).toBe(true);
    await waitFor(() => expect(requests(`POST ${BASE}/dashboards`)).toHaveLength(1));
    const [post] = requests(`POST ${BASE}/dashboards`);
    expect(JSON.parse(String(post?.body))).toEqual({ name: "Checkout health" });
    expect(new Headers(post?.headers).get("x-crucible-csrf")).toBe("csrf-7");
  });

  test("an agent adds a widget, moves another through the layout, and saves with the version", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: json({
        series: [],
        granularity: "hour",
        truncated: false,
        source_tier: "rollup",
        as_of: "2026-11-18T10:00:00.000000Z",
        partial_last_bucket: false,
        saturated: false,
        meta: { as_of: "2026-11-18T10:00:00.000000Z", partial: false, consistency: "strong" },
      }),
      [`PATCH ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, version: 2 }),
    });
    renderPage(<DashboardEditor />);
    expect(await screen.findByText("Stat of Spans")).toBeTruthy();
    const found = labels();
    for (const label of [
      "Name",
      "Description",
      "Add widget",
      "Save",
      "Discard changes",
      "Configure Spans",
      "Delete Spans",
      "Layout of Checkout health",
    ]) {
      expect(found, `${label} is missing from the snapshot`).toContain(label);
    }

    const moved = await agent.act({
      steps: [{ ref: "Layout of Checkout health", action: "moveWidget", args: ["w-spans", 0, 3] }],
    });
    expect(moved.ok, moved.error?.message).toBe(true);
    const opened = await agent.act({ steps: [{ ref: "Add widget", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    await screen.findByRole("dialog", { name: "Add a widget" });
    await screen.findByText("Group by");
    const sheet = labels();
    for (const label of ["Title", "Measure", "Group by", "Buckets", "Apply", "Cancel"]) {
      expect(sheet, `${label} is missing from the sheet`).toContain(label);
    }
    const added = await agent.act({
      steps: [
        { ref: "Title", action: "setValue", args: ["Latency"] },
        { ref: "Measure", action: "setValue", args: ["Duration p95"] },
        { ref: "Apply", action: "press" },
      ],
    });
    expect(added.ok, added.error?.message).toBe(true);
    await screen.findByText("Time series of Duration p95");
    const saved = await agent.act({ steps: [{ ref: "Save", action: "press" }] });
    expect(saved.ok, saved.error?.message).toBe(true);
    await waitFor(() => expect(requests(`PATCH ${BASE}/dashboards/${ID}`)).toHaveLength(1));
    const [patch] = requests(`PATCH ${BASE}/dashboards/${ID}`);
    expect(new Headers(patch?.headers).get("if-match")).toBe('"1"');
    const body = JSON.parse(String(patch?.body)) as {
      widgets: { id?: string; query?: unknown; layout: unknown }[];
    };
    expect(body.widgets).toHaveLength(2);
    expect(body.widgets.find((w) => w.id === "w-spans")?.layout).toEqual({
      x: 0,
      y: 3,
      w: 3,
      h: 2,
    });
    const latency = body.widgets.find((w) => w.id === undefined);
    expect(latency?.query).toMatchObject({
      measures: [{ measure: "duration", aggregation: "p95" }],
    });
  });
});

const problem = (status: number, code: string) =>
  new Response(JSON.stringify({ code, status, request_id: "req-reload" }), {
    status,
    headers: { "content-type": "application/problem+json" },
  });

// The server's own words, which never reach the page.
const SERVER_TEXT = "split the values into several `in` conditions joined by `or`";

const refused = (pointer: string, code: string) => () =>
  new Response(
    JSON.stringify({
      code: "validation_failed",
      status: 422,
      title: SERVER_TEXT,
      detail: SERVER_TEXT,
      request_id: "req-refused",
      errors: [{ pointer, code, message: SERVER_TEXT }],
    }),
    { status: 422, headers: { "content-type": "application/problem+json" } },
  );

describe("a save that meets someone else's change", () => {
  test("a reload of their version that fails says so, instead of doing nothing", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    let reads = 0;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: () => {
        reads += 1;
        return reads === 1 ? json(DASHBOARD)() : problem(503, "control_plane_unavailable");
      },
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
      [`PATCH ${BASE}/dashboards/${ID}`]: () => problem(412, "precondition_failed"),
    });
    renderPage(<DashboardEditor />);
    await screen.findByText("Stat of Spans");
    const edited = await agent.act({
      steps: [
        { ref: "Name", action: "setValue", args: ["Checkout health EU"] },
        { ref: "Save", action: "press" },
      ],
    });
    expect(edited.ok, edited.error?.message).toBe(true);
    expect(
      await screen.findByText("Someone changed this dashboard since you opened it."),
    ).toBeTruthy();
    const reload = await agent.act({ steps: [{ ref: "Load their version", action: "press" }] });
    expect(reload.ok, reload.error?.message).toBe(true);
    expect(await screen.findByText("Crucible can't reach its database.")).toBeTruthy();
    expect(screen.getByText("req-reload")).toBeTruthy();
  });

  test("a blank name says so under the field, and Save waits for one", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
    });
    renderPage(<DashboardEditor />);
    await screen.findByText("Stat of Spans");
    const cleared = await agent.act({ steps: [{ ref: "Name", action: "setValue", args: [""] }] });
    expect(cleared.ok, cleared.error?.message).toBe(true);
    const name = screen.getByRole("textbox", { name: "Name" });
    await waitFor(() => expect(name.getAttribute("aria-invalid")).toBe("true"));
    const message = screen.getByText("Enter a name for the dashboard.");
    expect(name.getAttribute("aria-describedby")?.split(" ")).toContain(message.id);
    expect(screen.getByRole("button", { name: "Save" }).hasAttribute("disabled")).toBe(true);
  });
});

describe("an MCP widget in the editor", () => {
  test("reads the side and capture source chosen in the sheet, which shows them only for MCP calls", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(MCP_SCHEMA),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
      [`PATCH ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, version: 2 }),
    });
    renderPage(<DashboardEditor />);
    expect(await screen.findByText("Stat of Spans")).toBeTruthy();
    const opened = await agent.act({ steps: [{ ref: "Add widget", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    await screen.findByRole("dialog", { name: "Add a widget" });
    await screen.findByText("Group by");
    for (const label of MCP_LABELS) {
      expect(labels(), `${label} shows for agent spans`).not.toContain(label);
    }

    const chosen = await agent.act({
      steps: [
        { ref: "Title", action: "setValue", args: ["Tool errors"] },
        { ref: "Data", action: "setValue", args: ["MCP operations"] },
      ],
    });
    expect(chosen.ok, chosen.error?.message).toBe(true);
    await screen.findByText("Capture source");
    const sheet = labels();
    for (const label of MCP_LABELS) {
      expect(sheet, `${label} is missing from the sheet`).toContain(label);
    }
    const scoped = await agent.act({
      steps: [
        { ref: "Side", action: "setValue", args: ["Client side"] },
        { ref: "Capture source", action: "setValue", args: ["Proxy"] },
        { ref: "Include caller faults", action: "setChecked", args: [true] },
      ],
    });
    expect(scoped.ok, scoped.error?.message).toBe(true);
    await waitFor(() =>
      expect(lastQuery()).toMatchObject({
        source: "mcp_ops",
        side: "client",
        capture_source: "proxy",
        include_caller_faults: true,
      }),
    );

    // Agent spans take none of the three, and the sheet keeps the choices for MCP calls meanwhile.
    const spans = await agent.act({
      steps: [
        { ref: "Data", action: "setValue", args: ["Agent spans"] },
        { ref: "Measure", action: "setValue", args: ["Duration p95"] },
      ],
    });
    expect(spans.ok, spans.error?.message).toBe(true);
    await waitFor(() => expect(screen.queryByText("Capture source")).toBeNull());
    await waitFor(() =>
      expect(lastQuery()).toMatchObject({
        source: "spans",
        measures: [{ measure: "duration", aggregation: "p95" }],
      }),
    );
    for (const member of ["side", "capture_source", "include_caller_faults"]) {
      expect(lastQuery()).not.toHaveProperty(member);
    }

    const saved = await agent.act({
      steps: [
        { ref: "Data", action: "setValue", args: ["MCP operations"] },
        { ref: "Apply", action: "press" },
        { ref: "Save", action: "press" },
      ],
    });
    expect(saved.ok, saved.error?.message).toBe(true);
    await waitFor(() => expect(requests(`PATCH ${BASE}/dashboards/${ID}`)).toHaveLength(1));
    const [patch] = requests(`PATCH ${BASE}/dashboards/${ID}`);
    const body = bodyOf(patch) as { widgets: { id?: string; query?: unknown }[] };
    expect(body.widgets.find((w) => w.id === undefined)?.query).toEqual({
      source: "mcp_ops",
      measures: [{ measure: "mcp.calls", aggregation: "sum" }],
      side: "client",
      capture_source: "proxy",
      include_caller_faults: true,
    });
    expect(body.widgets.find((w) => w.id === "w-spans")?.query).toEqual(
      DASHBOARD.widgets[0]?.query,
    );
  });
});

describe("a widget's filters and chart form in the editor", () => {
  test("an agent filters the widget's data and draws it as areas", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    const spans = SCHEMA.sources[0] as MetricsSchema["sources"][number];
    const filtered: MetricsSchema = {
      sources: [
        {
          ...spans,
          filter_fields: [
            { field: "environment", operator: "in" },
            { field: "level", operator: "in" },
          ],
        },
      ],
    };
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(filtered),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
      [`PATCH ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, version: 2 }),
    });
    renderPage(<DashboardEditor />);
    expect(await screen.findByText("Stat of Spans")).toBeTruthy();
    const opened = await agent.act({ steps: [{ ref: "Add widget", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    await screen.findByRole("dialog", { name: "Add a widget" });
    await screen.findByText("Filter by");
    expect(labels()).toEqual(expect.arrayContaining(["Filter by", "Match", "Add filter"]));

    const built = await agent.act({
      steps: [
        { ref: "Title", action: "setValue", args: ["Errors outside staging"] },
        { ref: "Filter by", action: "setValue", args: ["Level"] },
        { ref: "Value", action: "setValue", args: ["error"] },
        { ref: "Add filter", action: "press" },
        { ref: "Draw as", action: "setValue", args: ["Areas"] },
      ],
    });
    expect(built.ok, built.error?.message).toBe(true);
    await screen.findByRole("button", { name: "Remove filter Level is error" });
    await waitFor(() =>
      expect(lastQuery()).toMatchObject({ filter: { in: { field: "level", values: ["error"] } } }),
    );

    // A second condition joins the first under `and`, and removing a chip drops its condition.
    const more = await agent.act({
      steps: [
        { ref: "Filter by", action: "setValue", args: ["Level"] },
        { ref: "Match", action: "setValue", args: ["is not"] },
        { ref: "Value", action: "setValue", args: ["debug"] },
        { ref: "Add filter", action: "press" },
      ],
    });
    expect(more.ok, more.error?.message).toBe(true);
    await waitFor(() =>
      expect(lastQuery()).toMatchObject({
        filter: {
          and: [
            { in: { field: "level", values: ["error"] } },
            { not: { in: { field: "level", values: ["debug"] } } },
          ],
        },
      }),
    );

    const saved = await agent.act({
      steps: [
        { ref: "Apply", action: "press" },
        { ref: "Save", action: "press" },
      ],
    });
    expect(saved.ok, saved.error?.message).toBe(true);
    await waitFor(() => expect(requests(`PATCH ${BASE}/dashboards/${ID}`)).toHaveLength(1));
    const [patch] = requests(`PATCH ${BASE}/dashboards/${ID}`);
    const body = bodyOf(patch) as {
      widgets: { id?: string; query?: { filter?: unknown }; display: { chart?: string } }[];
    };
    const added = body.widgets.find((w) => w.id === undefined);
    expect(added?.display.chart).toBe("area");
    expect(added?.query?.filter).toEqual({
      and: [
        { in: { field: "level", values: ["error"] } },
        { not: { in: { field: "level", values: ["debug"] } } },
      ],
    });
  });

  test("a filter the sheet can't show is kept as it is, and can be removed", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    const spans = SCHEMA.sources[0] as MetricsSchema["sources"][number];
    const either = {
      or: [
        { in: { field: "level", values: ["error"] } },
        { in: { field: "environment", values: ["prod"] } },
      ],
    };
    const widget = {
      ...(DASHBOARD.widgets[0] as Dashboard["widgets"][number]),
      query: {
        source: "spans",
        measures: [{ measure: "count", aggregation: "sum" }],
        filter: either,
      },
    };
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, widgets: [widget] }),
      [`GET ${BASE}/metrics/schema`]: json({
        sources: [{ ...spans, filter_fields: [{ field: "level", operator: "in" }] }],
      }),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
    });
    renderPage(<DashboardEditor />);
    expect(await screen.findByText("Stat of Spans")).toBeTruthy();
    const opened = await agent.act({ steps: [{ ref: "Configure Spans", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    expect(
      await screen.findByText(/combines conditions in a way the sheet can't show/),
    ).toBeTruthy();
    await waitFor(() => expect(lastQuery()).toMatchObject({ filter: either }));
    const removed = await agent.act({ steps: [{ ref: "Remove the filter", action: "press" }] });
    expect(removed.ok, removed.error?.message).toBe(true);
    await waitFor(() => expect(lastQuery()).not.toHaveProperty("filter"));
    expect(screen.getByText("Filter by")).toBeTruthy();
  });
});

describe("the MCP starter", () => {
  test("reads the server side, and its error rate reads as a percentage", async () => {
    const mcpSchema: MetricsSchema = {
      sources: [
        ...SCHEMA.sources,
        {
          ...SCHEMA.sources[0],
          source: "mcp_ops",
          measures: [
            {
              id: "mcp.error_rate",
              label: "MCP error rate",
              unit: "ppm",
              aggregations: ["rate"],
              additive: false,
              tier: "rollup",
            },
          ],
          dimensions: [{ id: "server_name", type: "string", high_cardinality: false }],
        },
      ],
    };
    const starter: Dashboard = {
      ...DASHBOARD,
      id: "mcp",
      name: "MCP servers",
      builtin_key: "mcp",
      widgets: [
        {
          id: "error-rate",
          query: {
            source: "mcp_ops",
            measures: [{ measure: "mcp.error_rate", aggregation: "rate" }],
            side: "server",
          },
          display: { kind: "stat", title: "Error rate" },
          layout: { x: 0, y: 0, w: 4, h: 2 },
        },
      ],
    };
    navigation.search = `project=${PROJECT_A}&id=mcp`;
    serve({
      [`GET ${BASE}/dashboards/mcp`]: json(starter),
      [`GET ${BASE}/metrics/schema`]: json(mcpSchema),
      [`POST ${BASE}/metrics/query`]: json({
        series: [
          {
            measure: "mcp.error_rate",
            aggregation: "rate",
            unit: "ppm",
            key: [],
            other: false,
            points: [{ bucket: "2026-11-18T09:00:00.000000Z", value: 50_000 }],
          },
        ],
        granularity: "hour",
        truncated: false,
        source_tier: "rollup",
        as_of: "2026-11-18T10:00:00.000000Z",
        partial_last_bucket: false,
        saturated: false,
        meta: { as_of: "2026-11-18T10:00:00.000000Z", partial: false, consistency: "strong" },
      }),
    });
    renderPage(<DashboardView />);
    expect(await screen.findByText("5%")).toBeTruthy();
    const [post] = requests(`POST ${BASE}/metrics/query`);
    expect(JSON.parse(String(post?.body))).toMatchObject({
      source: "mcp_ops",
      side: "server",
      measures: [{ measure: "mcp.error_rate", aggregation: "rate" }],
    });
  });
});

function signInWith(permissions: string[]) {
  const session = sessionInfo({ csrf_token: "csrf-7" });
  setAuth({
    mode: "session",
    session: { ...session, projects: [sessionProject({ permissions }), session.projects[1]] },
  });
}

async function renameAndSave() {
  await screen.findByText("Stat of Spans");
  const saved = await agent.act({
    steps: [
      { ref: "Name", action: "setValue", args: ["Checkout health EU"] },
      { ref: "Save", action: "press" },
    ],
  });
  expect(saved.ok, saved.error?.message).toBe(true);
}

const EDITOR = ["read", "edit_content"];

describe("a widget whose filter the server refuses to run", () => {
  test.each([
    {
      code: "too_many_values",
      who: "an editor",
      permissions: EDITOR,
      title: "This widget's filter has too many values.",
      detail:
        "A condition of its filter holds more than 512 values. Edit the widget to remove some, then it runs again.",
      link: true,
    },
    {
      code: "too_many_values",
      who: "a viewer",
      permissions: ["read"],
      title: "This widget's filter has too many values.",
      detail:
        "A condition of its filter holds more than 512 values. Ask someone who can edit this dashboard to remove some.",
      link: false,
    },
    {
      code: "invalid_value",
      who: "an editor",
      permissions: EDITOR,
      title: "This widget's filter isn't valid.",
      detail: "Edit the widget to fix its filter.",
      link: true,
    },
    {
      code: "invalid_value",
      who: "a viewer",
      permissions: ["read"],
      title: "This widget's filter isn't valid.",
      detail: "Ask someone who can edit this dashboard to fix its filter.",
      link: false,
    },
  ])("$code tells $who what to do", async ({ code, permissions, title, detail, link }) => {
    signInWith(permissions);
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: refused("/filter", code),
    });
    renderPage(<DashboardView />);
    expect(await screen.findByText(title)).toBeTruthy();
    expect(screen.getByText(detail)).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Edit widget" }) !== null).toBe(link);
    expect(document.body.textContent).not.toContain(SERVER_TEXT);
  });

  test("the sheet's preview speaks to the person editing the widget, with no link to the editor", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: refused("/filter", "too_many_values"),
    });
    renderPage(<DashboardEditor />);
    await screen.findByText("Stat of Spans");
    const opened = await agent.act({ steps: [{ ref: "Configure Spans", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    const sheet = await screen.findByRole("dialog", { name: "Configure the widget" });
    expect(
      await within(sheet).findByText("This widget's filter has too many values."),
    ).toBeTruthy();
    expect(
      within(sheet).getByText(
        "A condition of its filter holds more than 512 values. Edit the widget to remove some, then it runs again.",
      ),
    ).toBeTruthy();
    expect(within(sheet).queryByRole("link", { name: "Edit widget" })).toBeNull();
  });
});

describe("a dashboard refused for a filter condition over 512 values", () => {
  // Stored first but placed below Spans, so a save sends it second.
  const latency: Dashboard["widgets"][number] = {
    id: "w-latency",
    query: {
      source: "spans",
      measures: [{ measure: "duration", aggregation: "p95" }],
      dimensions: ["model"],
    },
    display: { kind: "timeseries", title: "Latency by model", chart: "line" },
    layout: { x: 0, y: 3, w: 6, h: 3 },
  };

  test.each([
    {
      title: "Latency by model",
      named: "“Latency by model” has a filter condition with more than 512 values.",
    },
    { title: "", named: "Widget 2 has a filter condition with more than 512 values." },
  ])("a refused save names the widget it sent: $named", async ({ title, named }) => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    const widgets = [{ ...latency, display: { ...latency.display, title } }, ...DASHBOARD.widgets];
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, widgets }),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`PATCH ${BASE}/dashboards/${ID}`]: refused("/widgets/1/query/filter", "too_many_values"),
    });
    renderPage(<DashboardEditor />);
    await renameAndSave();
    expect(await screen.findByText(named)).toBeTruthy();
    expect(screen.getByText("Remove values from that condition, then save again.")).toBeTruthy();
    expect(document.body.textContent).not.toContain(SERVER_TEXT);
    const [patch] = requests(`PATCH ${BASE}/dashboards/${ID}`);
    const sent = bodyOf(patch) as { widgets: { id?: string }[] };
    expect(sent.widgets.map((w) => w.id)).toEqual(["w-spans", "w-latency"]);
  });

  test("any other refused save keeps the general words", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`PATCH ${BASE}/dashboards/${ID}`]: refused("/widgets/0/layout", "invalid"),
    });
    renderPage(<DashboardEditor />);
    await renameAndSave();
    expect(await screen.findByText("Some fields need attention.")).toBeTruthy();
    expect(screen.getByText("Check what you entered, then try again.")).toBeTruthy();
  });

  const starter: Dashboard = {
    ...DASHBOARD,
    id: "overview",
    builtin_key: "overview",
    name: "Agent overview",
    created_at: null,
    updated_at: null,
  };

  // The list and a starter's editor page offer Duplicate only on starters, which the server never refuses
  // this way; they are refused here to show the words are the same wherever the button is.
  test.each([
    { where: "the dashboard list", page: <DashboardList />, id: "overview" },
    { where: "a dashboard's page", page: <DashboardView />, id: ID },
    { where: "a starter's editor page", page: <DashboardEditor />, id: "overview" },
  ])("a refused duplicate on $where says which change lets it through", async ({ page, id }) => {
    navigation.search = `project=${PROJECT_A}&id=${id}`;
    serve({
      [`GET ${BASE}/dashboards`]: json({
        data: [
          {
            id: starter.id,
            builtin_key: starter.builtin_key,
            name: starter.name,
            description: starter.description,
            widget_count: starter.widgets.length,
            version: starter.version,
            updated_at: null,
          },
        ],
      }),
      [`GET ${BASE}/dashboards/${ID}`]: json(DASHBOARD),
      [`GET ${BASE}/dashboards/overview`]: json(starter),
      [`GET ${BASE}/metrics/schema`]: json(SCHEMA),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
      [`POST ${BASE}/dashboards/${id}/duplicate`]: refused(
        "/widgets/0/query/filter",
        "too_many_values",
      ),
    });
    renderPage(page);
    const name = id === ID ? DASHBOARD.name : starter.name;
    await screen.findByRole("button", { name: `Duplicate ${name}` });
    const pressed = await agent.act({ steps: [{ ref: `Duplicate ${name}`, action: "press" }] });
    expect(pressed.ok, pressed.error?.message).toBe(true);
    expect(await screen.findByText("This dashboard can't be duplicated.")).toBeTruthy();
    expect(
      screen.getByText(
        "One of its widgets has a filter condition with more than 512 values. Remove values from that condition, then duplicate the dashboard again.",
      ),
    ).toBeTruthy();
    expect(document.body.textContent).not.toContain(SERVER_TEXT);
  });

  test("the sheet adds no value past 512 in one condition, and says to remove one first", async () => {
    navigation.search = `project=${PROJECT_A}&id=${ID}`;
    const spans = SCHEMA.sources[0] as MetricsSchema["sources"][number];
    const values = Array.from({ length: 512 }, (_, i) => `v${i}`);
    const widget = {
      ...(DASHBOARD.widgets[0] as Dashboard["widgets"][number]),
      query: {
        source: "spans",
        measures: [{ measure: "count", aggregation: "sum" }],
        filter: { in: { field: "level", values } },
      },
    };
    serve({
      [`GET ${BASE}/dashboards/${ID}`]: json({ ...DASHBOARD, widgets: [widget] }),
      [`GET ${BASE}/metrics/schema`]: json({
        sources: [{ ...spans, filter_fields: [{ field: "level", operator: "in" }] }],
      }),
      [`POST ${BASE}/metrics/query`]: json(EMPTY_METRICS),
    });
    renderPage(<DashboardEditor />);
    await screen.findByText("Stat of Spans");
    const opened = await agent.act({ steps: [{ ref: "Configure Spans", action: "press" }] });
    expect(opened.ok, opened.error?.message).toBe(true);
    await screen.findByText("Filter by");
    const full = "A condition holds at most 512 values. Remove one before you add another.";
    const added = await agent.act({
      steps: [
        { ref: "Value", action: "setValue", args: ["error"] },
        { ref: "Add filter", action: "press" },
      ],
    });
    expect(added.ok, added.error?.message).toBe(true);
    expect(await screen.findByText(full)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove filter Level is error" })).toBeNull();

    // Once a value is removed the message goes, and the value the person chose joins the condition.
    const removed = await agent.act({
      steps: [{ ref: "Remove filter Level is v0", action: "press" }],
    });
    expect(removed.ok, removed.error?.message).toBe(true);
    await waitFor(() => expect(screen.queryByText(full)).toBeNull());
    const again = await agent.act({ steps: [{ ref: "Add filter", action: "press" }] });
    expect(again.ok, again.error?.message).toBe(true);
    expect(
      await screen.findByRole("button", { name: "Remove filter Level is error" }),
    ).toBeTruthy();
  });
});
