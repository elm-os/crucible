import type { Page, Request } from "@playwright/test";
import type { OrgMember } from "../src/api/generated/OrgMember";
import type { Project } from "../src/api/generated/Project";
import type { ProjectMember } from "../src/api/generated/ProjectMember";
import type { ProjectMemberAdd } from "../src/api/generated/ProjectMemberAdd";
import {
  type Api,
  CSRF,
  capture,
  expect,
  expectAccessible,
  expectNoPageScrollX,
  json,
  PROJECT,
  PROJECT_B,
  PROJECTS_PATH,
  problem,
  type Reply,
  SERVER_TEXT,
  SIGN_IN_CHECK,
  sessionInfo,
  signedIn,
  test,
} from "./fixtures";

const URL = `/settings/project/?project=${PROJECT}`;
const PROJECT_PATH = new RegExp(`/api/v1/projects/${PROJECT}$`);
const MEMBERS_PATH = new RegExp(`/api/v1/projects/${PROJECT}/members$`);
const GRACE_PATH = new RegExp(`/api/v1/projects/${PROJECT}/members/u-2$`);
const ORG_MEMBERS_PATH = /\/api\/v1\/org\/members$/;

function project(fields: Partial<Project> = {}): Project {
  return { id: PROJECT, name: "Checkout", slug: "checkout", role: "admin", version: 3, ...fields };
}

const SEARCH = project({
  id: PROJECT_B,
  name: "Search",
  slug: "search",
  role: "viewer",
  version: 1,
});

// Answers each rename with `reply` and keeps the request.
function onRename(api: Api, reply: Reply): Request[] {
  const patches: Request[] = [];
  api.on(PROJECT_PATH, (route) => {
    patches.push(route.request());
    return route.fulfill(reply);
  });
  return patches;
}

const details = (page: Page) => page.getByRole("region", { name: "Project details" });
const projectMenu = (page: Page) =>
  page.getByRole("banner").getByRole("combobox", { name: "Project" });

// The project page lists the project's members for its admins: nobody is added unless a test says so.
const noMembers = async ({ api }: { api: Api }) => api.on(MEMBERS_PATH, json({ data: [] }));

