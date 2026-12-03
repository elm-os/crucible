import type { Request } from "@playwright/test";
import {
  BOUNDS_PATH,
  dataBounds,
  expect,
  expectAccessible,
  json,
  METRICS_PATH,
  measuresOf,
  metrics,
  PROJECT,
  PROJECTS_PATH,
  problem,
  SERVER_TEXT,
  SESSION_PATH,
  sessionInfo,
  signedIn,
  test,
} from "./fixtures";

const TILES = ["Traces", "Error rate", "Latency", "Cost", "Tokens"];
const CHARTS = ["Traces over time", "Spans and errors", "Latency percentiles"];

// Every tile and chart asks for its own measures; this answers each by what it asks for.
function answer(measures: string[]) {
  const values: Record<string, (number | null)[]> = {
    traces: [3, 4],
    count: [9, 11],
    error_count: [1, 1],
    total_cost: [0.25, 0.5],
    total_tokens: [1_000, 2_000],
  };
  return json(
    metrics(
      measures.map((measure, i) =>
        measure === "duration"
          ? {
              measure,
              aggregation: i === 0 ? "p50" : "p95",
              values: [1_500, i === 0 ? 2_500 : 9_000],
            }
          : { measure, values: values[measure] ?? [0, 0] },
      ),
    ),
  );
}

const region = (name: string) => ({ name, exact: true });

// A project with traces and MCP operations, unless a test answers its own data bounds.
test.beforeEach(({ api }) => {
  api.on(BOUNDS_PATH, json(dataBounds({ spans: true, server: true })));
});

test.describe("home: tiles and charts", () => {
  test("loading: every tile and chart holds its place and is announced", async ({ page, api }) => {
    const release = api.hold(METRICS_PATH, json(metrics([])));
    await page.goto(`/home/?project=${PROJECT}`);
    for (const name of [...TILES, ...CHARTS]) {
      await expect(page.getByRole("region", region(name))).toHaveAttribute("aria-busy", "true");
    }
    await expect(
      page.getByRole("status").filter({ hasText: "Loading traces" }).first(),
    ).toBeAttached();
    await expectAccessible(page, "home loading");
    release();
  });

  test("success: tiles show their headlines and charts their series, with a table view", async ({
    page,
    api,
  }) => {
    api.on(METRICS_PATH, (route) => route.fulfill(answer(measuresOf(route))));
    await page.goto(`/home/?project=${PROJECT}`);
    await expect(page.getByRole("region", region("Traces"))).toContainText("7");
    await expect(page.getByRole("region", region("Error rate"))).toContainText("10%");
    await expect(page.getByRole("region", region("Cost"))).toContainText("$0.75");
    await expect(page.getByRole("region", region("Tokens"))).toContainText("3,000");
    await expect(page.getByRole("region", region("Latency"))).toContainText("3 ms p50");
    const latency = page.getByRole("region", region("Latency percentiles"));
    await expect(latency.getByRole("listitem")).toHaveText(["p50", "p95"]);
    // The bucket slider steps the crosshair from the keyboard.
    await latency.getByRole("slider").focus();
    await page.keyboard.press("Home");
    await expect(latency.locator("[data-crosshair]")).toBeAttached();
    await latency.getByRole("button", { name: "View as table" }).click();
    await expect(latency.getByRole("table")).toContainText("9 ms");
    await expectAccessible(page, "home success");
  });

  test("error: one failing tile shows the mapped copy and its retry refetches only it", async ({
    page,
    api,
  }) => {
    let failing = true;
    api.on(METRICS_PATH, (route) => {
      const measures = measuresOf(route);
      if (measures[0] === "total_cost" && failing) {
        return route.fulfill(problem(500, "internal_error", "0193a5b2-cost"));
      }
      return route.fulfill(answer(measures));
    });
    await page.goto(`/home/?project=${PROJECT}`);
    const cost = page.getByRole("region", region("Cost"));
    await expect(cost).toContainText("This section couldn't load.");
    await expect(cost).toContainText("0193a5b2-cost");
    await expect(page.getByText(SERVER_TEXT)).toHaveCount(0);
    await expect(page.getByRole("region", region("Tokens"))).toContainText("3,000");
    await expectAccessible(page, "home with a failing tile");
    failing = false;
    const before = api.count(METRICS_PATH);
    await cost.getByRole("button", { name: "Retry cost" }).click();
    await expect(cost).toContainText("$0.75");
    expect(api.count(METRICS_PATH)).toBe(before + 1);
  });

  test("empty: no data offers the 30-day range; an incomplete answer offers to check again", async ({
    page,
    api,
  }) => {
    api.on(METRICS_PATH, (route) => {
      const measures = measuresOf(route);
      const body = metrics(measures.map((measure) => ({ measure, values: [0, 0] })));
      if (measures[0] === "traces") body.meta.consistency = "lagging";
      return route.fulfill(json(body));
    });
    await page.goto(`/home/?project=${PROJECT}`);
    const cost = page.getByRole("region", region("Cost"));
    await expect(cost).toContainText("No data in the last 24 hours.");
    await expect(page.getByRole("region", region("Traces"))).toContainText("No data to show yet.");
    await expectAccessible(page, "home empty");
    await cost.getByRole("button", { name: "Show last 30 days" }).click();
    await expect(cost).toContainText("No data in the last 30 days.");
  });

  test("a project with no data shows the set-up steps whatever the tiles answer", async ({
    page,
    api,
  }) => {
    api.on(METRICS_PATH, problem(503, "telemetry_store_unavailable"));
    api.on(BOUNDS_PATH, json(dataBounds()));
    await page.goto(`/home/?project=${PROJECT}`);
    const setup = page.getByRole("region", region("Set up"));
    await expect(setup.getByRole("listitem")).toHaveCount(4);
    await expect(setup).toContainText("Send your first trace");
  });
});

