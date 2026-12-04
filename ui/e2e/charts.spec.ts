import type { Locator, Route } from "@playwright/test";
import type { Dashboard } from "../src/api/generated/Dashboard";
import type { MetricsSchema } from "../src/api/generated/MetricsSchema";
import { type Api, AS_OF, expect, json, PROJECT, signedIn, test } from "./fixtures";

const ID = "0193a1b2-0000-7000-8000-0000000d0001";
const ONE_PATH = new RegExp(`/projects/${PROJECT}/dashboards/${ID}$`);
const SCHEMA_PATH = new RegExp(`/projects/${PROJECT}/metrics/schema$`);
const QUERY_PATH = new RegExp(`/projects/${PROJECT}/metrics/query$`);
const VIEW_URL = `/dashboard/?project=${PROJECT}&id=${ID}`;
const NOTHING = () => {};

const counts = (id: string, label: string) => ({
  id,
  label,
  unit: "count",
  aggregations: ["sum"],
  additive: true,
  tier: "rollup",
});

const SCHEMA: MetricsSchema = {
  sources: [
    {
      source: "spans",
      measures: [counts("count", "Spans"), counts("error_count", "Errors")],
      dimensions: [],
      filter_fields: [],
      granularities: ["hour"],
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

// A line whose top tick reads 1,000, and narrow bars of hourly counts that are added together two or three
// hours at a time, so their labels outgrow the hourly ones.
const DASHBOARD: Dashboard = {
  id: ID,
  name: "Checkout health",
  description: "Spans and errors per hour.",
  widgets: [
    {
      id: "w-spans",
      query: { source: "spans", measures: [{ measure: "count", aggregation: "sum" }] },
      display: { kind: "timeseries", title: "Spans", chart: "line" },
      layout: { x: 0, y: 0, w: 6, h: 3 },
    },
    {
      id: "w-errors",
      query: { source: "spans", measures: [{ measure: "error_count", aggregation: "sum" }] },
      display: { kind: "timeseries", title: "Errors per bucket", chart: "bar" },
      layout: { x: 6, y: 0, w: 3, h: 3 },
    },
  ],
  version: 1,
  created_at: "2026-11-17T12:00:00.000000Z",
  updated_at: "2026-11-17T12:30:00.000000Z",
};

const HOURS = Array.from({ length: 24 }, (_, i) =>
  new Date(Date.parse("2026-11-16T14:00:00Z") + i * 3_600_000)
    .toISOString()
    .replace(".000Z", ".000000Z"),
);
const PEAK: Record<string, number> = { count: 1_000, error_count: 800 };

// Every hour has a value, and one hour has the measure's peak.
function answer(route: Route) {
  const body = route.request().postDataJSON() as {
    measures: { measure: string; aggregation: string }[];
  };
  const series = body.measures.map((m) => {
    const peak = PEAK[m.measure] ?? 0;
    return {
      measure: m.measure,
      aggregation: m.aggregation,
      unit: "count",
      key: [],
      other: false,
      points: HOURS.map((bucket, i) => ({
        bucket,
        value: i === 18 ? peak : Math.round(peak * (0.4 + (i % 6) * 0.08)),
      })),
    };
  });
  return route.fulfill(
    json({
      series,
      granularity: "hour",
      truncated: false,
      source_tier: "rollup",
      as_of: AS_OF,
      partial_last_bucket: false,
      saturated: false,
      meta: { as_of: AS_OF, partial: false, consistency: "strong" },
    }),
  );
}

// Each y-axis label's box in the plot's own units, and whether it lies inside the plot.
function yLabels(chart: Locator) {
  return chart.locator('svg:has(text[dominant-baseline="middle"])').evaluate((svg: SVGSVGElement) =>
    [...svg.querySelectorAll<SVGTextElement>('text[dominant-baseline="middle"]')].map((label) => {
      const box = label.getBBox();
      return {
        text: label.textContent ?? "",
        left: box.x,
        inside:
          box.x >= 0 &&
          box.y >= 0 &&
          box.x + box.width <= svg.width.baseVal.value &&
          box.y + box.height <= svg.height.baseVal.value,
      };
    }),
  );
}

// Every y-axis label lies inside the chart, and the widest starts at the chart's edge: the gutter is no wider than
// it needs. Polled, as a chart measures its labels again when a web font loads.
async function expectLabelsFit(chart: Locator): Promise<void> {
  await expect
    .poll(
      async () => {
        const labels = await yLabels(chart);
        const widest = Math.min(...labels.map((label) => label.left));
        return [
          ...labels
            .filter((label) => !label.inside)
            .map((label) => `${label.text} starts at x ${label.left.toFixed(2)}`),
          ...(widest >= 1 ? [`the widest label starts at x ${widest.toFixed(2)}`] : []),
        ];
      },
      { message: "y-axis labels that don't fit their gutter" },
    )
    .toEqual([]);
}

function chartsDashboard(api: Api): void {
  signedIn(api);
  api.on(SCHEMA_PATH, json(SCHEMA));
  api.on(ONE_PATH, json(DASHBOARD));
  api.on(QUERY_PATH, answer);
}

for (const viewport of [
  { width: 1280, height: 900 },
  { width: 390, height: 844 },
]) {
  test.describe(`chart: y-axis labels at ${viewport.width} px`, () => {
    test.use({ viewport });

    test.beforeEach(async ({ page, api }) => {
      chartsDashboard(api);
      await page.goto(VIEW_URL);
      await page.evaluate(() => document.fonts.ready.then(() => undefined));
    });

    test("a top tick of 1,000 fits inside the chart, in a gutter no wider than the widest label", async ({
      page,
    }) => {
      const chart = page.getByRole("region", { name: "Spans", exact: true });
      await expect(chart.locator("svg [data-series]")).toHaveCount(1);
      expect((await yLabels(chart)).map((label) => label.text).at(-1)).toBe("1,000");
      await expectLabelsFit(chart);
    });

    test("bars added together fit their larger labels inside the chart", async ({ page }) => {
      const chart = page.getByRole("region", { name: "Errors per bucket", exact: true });
      const bars = chart.locator("svg [data-series] path");
      await expect(bars.first()).toBeVisible();
      expect(await bars.count(), "hours are added together").toBeLessThan(HOURS.length);
      // No hour reaches 800, so a label of 1,000 is a sum.
      expect((await yLabels(chart)).map((label) => label.text)).toContain("1,000");
      await expectLabelsFit(chart);
    });
  });
}

test.describe("chart: y-axis labels and the web font", () => {
  test("labels drawn before the font arrives are measured again once it has", async ({
    page,
    api,
  }) => {
    chartsDashboard(api);
    let release = NOTHING;
    const arrived = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route("**/*.woff2", async (route) => {
      await arrived;
      await route.continue();
    });
    // The fonts are held, so the page's load event waits for them.
    await page.goto(VIEW_URL, { waitUntil: "domcontentloaded" });
    const chart = page.getByRole("region", { name: "Spans", exact: true });
    await expect(chart.locator("svg [data-series]")).toHaveCount(1);
    expect(await page.evaluate(() => document.fonts.status), "drawn before the font").toBe(
      "loading",
    );
    release();
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    await expectLabelsFit(chart);
  });
});