test.describe("settings: project", () => {
  test.beforeEach(noMembers);

  test("loading, then success: the name, slug and id, the id copied, and where the related settings are", async ({
    page,
    context,
    api,
  }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    signedIn(api);
    const release = api.hold(PROJECTS_PATH, json({ data: [project(), SEARCH] }));
    await page.goto(URL);
    const region = details(page);
    await expect(region).toHaveAttribute("aria-busy", "true");
    await expect(region.getByRole("status")).toHaveText("Loading project details");
    await expectAccessible(page, "project details loading");
    release();

    await expect(region.getByLabel("Project name")).toHaveValue("Checkout");
    await expect(region.getByText("checkout", { exact: true })).toBeVisible();
    await expect(region.getByText(PROJECT, { exact: true })).toBeVisible();
    await expect(region.getByRole("button", { name: "Rename" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
    await expect(
      page.getByRole("navigation", { name: "Settings" }).getByRole("link", { name: "Project" }),
    ).toHaveAttribute("aria-current", "page");
    const related = page.getByRole("region", { name: "Related settings" });
    await expect(related.getByRole("link", { name: "Retention" })).toHaveAttribute(
      "href",
      new RegExp(`^/settings/retention/?\\?project=${PROJECT}$`),
    );
    await expect(related).toContainText(
      "Organization owners and admins delete a whole project in the REST API, with DELETE /api/v1/projects/{project_id}.",
    );
    await expectAccessible(page, "project details success");

    await region.getByRole("button", { name: "Copy id" }).click();
    await expect(region.getByText("Copied.")).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(PROJECT);
  });

  test("rename: Enter sends the name with If-Match and the CSRF token, and the project menu shows it", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(PROJECTS_PATH, json({ data: [project(), SEARCH] }));
    const patches = onRename(api, json(project({ name: "Payments", version: 4 })));
    await page.goto(URL);
    const name = details(page).getByLabel("Project name");
    await name.fill("Payments");
    await name.press("Enter");
    await expect(
      details(page).getByText("Renamed. The project menu shows the new name."),
    ).toBeVisible();
    await expect(projectMenu(page)).toHaveText("Payments");
    await expect(name).toHaveValue("Payments");
    expect(patches).toHaveLength(1);
    expect(patches[0]?.method()).toBe("PATCH");
    expect(patches[0]?.headers()["if-match"]).toBe('"3"');
    expect(patches[0]?.headers()["x-crucible-csrf"]).toBe(CSRF);
    expect(patches[0]?.postDataJSON()).toEqual({ name: "Payments" });
    await expectAccessible(page, "project renamed");
  });

  test("a rename after someone else's reloads the project and says so", async ({ page, api }) => {
    signedIn(api);
    let stored = [project(), SEARCH];
    api.on(PROJECTS_PATH, (route) => route.fulfill(json({ data: stored })));
    api.on(PROJECT_PATH, (route) => {
      stored = [project({ name: "Checkout EU", version: 4 }), SEARCH];
      return route.fulfill(problem(412, "precondition_failed", "req-stale"));
    });
    await page.goto(URL);
    const region = details(page);
    await region.getByLabel("Project name").fill("Payments");
    await region.getByRole("button", { name: "Rename" }).click();

    const alert = region.getByRole("alert");
    await expect(alert).toContainText("Someone renamed this project since the page loaded.");
    await expect(alert).not.toContainText("req-stale");
    await expect(region.getByLabel("Project name")).toHaveValue("Checkout EU");
    await expect(projectMenu(page)).toHaveText("Checkout EU");
    await expect(page.getByText(SERVER_TEXT)).toHaveCount(0);
    await expectAccessible(page, "project renamed elsewhere");
  });

  test("a rename made in another session reaches the project menu once the page reads it", async ({
    page,
    api,
  }) => {
    signedIn(api);
    const release = api.hold(
      PROJECTS_PATH,
      json({ data: [project({ name: "Checkout EU", version: 4 }), SEARCH] }),
    );
    await page.goto(URL);
    await expect(projectMenu(page)).toHaveText("Checkout");
    release();
    await expect(details(page).getByLabel("Project name")).toHaveValue("Checkout EU");
    await expect(projectMenu(page)).toHaveText("Checkout EU");
    await projectMenu(page).click();
    await expect(page.getByRole("option")).toHaveText(["Checkout EU", "Search"]);
    await page.keyboard.press("Escape");
    await expectAccessible(page, "project renamed in another session");
  });

  test("a blank name is refused before sending, and a name the server refuses is marked", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(PROJECTS_PATH, json({ data: [project()] }));
    const patches = onRename(api, {
      status: 422,
      contentType: "application/problem+json",
      body: JSON.stringify({
        code: "validation_failed",
        status: 422,
        title: SERVER_TEXT,
        detail: SERVER_TEXT,
        request_id: "req-name",
        errors: [{ pointer: "/name", code: "invalid", message: SERVER_TEXT }],
      }),
    });
    await page.goto(URL);
    const region = details(page);
    const name = region.getByLabel("Project name");
    await name.fill("   ");
    await region.getByRole("button", { name: "Rename" }).click();
    await expect(region.getByText("Enter a name for the project.")).toBeVisible();
    expect(patches).toHaveLength(0);

    await name.fill("Payments");
    await region.getByRole("button", { name: "Rename" }).click();
    await expect(name).toHaveAttribute("aria-invalid", "true");
    await expect(region.getByText("Use 1 to 200 characters.")).toBeVisible();
    await expect(region.getByRole("alert")).not.toContainText("req-name");
    await expect(page.getByText(SERVER_TEXT)).toHaveCount(0);
    await expectAccessible(page, "project name refused");
  });

  test("read-only: a viewer sees the details and who renames the project, without the control", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(PROJECTS_PATH, json({ data: [project(), SEARCH] }));
    await page.goto(`/settings/project/?project=${PROJECT_B}`);
    const region = details(page);
    await expect(
      region.getByText("Only project admins rename a project. Ask an admin of Search."),
    ).toBeVisible();
    await expect(region.getByText("search", { exact: true })).toBeVisible();
    await expect(region.getByLabel("Project name")).toHaveCount(0);
    await expect(region.getByRole("button", { name: "Rename" })).toHaveCount(0);
    await expectAccessible(page, "project details read-only");
  });

  test("error: a failed list says so in its section, and the retry reads it again", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(PROJECTS_PATH, problem(503, "control_plane_unavailable", "req-projects"));
    await page.goto(URL);
    const region = details(page);
    await expect(region.getByText("This section couldn't load.")).toBeVisible({ timeout: 10_000 });
    await expect(region.getByText("req-projects")).toBeVisible();
    await expect(page.getByText(SERVER_TEXT)).toHaveCount(0);
    await expect(
      page
        .getByRole("region", { name: "Related settings" })
        .getByRole("link", { name: "Retention" }),
    ).toBeVisible();
    await expectAccessible(page, "project details error");

    api.on(PROJECTS_PATH, json({ data: [project()] }));
    await region.getByRole("button", { name: "Retry project details" }).click();
    await expect(region.getByLabel("Project name")).toHaveValue("Checkout");
  });

  test("empty: an organization without projects points to New project, and asks for no list", async ({
    page,
    api,
  }) => {
    signedIn(api, sessionInfo({ projects: [] }));
    await page.goto("/settings/project/");
    await expect(page.getByText("This organization has no projects.")).toBeVisible();
    await expect(page.getByRole("button", { name: "New project" })).toBeVisible();
    expect(api.count(PROJECTS_PATH)).toBe(0);
    await expectAccessible(page, "project details empty");
  });

  test("without a control plane the page says which setting turns it on, and asks for nothing", async ({
    page,
    api,
  }) => {
    await page.goto(URL);
    await expect(page.getByText("Project settings need a control plane.")).toBeVisible();
    await expect(page.getByText(/CRUCIBLE_POSTGRES_URL/)).toBeVisible();
    expect(api.calls).toEqual([SIGN_IN_CHECK]);
    await expectAccessible(page, "project settings without a control plane");
  });
});

