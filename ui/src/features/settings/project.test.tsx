import { QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import { createAgent } from "@ui-sdk/react/agent";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { OrgMember } from "@/api/generated/OrgMember";
import type { OrgRole } from "@/api/generated/OrgRole";
import type { Project } from "@/api/generated/Project";
import type { ProjectMember } from "@/api/generated/ProjectMember";
import type { ProjectMemberAdd } from "@/api/generated/ProjectMemberAdd";
import { createQueryClient } from "@/components/providers";
import { ProjectSwitcher } from "@/components/shell/project-switcher";
import { currentAuth, setAuth } from "@/lib/auth";
import { PROJECT_A, PROJECT_B, sessionInfo } from "@/test/session";
import { ProjectSettings } from "./project";

vi.mock("next/navigation", () => import("@/test/navigation"));

// Steps on controls marked `data-agent-confirm` run only once a person approves.
let approve = false;
const agent = createAgent({ allow: (step) => !step.confirm || approve });
const fetchMock = vi.fn<typeof fetch>();
const SERVER_TEXT = "raw server detail";
const LIST = "/api/v1/projects";
const ONE = `/api/v1/projects/${PROJECT_A}`;
const MEMBERS = `${ONE}/members`;
const ORG_MEMBERS = "/api/v1/org/members";
const SELF = sessionInfo().user.id;

type Handler = (init: RequestInit | undefined) => Response | Promise<Response>;

// A project admin's page also lists the project's members: nobody is added unless a test says so.
function serve(routes: Record<string, Handler>) {
  const all: Record<string, Handler> = { [`GET ${MEMBERS}`]: json({ data: [] }), ...routes };
  fetchMock.mockImplementation(async (input, init) => {
    const route = `${init?.method ?? "GET"} ${String(input)}`;
    const handler = all[route];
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
const problem = (status: number, code: string, pointer?: string) => () =>
  new Response(
    JSON.stringify({
      code,
      status,
      title: SERVER_TEXT,
      detail: SERVER_TEXT,
      request_id: "req-7",
      ...(pointer ? { errors: [{ pointer, code: "invalid", message: SERVER_TEXT }] } : {}),
    }),
    { status, headers: { "content-type": "application/problem+json" } },
  );

const project = (fields: Partial<Project> = {}): Project => ({
  id: PROJECT_A,
  name: "Checkout",
  slug: "checkout",
  role: "admin",
  version: 3,
  ...fields,
});

const SEARCH = project({
  id: PROJECT_B,
  name: "Search",
  slug: "search",
  role: "viewer",
  version: 1,
});

function signIn(fields: { role?: OrgRole; projects?: [] } = {}) {
  const session = sessionInfo({ csrf_token: "csrf-5" });
  setAuth({
    mode: "session",
    session: {
      ...session,
      org: { ...session.org, role: fields.role ?? "owner" },
      projects: fields.projects ?? session.projects,
    },
  });
}

function renderPage(selected = PROJECT_A) {
  window.history.replaceState(null, "", `/settings/project/?project=${selected}`);
  const client = createQueryClient();
  client.setDefaultOptions({ queries: { ...client.getDefaultOptions().queries, retry: false } });
  return render(
    <QueryClientProvider client={client}>
      <ProjectSettings />
    </QueryClientProvider>,
  );
}

async function run(steps: { ref: string; action: string; args?: unknown[] }[]) {
  const result = await act(() => agent.act({ steps }));
  expect(result.ok, result.error?.message).toBe(true);
}

const rename = (name: string) =>
  run([
    { ref: "Project name", action: "setValue", args: [name] },
    { ref: "Rename", action: "press" },
  ]);

const nameField = () => screen.getByLabelText<HTMLInputElement>("Project name");
const sessionName = (id: string) => {
  const auth = currentAuth();
  return auth.mode === "session" ? auth.session.projects.find((row) => row.id === id)?.name : null;
};

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
});

afterEach(() => {
  approve = false;
  fetchMock.mockReset();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(window.navigator, "clipboard");
});

describe("project details", () => {
  test("loading: the details section is busy while the list loads, and the pointers already show", () => {
    signIn();
    fetchMock.mockReturnValue(new Promise<Response>(() => {}));
    renderPage();
    expect(screen.getByRole("region", { name: "Project details" }).getAttribute("aria-busy")).toBe(
      "true",
    );
    expect(screen.getByRole("link", { name: "Retention" })).toBeTruthy();
  });

  test("success: the name, slug and id, the pointers, and every control named for an agent", async () => {
    signIn();
    serve({ [`GET ${LIST}`]: json({ data: [project(), SEARCH] }) });
    renderPage();
    expect(await screen.findByDisplayValue("Checkout")).toBe(nameField());
    expect(screen.getByText("checkout", { selector: "dd" })).toBeTruthy();
    expect(screen.getByText(PROJECT_A, { selector: "span" })).toBeTruthy();
    expect(screen.getByText(`/api/v1/projects/${PROJECT_A}/traces`)).toBeTruthy();
    expect(screen.getByText("crucible export --project checkout")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Retention" }).getAttribute("href")).toBe(
      `/settings/retention?project=${PROJECT_A}`,
    );
    expect(screen.getByText("DELETE /api/v1/projects/{project_id}")).toBeTruthy();
    // Nothing changed yet, so there is nothing to rename.
    expect(screen.getByRole("button", { name: "Rename" }).getAttribute("aria-disabled")).toBe(
      "true",
    );

    const components = agent
      .snapshot()
      .filter((entry) => !entry.offPage && entry.component !== "more");
    for (const entry of components) {
      expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
    }
    const labels = components.map((entry) => entry.label);
    for (const label of ["Project name", "Rename", "Copy id"]) {
      expect(labels, `${label} is missing from the snapshot`).toContain(label);
    }
  });

  test("error: the details say so with a retry that reads the list again", async () => {
    signIn();
    let fail = true;
    serve({
      [`GET ${LIST}`]: () =>
        fail ? problem(503, "control_plane_unavailable")() : json({ data: [project()] })(),
    });
    renderPage();
    const retry = await screen.findByRole("button", { name: "Retry project details" });
    expect(screen.getByText("This section couldn't load.")).toBeTruthy();
    expect(screen.getByText("req-7")).toBeTruthy();
    expect(screen.queryByText(SERVER_TEXT)).toBeNull();
    fail = false;
    await act(async () => retry.click());
    expect(await screen.findByDisplayValue("Checkout")).toBeTruthy();
    expect(requests(`GET ${LIST}`)).toHaveLength(2);
  });

  test("empty: a project the list no longer has says so", async () => {
    signIn();
    serve({ [`GET ${LIST}`]: json({ data: [SEARCH] }) });
    renderPage();
    expect(await screen.findByText("This project isn't available anymore.")).toBeTruthy();
    expect(screen.queryByLabelText("Project name")).toBeNull();
  });

  test.each([
    ["owner", "This organization has no projects."],
    ["member", "You aren't in any project."],
  ] as const)(
    "empty: an org %s with no projects is told what to do, and nothing is requested",
    (role, title) => {
      signIn({ role, projects: [] });
      renderPage();
      expect(screen.getByText(title)).toBeTruthy();
      expect(fetchMock).not.toHaveBeenCalled();
    },
  );

  test("a project outside the session, or a server without a control plane, requests nothing", () => {
    signIn();
    const { unmount } = renderPage("0193a1b2-7c3d-7e4f-8a5b-6c7d8e9f0fff");
    expect(screen.getByText("This project isn't available to you.")).toBeTruthy();
    unmount();
    setAuth({ mode: "keys" });
    renderPage();
    expect(screen.getByText("Project settings need a control plane.")).toBeTruthy();
    expect(screen.getByText(/CRUCIBLE_POSTGRES_URL/)).toBeTruthy();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  test("read-only: a viewer sees the details and who can rename, without the control", async () => {
    signIn();
    serve({ [`GET ${LIST}`]: json({ data: [project(), SEARCH] }) });
    renderPage(PROJECT_B);
    expect(await screen.findByText("Search", { selector: "dd" })).toBeTruthy();
    expect(
      screen.getByText("Only project admins rename a project. Ask an admin of Search."),
    ).toBeTruthy();
    expect(screen.queryByLabelText("Project name")).toBeNull();
    expect(screen.queryByRole("button", { name: "Rename" })).toBeNull();
    expect(screen.getByRole("button", { name: "Copy id" })).toBeTruthy();
  });

  test("copy id: says it copied, or how to copy by hand where the browser has no clipboard", async () => {
    signIn();
    serve({ [`GET ${LIST}`]: json({ data: [project()] }) });
    renderPage();
    await screen.findByDisplayValue("Checkout");
    await run([{ ref: "Copy id", action: "press" }]);
    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "Couldn't copy here. Select the id and copy it yourself.",
    );

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(window.navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    await run([{ ref: "Copy id", action: "press" }]);
    expect(await screen.findByText("Copied.")).toBeTruthy();
    expect(writeText).toHaveBeenCalledWith(PROJECT_A);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("renaming", () => {
  test("success: sends the name with If-Match and CSRF, says so, and the project menu gets the new name", async () => {
    signIn();
    serve({
      [`GET ${LIST}`]: json({ data: [project(), SEARCH] }),
      [`PATCH ${ONE}`]: json(project({ name: "Payments", version: 4 })),
    });
    renderPage();
    await screen.findByDisplayValue("Checkout");
    await rename("  Payments ");
    expect(await screen.findByText(/Renamed\. The project menu shows the new name\./)).toBeTruthy();
    const [patch] = requests(`PATCH ${ONE}`);
    expect(JSON.parse(String(patch?.body))).toEqual({ name: "Payments" });
    expect(new Headers(patch?.headers).get("if-match")).toBe('"3"');
    expect(new Headers(patch?.headers).get("x-crucible-csrf")).toBe("csrf-5");
    expect(nameField().value).toBe("Payments");
    expect(sessionName(PROJECT_A)).toBe("Payments");
    expect(screen.getByRole("button", { name: "Rename" }).getAttribute("aria-disabled")).toBe(
      "true",
    );

    // Editing again clears the confirmation.
    await run([{ ref: "Project name", action: "setValue", args: ["Payments EU"] }]);
    await waitFor(() => expect(screen.queryByText(/Renamed\./)).toBeNull());
  });

  test("412: someone else's rename reloads the project and says so, and the next rename sends the new version", async () => {
    signIn();
    let stored = [project(), SEARCH];
    serve({
      [`GET ${LIST}`]: () => json({ data: stored })(),
      [`PATCH ${ONE}`]: (init) => {
        if (new Headers(init?.headers).get("if-match") === '"3"') {
          stored = [project({ name: "Checkout EU", version: 4 }), SEARCH];
          return problem(412, "precondition_failed")();
        }
        return json(project({ name: "Payments", version: 5 }))();
      },
    });
    renderPage();
    await screen.findByDisplayValue("Checkout");
    await rename("Payments");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Someone renamed this project since the page loaded.");
    expect(alert.textContent).not.toContain("req-7");
    expect(nameField().value).toBe("Checkout EU");
    expect(requests(`GET ${LIST}`)).toHaveLength(2);
    expect(sessionName(PROJECT_A)).toBe("Checkout EU");

    await rename("Payments");
    expect(await screen.findByText(/Renamed\./)).toBeTruthy();
    expect(new Headers(requests(`PATCH ${ONE}`)[1]?.headers).get("if-match")).toBe('"4"');
    expect(screen.queryByRole("alert")).toBeNull();
  });

  test("a rename made in another session reaches the project menu once the list shows it", async () => {
    signIn();
    serve({
      [`GET ${LIST}`]: json({ data: [project({ name: "Checkout EU", version: 4 }), SEARCH] }),
    });
    window.history.replaceState(null, "", `/settings/project/?project=${PROJECT_A}`);
    render(
      <QueryClientProvider client={createQueryClient()}>
        <ProjectSwitcher />
        <ProjectSettings />
      </QueryClientProvider>,
    );
    const menu = screen.getByRole("combobox", { name: "Project" });
    expect(menu.textContent).toBe("Checkout");
    expect(await screen.findByDisplayValue("Checkout EU")).toBe(nameField());
    await waitFor(() => expect(menu.textContent).toBe("Checkout EU"));
    expect(sessionName(PROJECT_A)).toBe("Checkout EU");
    expect(sessionName(PROJECT_B)).toBe("Search");
  });

  test("403: a role that lost the admin role is told who renames, and nothing else changes", async () => {
    signIn();
    serve({
      [`GET ${LIST}`]: json({ data: [project()] }),
      [`PATCH ${ONE}`]: problem(403, "forbidden"),
    });
    renderPage();
    await screen.findByDisplayValue("Checkout");
    await rename("Payments");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Only project admins rename a project.");
    expect(alert.textContent).not.toContain("req-7");
    expect(screen.queryByText(SERVER_TEXT)).toBeNull();
    expect(sessionName(PROJECT_A)).toBe("Checkout");
  });

  test("validation: a blank name is refused before sending, and a name the server refuses marks the field", async () => {
    signIn();
    serve({
      [`GET ${LIST}`]: json({ data: [project()] }),
      [`PATCH ${ONE}`]: problem(422, "validation_failed", "/name"),
    });
    renderPage();
    await screen.findByDisplayValue("Checkout");
    await rename("   ");
    expect(await screen.findAllByText("Enter a name for the project.")).not.toHaveLength(0);
    expect(requests(`PATCH ${ONE}`)).toHaveLength(0);

    await rename("Payments");
    expect(await screen.findAllByText("Use 1 to 200 characters.")).not.toHaveLength(0);
    expect(nameField().getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("alert").textContent).toContain("Some fields need attention.");
    expect(screen.queryByText(SERVER_TEXT)).toBeNull();

    await run([{ ref: "Project name", action: "setValue", args: ["Payments 2"] }]);
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(nameField().getAttribute("aria-invalid")).toBeNull();
  });
});

const projectMember = (fields: Partial<ProjectMember> = {}): ProjectMember => ({
  user_id: "u-2",
  email: "grace@example.com",
  name: "Grace Hopper",
  role: "member",
  ...fields,
});

const ADA = projectMember({
  user_id: SELF,
  email: "ada@example.com",
  name: "Ada Lovelace",
  role: "admin",
});
const GRACE = projectMember();
const MARGARET = projectMember({
  user_id: "u-6",
  email: "margaret@example.com",
  name: "Margaret Hamilton",
  role: "viewer",
});

const orgMember = (fields: Partial<OrgMember> = {}): OrgMember => ({
  user_id: "u-4",
  email: "barbara@example.com",
  name: "Barbara Liskov",
  role: "member",
  status: "active",
  ...fields,
});

// Ada owns the organization and Edsger is one of its admins, so both are admins of every project already.
const ORG = {
  data: [
    orgMember({ user_id: SELF, email: "ada@example.com", name: "Ada Lovelace", role: "owner" }),
    orgMember({ user_id: "u-2", email: "grace@example.com", name: "Grace Hopper" }),
    orgMember({
      user_id: "u-3",
      email: "edsger@example.com",
      name: "Edsger Dijkstra",
      role: "admin",
    }),
    orgMember(),
    orgMember({ user_id: "u-5", email: "alan@example.com", name: "Alan Turing", role: "viewer" }),
  ],
};

const MEMBERS_ABOUT =
  "People added here get the role shown on this project. Organization owners and admins are admins of every project. Who else sees this project depends on Project access in Settings > Organization.";
const BARBARA = "Barbara Liskov (barbara@example.com)";

const membersRegion = () => screen.getByRole("region", { name: "Members" });
const snapshotOf = (label: string) =>
  agent.snapshot().find((entry) => !entry.offPage && entry.label === label);
const choices = (label: string) => (snapshotOf(label)?.items ?? []).map((item) => item.label);
// "Role" alone also matches each row's "Role for" menu, so a step names the dialog's field by its ref.
const refOf = (label: string) => snapshotOf(label)?.ref ?? label;

function dialogRef(title: string): string {
  const ref = snapshotOf(title)?.ref;
  if (ref === undefined) throw new Error(`no dialog named ${title}`);
  return ref;
}

// The project's members as the server keeps them: a POST adds the person it names, a DELETE removes one.
function serveMembers(start: ProjectMember[], routes: Record<string, Handler> = {}) {
  let listed = start;
  serve({
    [`GET ${LIST}`]: json({ data: [project(), SEARCH] }),
    [`GET ${MEMBERS}`]: () => json({ data: listed })(),
    [`GET ${ORG_MEMBERS}`]: json(ORG),
    [`POST ${MEMBERS}`]: (init) => {
      const body = JSON.parse(String(init?.body)) as ProjectMemberAdd;
      const person = ORG.data.find((row) => row.user_id === body.user_id);
      const added = projectMember({ ...person, role: body.role });
      listed = [...listed, added];
      return json(added, 201)();
    },
    [`DELETE ${MEMBERS}/u-2`]: () => {
      listed = listed.filter((row) => row.user_id !== "u-2");
      return new Response(null, { status: 204 });
    },
    ...routes,
  });
}

async function addBarbara() {
  await run([{ ref: "Add member", action: "press" }]);
  await screen.findByRole("dialog", { name: "Add a member to Checkout" });
  await waitFor(() => expect(choices("Person")).toContain(BARBARA));
  await run([
    { ref: "Person", action: "setValue", args: [BARBARA] },
    { ref: "Add member", action: "press" },
  ]);
}

describe("project members", () => {
  test("loading: the members section is busy on its own while its list loads", async () => {
    signIn();
    serve({
      [`GET ${LIST}`]: json({ data: [project()] }),
      [`GET ${MEMBERS}`]: () => new Promise<Response>(() => {}),
    });
    renderPage();
    expect(await screen.findByDisplayValue("Checkout")).toBe(nameField());
    expect(membersRegion().getAttribute("aria-busy")).toBe("true");
  });

  test("success: each member's name, email and role, what the roles mean, and your own row read-only", async () => {
    signIn();
    serveMembers([ADA, GRACE, MARGARET]);
    renderPage();
    const region = membersRegion();
    expect(await within(region).findByRole("cell", { name: "Grace Hopper" })).toBeTruthy();
    expect(within(region).getByRole("cell", { name: "grace@example.com" })).toBeTruthy();
    expect(within(region).getByRole("cell", { name: "margaret@example.com" })).toBeTruthy();
    expect(
      within(region).getByRole("combobox", { name: "Role for Grace Hopper" }).textContent,
    ).toBe("Member");
    expect(
      within(region).getByRole("combobox", { name: "Role for Margaret Hamilton" }).textContent,
    ).toBe("Viewer");
    expect(within(region).getByText(MEMBERS_ABOUT)).toBeTruthy();
    // Nobody changes or removes their own membership here, which could lock them out of this page.
    const own = within(region).getByRole("row", { name: /Ada Lovelace/ });
    expect(within(own).getByText("(you)")).toBeTruthy();
    expect(within(own).getByText("Admin")).toBeTruthy();
    expect(within(region).queryByRole("combobox", { name: "Role for Ada Lovelace" })).toBeNull();
    expect(within(region).queryByRole("button", { name: "Remove Ada Lovelace" })).toBeNull();
    expect(within(region).getByRole("button", { name: "Remove Grace Hopper" })).toBeTruthy();

    const components = agent
      .snapshot()
      .filter((entry) => !entry.offPage && entry.component !== "more");
    for (const entry of components) {
      expect(entry.label, `${entry.component} ${entry.ref} has no name`).toBeTruthy();
    }
    const labels = components.map((entry) => entry.label);
    for (const label of [
      "Add member",
      "Role for Grace Hopper",
      "Role for Margaret Hamilton",
      "Remove this member from Checkout?",
    ]) {
      expect(labels, `${label} is missing from the snapshot`).toContain(label);
    }
  });

  test("add: the picker offers people who aren't on the project and aren't owners or admins, the role starts at Member, and the list shows the new member", async () => {
    signIn();
    serveMembers([GRACE]);
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Add member", action: "press" }]);
    expect(await screen.findByRole("dialog", { name: "Add a member to Checkout" })).toBeTruthy();
    await waitFor(() =>
      expect(choices("Person")).toEqual([BARBARA, "Alan Turing (alan@example.com)"]),
    );
    expect(snapshotOf("Role")?.value).toBe("member");
    expect(choices("Role")).toEqual(["Admin", "Member", "Viewer"]);

    await run([
      { ref: "Person", action: "setValue", args: [BARBARA] },
      { ref: "Add member", action: "press" },
    ]);
    expect(
      await within(membersRegion()).findByRole("cell", { name: "Barbara Liskov" }),
    ).toBeTruthy();
    const [post] = requests(`POST ${MEMBERS}`);
    expect(JSON.parse(String(post?.body))).toEqual({ user_id: "u-4", role: "member" });
    expect(new Headers(post?.headers).get("x-crucible-csrf")).toBe("csrf-5");
    expect(requests(`GET ${MEMBERS}`)).toHaveLength(2);
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Add a member to Checkout" })).toBeNull(),
    );
  });

  test("add: nobody chosen is refused before sending, and the picker says to choose someone", async () => {
    signIn();
    serveMembers([GRACE]);
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Add member", action: "press" }]);
    const dialog = await screen.findByRole("dialog", { name: "Add a member to Checkout" });
    await waitFor(() => expect(choices("Person")).toContain(BARBARA));
    await run([{ ref: "Add member", action: "press" }]);
    expect(await within(dialog).findByText("Choose who to add.")).toBeTruthy();
    expect(requests(`POST ${MEMBERS}`)).toHaveLength(0);
  });

  test("add: the chosen role is sent", async () => {
    signIn();
    serveMembers([GRACE]);
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Add member", action: "press" }]);
    await waitFor(() => expect(choices("Person")).toContain(BARBARA));
    await run([
      { ref: "Person", action: "setValue", args: [BARBARA] },
      { ref: refOf("Role"), action: "setValue", args: ["Viewer"] },
      { ref: "Add member", action: "press" },
    ]);
    await waitFor(() => expect(requests(`POST ${MEMBERS}`)).toHaveLength(1));
    expect(JSON.parse(String(requests(`POST ${MEMBERS}`)[0]?.body))).toEqual({
      user_id: "u-4",
      role: "viewer",
    });
  });

  test("empty: nobody added says so beside Add member, and the first add fills the list with focus back on Add member", async () => {
    signIn();
    serveMembers([]);
    renderPage();
    const region = membersRegion();
    expect(await within(region).findByText("No one is added to this project.")).toBeTruthy();
    expect(within(region).getByText(MEMBERS_ABOUT)).toBeTruthy();
    const trigger = within(region).getByRole("button", { name: "Add member" });

    await addBarbara();
    expect(await within(region).findByRole("cell", { name: "Barbara Liskov" })).toBeTruthy();
    expect(within(region).queryByText("No one is added to this project.")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(trigger));
  });

  test("add: someone who left the organization meanwhile is told so, and the picker reads the organization again", async () => {
    signIn();
    serveMembers([GRACE], { [`POST ${MEMBERS}`]: problem(422, "validation_failed", "/user_id") });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await addBarbara();
    const dialog = screen.getByRole("dialog", { name: "Add a member to Checkout" });
    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("That person isn't in the organization anymore.");
    expect(alert.textContent).not.toContain("req-7");
    expect(screen.queryByText(SERVER_TEXT)).toBeNull();
    await waitFor(() => expect(requests(`GET ${ORG_MEMBERS}`)).toHaveLength(2));
    expect(requests(`GET ${MEMBERS}`)).toHaveLength(1);
  });

  test("add: with nobody left to add, the dialog says why and offers nothing to send", async () => {
    signIn();
    serveMembers([GRACE, projectMember({ user_id: "u-4", name: "Barbara Liskov" })], {
      [`GET ${ORG_MEMBERS}`]: json({
        data: ORG.data.filter((row) => row.user_id !== "u-5"),
      }),
    });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Add member", action: "press" }]);
    const dialog = await screen.findByRole("dialog", { name: "Add a member to Checkout" });
    expect(
      await within(dialog).findByText(
        "Everyone in the organization is on this project already, or is an owner or admin of every project.",
      ),
    ).toBeTruthy();
    expect(within(dialog).getByRole("link", { name: "Settings > Members" })).toBeTruthy();
    expect(
      within(dialog).getByRole("button", { name: "Add member" }).getAttribute("aria-disabled"),
    ).toBe("true");
    expect(snapshotOf("Person")).toBeUndefined();
  });

  test("add: an organization list that fails to load says so in the dialog, and its retry reads it again", async () => {
    signIn();
    let fail = true;
    serveMembers([GRACE], {
      [`GET ${ORG_MEMBERS}`]: () =>
        fail ? problem(503, "control_plane_unavailable")() : json(ORG)(),
    });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Add member", action: "press" }]);
    const dialog = await screen.findByRole("dialog", { name: "Add a member to Checkout" });
    expect((await within(dialog).findByRole("alert")).textContent).toContain(
      "Crucible can't reach its database.",
    );
    fail = false;
    await act(async () =>
      within(dialog).getByRole("button", { name: "Retry the organization's members" }).click(),
    );
    await waitFor(() => expect(choices("Person")).toContain(BARBARA));
  });

  test("a role change sends the new role with the session's CSRF token", async () => {
    signIn();
    serveMembers([GRACE], {
      [`PATCH ${MEMBERS}/u-2`]: json(projectMember({ role: "admin" })),
    });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Role for Grace Hopper", action: "setValue", args: ["Admin"] }]);
    await waitFor(() => expect(requests(`PATCH ${MEMBERS}/u-2`)).toHaveLength(1));
    const [patch] = requests(`PATCH ${MEMBERS}/u-2`);
    expect(JSON.parse(String(patch?.body))).toEqual({ role: "admin" });
    expect(new Headers(patch?.headers).get("x-crucible-csrf")).toBe("csrf-5");
    await waitFor(() =>
      expect(
        within(membersRegion()).getByRole("combobox", { name: "Role for Grace Hopper" })
          .textContent,
      ).toBe("Admin"),
    );
  });

  test("a role change the server refuses says why, and the menu keeps the current role", async () => {
    signIn();
    serveMembers([GRACE], { [`PATCH ${MEMBERS}/u-2`]: problem(403, "forbidden") });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    await run([{ ref: "Role for Grace Hopper", action: "setValue", args: ["Admin"] }]);
    const alert = await within(membersRegion()).findByRole("alert");
    expect(alert.textContent).toContain("Your role can't do this.");
    expect(alert.textContent).not.toContain("req-7");
    expect(snapshotOf("Role for Grace Hopper")?.value).toBe("member");
  });

  test("remove asks first, naming the person and the project, needs a person, then sends DELETE and the list drops them", async () => {
    signIn();
    serveMembers([GRACE, MARGARET]);
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    const dialog = dialogRef("Remove this member from Checkout?");
    const remove = [
      { ref: dialog, action: "press", args: ["Remove Grace Hopper"] },
      { ref: dialog, action: "press", args: ["Remove member"] },
    ];
    const refused = await act(() => agent.act({ steps: remove }));
    expect(refused.error?.message).toContain("said no");
    expect(requests(`DELETE ${MEMBERS}/u-2`)).toHaveLength(0);
    const asked = screen.getByRole("alertdialog", { name: "Remove Grace Hopper from Checkout?" });
    expect(within(asked).getByText("They lose the role they have on this project.")).toBeTruthy();

    approve = true;
    await run(remove.slice(1));
    await waitFor(() => expect(requests(`DELETE ${MEMBERS}/u-2`)).toHaveLength(1));
    const [sent] = requests(`DELETE ${MEMBERS}/u-2`);
    expect(new Headers(sent?.headers).get("x-crucible-csrf")).toBe("csrf-5");
    await waitFor(() =>
      expect(within(membersRegion()).queryByRole("cell", { name: "Grace Hopper" })).toBeNull(),
    );
    expect(within(membersRegion()).getByRole("cell", { name: "Margaret Hamilton" })).toBeTruthy();
  });

  test("remove: someone already removed elsewhere counts as removed", async () => {
    signIn();
    approve = true;
    serveMembers([GRACE, MARGARET], {
      [`DELETE ${MEMBERS}/u-2`]: problem(404, "not_found"),
    });
    renderPage();
    await within(membersRegion()).findByRole("cell", { name: "Grace Hopper" });
    const dialog = dialogRef("Remove this member from Checkout?");
    await run([
      { ref: dialog, action: "press", args: ["Remove Grace Hopper"] },
      { ref: dialog, action: "press", args: ["Remove member"] },
    ]);
    await waitFor(() => expect(requests(`GET ${MEMBERS}`)).toHaveLength(2));
    await waitFor(() =>
      expect(screen.queryByRole("alertdialog", { name: /^Remove Grace Hopper/ })).toBeNull(),
    );
  });

  test("error: a failed list says so in its own section, and its retry reads only that list", async () => {
    signIn();
    let fail = true;
    serve({
      [`GET ${LIST}`]: json({ data: [project()] }),
      [`GET ${MEMBERS}`]: () =>
        fail ? problem(503, "control_plane_unavailable")() : json({ data: [GRACE] })(),
    });
    renderPage();
    const region = membersRegion();
    const retry = await within(region).findByRole("button", { name: "Retry members" });
    expect(within(region).getByText("This section couldn't load.")).toBeTruthy();
    expect(screen.queryByText(SERVER_TEXT)).toBeNull();
    // The details don't depend on it.
    expect(await screen.findByDisplayValue("Checkout")).toBe(nameField());
    fail = false;
    await act(async () => retry.click());
    expect(await within(region).findByRole("cell", { name: "Grace Hopper" })).toBeTruthy();
    expect(requests(`GET ${MEMBERS}`)).toHaveLength(2);
    expect(requests(`GET ${LIST}`)).toHaveLength(1);
  });

  test("without the manage permission there is no members section and no members request", async () => {
    signIn();
    serve({ [`GET ${LIST}`]: json({ data: [project(), SEARCH] }) });
    renderPage(PROJECT_B);
    expect(await screen.findByText("Search", { selector: "dd" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Members" })).toBeNull();
    expect(fetchMock.mock.calls.filter(([input]) => String(input).endsWith("/members"))).toEqual(
      [],
    );
  });
});