test.describe("home: in no project", () => {
  const NEW_ID = "0193a1b2-7c3d-7e4f-8a5b-6c7d8e9f0a3d";

  test("an owner is told the organization has no projects, and New project opens the new project's API keys page", async ({
    page,
    api,
  }) => {
    const empty = sessionInfo({ projects: [] });
    signedIn(api, empty);
    await page.goto("/home/");
    const card = page.getByRole("region", region("Projects"));
    await expect(card).toContainText("This organization has no projects.");
    await expect(card).toContainText("Create one with New project.");
    await expect(page.getByRole("region", region("Traces"))).toHaveCount(0);
    await expectAccessible(page, "home in no project");

    await card.getByRole("button", { name: "New project" }).click();
    const dialog = page.getByRole("dialog", { name: "New project" });
    await dialog.getByLabel("Name", { exact: true }).fill("Payments API");
    const created = {
      id: NEW_ID,
      name: "Payments API",
      slug: "payments-api",
      role: "admin",
      permissions: ["read", "manage"],
    };
    const posts: Request[] = [];
    api.on(PROJECTS_PATH, (route) => {
      if (route.request().method() !== "POST") return route.fulfill(json({ data: [] }));
      posts.push(route.request());
      return route.fulfill(json({ ...created, version: 1 }, 201));
    });
    api.on(SESSION_PATH, json({ ...empty, projects: [created] }));
    api.on(new RegExp(`/api/v1/projects/${NEW_ID}/api-keys$`), json({ data: [] }));
    await dialog.getByRole("button", { name: "Create project" }).click();

    await expect(page).toHaveURL(new RegExp(`/settings/api-keys/?\\?project=${NEW_ID}$`));
    await expect(
      page.getByRole("region", { name: "API keys for Payments API" }).getByText("No API keys yet."),
    ).toBeVisible();
    expect(posts[0]?.postDataJSON()).toEqual({ name: "Payments API", slug: "payments-api" });
    // Home never showed the new project's tiles on the way there.
    expect(api.calls.filter((call) => call.includes(`/projects/${NEW_ID}/metrics`))).toEqual([]);
  });

  test("a member is told to ask an owner or admin, and Home asks for no project data", async ({
    page,
    api,
  }) => {
    const session = sessionInfo({ projects: [] });
    signedIn(api, { ...session, org: { ...session.org, role: "member" } });
    await page.goto("/home/");
    const card = page.getByRole("region", region("Projects"));
    await expect(card).toContainText("You aren't in any project.");
    await expect(card).toContainText("Ask an organization owner or admin to add you to one.");
    await expect(page.getByRole("button", { name: "New project" })).toHaveCount(0);
    expect(api.calls.filter((call) => call.includes("/projects/"))).toEqual([]);
    await expectAccessible(page, "home in no project for a member");
  });
});