// The phone project runs only phone.spec.ts, so this surface sets the phone viewport itself.
test.describe("settings: project at 390 px", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true });
  test.beforeEach(noMembers);

  test("a long slug, the id and the routes wrap, and the page never scrolls sideways", async ({
    page,
    api,
  }) => {
    signedIn(api);
    // The longest slug, with no hyphen for a line to break at.
    const slug = "payments".repeat(8);
    api.on(PROJECTS_PATH, json({ data: [project({ slug })] }));
    await page.goto(URL);
    await expect(details(page).getByText(slug, { exact: true })).toBeVisible();
    await expect(details(page).getByText(PROJECT, { exact: true })).toBeVisible();
    await expectNoPageScrollX(page);
    await expectAccessible(page, "project details on a phone");
  });

  test("the members table scrolls inside its frame", async ({ page, api }) => {
    signedIn(api);
    api.on(
      MEMBERS_PATH,
      json({ data: [projectMember({ email: "grace.brewster.murray.hopper@example.com" })] }),
    );
    await page.goto(URL);
    await expect(
      members(page).getByRole("cell", { name: "grace.brewster.murray.hopper@example.com" }),
    ).toBeVisible();
    await expectNoPageScrollX(page);
    await expectAccessible(page, "project members on a phone");
  });
});

function projectMember(fields: Partial<ProjectMember> = {}): ProjectMember {
  return {
    user_id: "u-2",
    email: "grace@example.com",
    name: "Grace Hopper",
    role: "member",
    ...fields,
  };
}

const MARGARET = projectMember({
  user_id: "u-6",
  email: "margaret@example.com",
  name: "Margaret Hamilton",
  role: "viewer",
});

function orgMember(fields: Partial<OrgMember>): OrgMember {
  return { role: "member", status: "active", user_id: "", email: "", name: "", ...fields };
}

// The owner and the admin are admins of every project, so the picker leaves them out.
const ORG: OrgMember[] = [
  orgMember({
    user_id: sessionInfo().user.id,
    email: "ada@example.com",
    name: "Ada Lovelace",
    role: "owner",
  }),
  orgMember({
    user_id: "u-3",
    email: "edsger@example.com",
    name: "Edsger Dijkstra",
    role: "admin",
  }),
  orgMember({ user_id: "u-4", email: "barbara@example.com", name: "Barbara Liskov" }),
  orgMember({ user_id: "u-5", email: "alan@example.com", name: "Alan Turing", role: "viewer" }),
];

const members = (page: Page) => page.getByRole("region", { name: "Members" });

test.describe("settings: project members", () => {
  test("loading, then empty; Add member adds someone with the chosen role, and the list shows them", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(ORG_MEMBERS_PATH, json({ data: ORG }));
    const release = api.hold(MEMBERS_PATH, json({ data: [] }));
    await page.goto(URL);
    const region = members(page);
    await expect(region).toHaveAttribute("aria-busy", "true");
    await expect(region.getByRole("status")).toHaveText("Loading members");
    release();
    await expect(region.getByText("No one is added to this project.")).toBeVisible();
    await expect(region).toContainText(
      "People added here get the role shown on this project. Organization owners and admins are admins of every project. Who else sees this project depends on Project access in Settings > Organization.",
    );
    await expectAccessible(page, "project members empty");

    let listed: ProjectMember[] = [];
    const posts: Request[] = [];
    api.on(MEMBERS_PATH, (route) => {
      if (route.request().method() !== "POST") return route.fulfill(json({ data: listed }));
      posts.push(route.request());
      const body = route.request().postDataJSON() as ProjectMemberAdd;
      const added = projectMember({
        user_id: body.user_id,
        email: "barbara@example.com",
        name: "Barbara Liskov",
        role: body.role,
      });
      listed = [added];
      return route.fulfill(json(added, 201));
    });
    await region.getByRole("button", { name: "Add member" }).click();
    const dialog = page.getByRole("dialog", { name: "Add a member to Checkout" });
    const person = dialog.getByRole("combobox", { name: "Person" });
    await person.click();
    await expect(page.getByRole("option")).toHaveText([/Barbara Liskov/, /Alan Turing/]);
    await page.getByRole("option", { name: /Barbara Liskov/ }).click();
    await expect(person).toHaveText("Barbara Liskov (barbara@example.com)");
    const role = dialog.getByRole("combobox", { name: "Role", exact: true });
    await expect(role).toHaveText("Member");
    await role.click();
    await page.getByRole("option", { name: "Viewer" }).click();
    await expectAccessible(page, "add project member dialog");
    await dialog.getByRole("button", { name: "Add member" }).click();

    await expect(dialog).toBeHidden();
    await expect(region.getByRole("cell", { name: "Barbara Liskov", exact: true })).toBeVisible();
    await expect(region.getByRole("combobox", { name: "Role for Barbara Liskov" })).toHaveText(
      "Viewer",
    );
    expect(posts[0]?.postDataJSON()).toEqual({ user_id: "u-4", role: "viewer" });
    expect(posts[0]?.headers()["x-crucible-csrf"]).toBe(CSRF);
    await expectAccessible(page, "project members success");
  });

  test("a role change sends the new role with the session's CSRF token", async ({ page, api }) => {
    signedIn(api);
    api.on(MEMBERS_PATH, json({ data: [projectMember()] }));
    const patches = capture(api, GRACE_PATH, json(projectMember({ role: "admin" })));
    await page.goto(URL);
    const role = members(page).getByRole("combobox", { name: "Role for Grace Hopper" });
    await expect(role).toHaveText("Member");
    await role.click();
    await page.getByRole("option", { name: "Admin" }).click();
    await expect(role).toHaveText("Admin");
    expect(patches[0]?.method()).toBe("PATCH");
    expect(patches[0]?.postDataJSON()).toEqual({ role: "admin" });
    expect(patches[0]?.headers()["x-crucible-csrf"]).toBe(CSRF);
  });

  test("remove: Cancel keeps the member; confirming removes them", async ({ page, api }) => {
    signedIn(api);
    api.on(MEMBERS_PATH, json({ data: [projectMember(), MARGARET] }));
    const deletes = capture(api, GRACE_PATH, { status: 204 });
    await page.goto(URL);
    const trigger = members(page).getByRole("button", { name: "Remove Grace Hopper" });
    await trigger.click();
    const dialog = page.getByRole("alertdialog", { name: "Remove Grace Hopper from Checkout?" });
    await expect(dialog).toContainText("They lose the role they have on this project.");
    await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
    await expectAccessible(page, "remove project member dialog");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    await expect(trigger).toBeFocused();
    expect(deletes).toHaveLength(0);

    api.on(MEMBERS_PATH, json({ data: [MARGARET] }));
    await trigger.click();
    await dialog.getByRole("button", { name: "Remove member" }).click();
    await expect(dialog).toBeHidden();
    await expect(
      members(page).getByRole("cell", { name: "Grace Hopper", exact: true }),
    ).toHaveCount(0);
    await expect(
      members(page).getByRole("cell", { name: "Margaret Hamilton", exact: true }),
    ).toBeVisible();
    expect(deletes[0]?.method()).toBe("DELETE");
    expect(deletes[0]?.headers()["x-crucible-csrf"]).toBe(CSRF);
  });

  test("error: a failed members list says so in its section, and its retry reads only that list", async ({
    page,
    api,
  }) => {
    signedIn(api);
    api.on(MEMBERS_PATH, problem(503, "control_plane_unavailable", "req-members"));
    await page.goto(URL);
    const region = members(page);
    await expect(region.getByText("This section couldn't load.")).toBeVisible({ timeout: 10_000 });
    await expect(region.getByText("req-members")).toBeVisible();
    await expect(region.getByRole("button", { name: "Add member" })).toHaveCount(0);
    await expect(details(page).getByLabel("Project name")).toHaveValue("Checkout");
    await expect(page.getByText(SERVER_TEXT)).toHaveCount(0);
    await expectAccessible(page, "project members error");
    const listReads = api.count(PROJECTS_PATH);

    api.on(MEMBERS_PATH, json({ data: [projectMember()] }));
    await region.getByRole("button", { name: "Retry members" }).click();
    await expect(region.getByRole("cell", { name: "Grace Hopper", exact: true })).toBeVisible();
    expect(api.count(PROJECTS_PATH)).toBe(listReads);
  });

  test("a viewer of the project gets no members section, and nothing is asked for", async ({
    page,
    api,
  }) => {
    signedIn(api);
    await page.goto(`/settings/project/?project=${PROJECT_B}`);
    await expect(
      details(page).getByText("Only project admins rename a project. Ask an admin of Search."),
    ).toBeVisible();
    await expect(page.getByRole("region", { name: "Members" })).toHaveCount(0);
    expect(api.calls.filter((call) => call.includes("/members"))).toEqual([]);
  });
});
