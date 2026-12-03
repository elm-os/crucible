import { act, fireEvent, screen } from "@testing-library/react";
import { createAgent } from "@ui-sdk/react/agent";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import {
  ENDS_WITH_ZONE,
  json,
  page,
  problem,
  renderWithClient,
  requests,
  spanItem,
} from "@/test/render";
import { SpansSection } from "./spans-section";

vi.mock("next/navigation", () => import("@/test/navigation"));

const fetchMock = vi.fn<typeof fetch>();
const agent = createAgent();

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
});

afterEach(() => {
  fetchMock.mockReset();
  vi.unstubAllGlobals();
});

const search = () => new URLSearchParams(window.location.search);

/// The text of a column in the row whose link has this name.
function cellOf(name: string, column: string): string {
  const columns = screen.getAllByRole("columnheader").map((header) => header.textContent);
  const row = screen.getByRole("link", { name }).closest("tr");
  return row?.querySelectorAll("td")[columns.indexOf(column)]?.textContent ?? "";
}

// The status cell of the row whose link has this name: its state, its words and its tooltip.
function statusOf(name: string) {
  const cell = screen.getByRole("link", { name }).closest("tr")?.querySelector("[data-status]");
  return [cell?.getAttribute("data-status"), cell?.textContent, cell?.getAttribute("title")];
}

describe("spans", () => {
  test("success: rows link to the span in its trace; the URL's filters reach the request", async () => {
    window.history.replaceState(
      null,
      "",
      "/spans/?project=p-1&level=error&observation_type=tool&observation_type=bogus&name=send",
    );
    fetchMock.mockResolvedValue(json(page([spanItem({ level: "error" })])));
    renderWithClient(<SpansSection />);
    const link = await screen.findByRole("link", { name: "plan reply" });
    const href = new URL(link.getAttribute("href") ?? "", "http://localhost");
    expect(Object.fromEntries(href.searchParams)).toEqual({
      project: "p-1",
      trace: "4bf92f3577b34da6a3ce929d0e0e4736",
      span: "a000000000000002",
    });
    expect(screen.getByText("Error").getAttribute("data-status")).toBe("error");
    // Started names its zone, and hovering it shows the time in UTC.
    const started = document.querySelector("tbody time");
    expect(started?.getAttribute("datetime")).toBe("2026-11-17T14:00:00.000Z");
    expect(started?.getAttribute("title")).toBe("2026-11-17 14:00:00 UTC");
    expect(started?.textContent).toMatch(ENDS_WITH_ZONE);
    const [url] = requests(fetchMock.mock.calls);
    expect(url?.pathname).toBe("/api/v1/projects/p-1/spans");
    expect(url?.searchParams.getAll("level")).toEqual(["error"]);
    // A value the API would refuse never leaves the URL for the request.
    expect(url?.searchParams.getAll("observation_type")).toEqual(["tool"]);
    expect(url?.searchParams.get("name")).toBe("send");
    // Each condition shows as a chip that removes it.
    expect(screen.getByRole("button", { name: "Remove filter Level: error" })).toBeTruthy();
  });

  test("status: unset reads No error, a warning level Warning, ok OK, and an error status or level Error", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1");
    const rows = [
      spanItem({ span_id: "a000000000000001", name: "unset", status_code: "unset" }),
      spanItem({
        span_id: "a000000000000002",
        name: "warned unset",
        status_code: "unset",
        level: "warning",
      }),
      spanItem({ span_id: "a000000000000003", name: "warned ok", level: "warning" }),
      spanItem({ span_id: "a000000000000004", name: "succeeded" }),
      spanItem({ span_id: "a000000000000005", name: "failed", status_code: "error" }),
      spanItem({ span_id: "a000000000000006", name: "error level", level: "error" }),
      spanItem({
        span_id: "a000000000000007",
        name: "warned and failed",
        status_code: "error",
        level: "warning",
      }),
    ];
    fetchMock.mockResolvedValue(json(page(rows)));
    renderWithClient(<SpansSection />);
    await screen.findByRole("link", { name: "unset" });
    expect(statusOf("unset")).toEqual(["unset", "No error", "The span reported no status"]);
    expect(statusOf("warned unset")).toEqual(["warning", "Warning", null]);
    expect(statusOf("warned ok")).toEqual(["warning", "Warning", null]);
    expect(statusOf("succeeded")).toEqual(["ok", "OK", null]);
    expect(statusOf("failed")).toEqual(["error", "Error", null]);
    expect(statusOf("error level")).toEqual(["error", "Error", null]);
    expect(statusOf("warned and failed")).toEqual(["error", "Error", null]);
  });

  test("cost: a span with usage the price table could not price reads Not priced; any other shows its amount", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1");
    const rows = [
      spanItem({ span_id: "a000000000000001", name: "calculated", total_cost_usd: 0.00018 }),
      spanItem({
        span_id: "a000000000000002",
        name: "provided",
        cost_source: "provided",
        total_cost_usd: 0.00018,
      }),
      spanItem({
        span_id: "a000000000000003",
        name: "not priced",
        cost_source: "none",
        total_cost_usd: 0,
      }),
      spanItem({
        span_id: "a000000000000004",
        name: "no usage",
        cost_source: "none",
        total_cost_usd: 0,
        total_tokens: 0,
      }),
      spanItem({ span_id: "a000000000000005", name: "recent", cost_source: null }),
    ];
    fetchMock.mockResolvedValue(json(page(rows)));
    renderWithClient(<SpansSection />);
    await screen.findByRole("link", { name: "calculated" });
    expect(cellOf("calculated", "Cost")).toBe("$0.00018");
    expect(cellOf("provided", "Cost")).toBe("$0.00018");
    expect(cellOf("not priced", "Cost")).toBe("Not priced");
    expect(cellOf("no usage", "Cost")).toBe("$0");
    expect(cellOf("recent", "Cost")).toBe("$0.0031");
  });

  test("model: the model the provider reported, else the requested one marked so, else nothing", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1");
    const rows = [
      spanItem({ span_id: "a000000000000001", name: "reported", model_requested: "gpt-4.1-mini" }),
      spanItem({
        span_id: "a000000000000002",
        name: "requested",
        model: "",
        model_requested: "gpt-4o",
      }),
      spanItem({ span_id: "a000000000000003", name: "neither", model: "", model_requested: "" }),
      spanItem({ span_id: "a000000000000004", name: "recent", model: "", model_requested: null }),
    ];
    fetchMock.mockResolvedValue(json(page(rows)));
    renderWithClient(<SpansSection />);
    await screen.findByRole("link", { name: "reported" });
    expect(cellOf("reported", "Model")).toBe("gpt-4.1");
    expect(cellOf("requested", "Model")).toBe("gpt-4o (requested)");
    expect(cellOf("neither", "Model")).toBe("");
    expect(cellOf("recent", "Model")).toBe("");
    expect(screen.queryByText("None")).toBeNull();
  });

  test("service: a column right after Name names the service that sent the span, with its version", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1");
    const rows = [
      spanItem({
        span_id: "a000000000000001",
        name: "versioned",
        service_name: "go-orders-service",
        service_version: "1.4.2",
      }),
      spanItem({ span_id: "a000000000000002", name: "unversioned", service_name: "orders" }),
      spanItem({ span_id: "a000000000000003", name: "unnamed", service_version: "1.4.2" }),
      spanItem({
        span_id: "a000000000000004",
        name: "recent",
        service_name: null,
        service_version: null,
      }),
    ];
    fetchMock.mockResolvedValue(json(page(rows)));
    renderWithClient(<SpansSection />);
    await screen.findByRole("link", { name: "versioned" });
    expect(screen.getAllByRole("columnheader").map((header) => header.textContent)).toEqual([
      "Started",
      "Name",
      "Service",
      "Type",
      "Duration",
      "Model",
      "Cost",
      "Status",
    ]);
    expect(cellOf("versioned", "Service")).toBe("go-orders-service 1.4.2");
    expect(cellOf("unversioned", "Service")).toBe("orders");
    expect(cellOf("unnamed", "Service")).toBe("");
    expect(cellOf("recent", "Service")).toBe("");
  });

  test("filters: adding and removing conditions rewrites the URL and refetches", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1");
    fetchMock.mockImplementation(async () => json(page([spanItem()])));
    renderWithClient(<SpansSection />);
    await screen.findByRole("link", { name: "plan reply" });

    const value = screen.getByRole("textbox", { name: "Value" });
    fireEvent.input(value, { target: { value: "checkout" } });
    await act(async () => screen.getByRole("button", { name: "Add filter" }).click());
    expect(search().get("name")).toBe("checkout");
    expect(requests(fetchMock.mock.calls).at(-1)?.searchParams.get("name")).toBe("checkout");

    // An empty value says what is missing instead of doing nothing.
    await act(async () => screen.getByRole("button", { name: "Add filter" }).click());
    expect(screen.getByText("Enter a value to filter by.")).toBeTruthy();

    await act(async () =>
      screen.getByRole("button", { name: "Remove filter Name contains: checkout" }).click(),
    );
    expect(search().get("name")).toBeNull();

    const result = await agent.act({
      steps: [{ ref: "Filter by", action: "setValue", args: ["Metadata"] }],
    });
    expect(result.ok, result.error?.message).toBe(true);
    fireEvent.input(screen.getByRole("textbox", { name: "Value" }), {
      target: { value: "no-equals" },
    });
    await act(async () => screen.getByRole("button", { name: "Add filter" }).click());
    expect(screen.getByText("Write metadata as key=value, for example team=search.")).toBeTruthy();
    fireEvent.input(screen.getByRole("textbox", { name: "Value" }), {
      target: { value: "team=search" },
    });
    await act(async () => screen.getByRole("button", { name: "Add filter" }).click());
    expect(search().getAll("metadata")).toEqual(["team=search"]);
    await act(async () => screen.getByRole("button", { name: "Clear filters" }).click());
    expect(search().getAll("metadata")).toEqual([]);
  });

  test("error, and empty under filters offers to clear them", async () => {
    window.history.replaceState(null, "", "/spans/?project=p-1&tags=rare");
    fetchMock.mockResolvedValueOnce(problem(422, "query_too_broad"));
    fetchMock.mockImplementation(async () => json(page([])));
    renderWithClient(<SpansSection />);
    expect(await screen.findByText("The range is longer than this project allows.")).toBeTruthy();
    expect(screen.queryByText(/raw server title/)).toBeNull();
    window.history.replaceState(null, "", "/spans/?project=p-1&tags=rare&tags=common");
    const empty = await screen.findByText("No spans match these filters in the last 24 hours.");
    expect(empty.closest("[data-empty]")?.getAttribute("data-empty")).toBe("filtered");
    await act(async () => screen.getAllByRole("button", { name: "Clear filters" })[0]!.click());
    expect(search().getAll("tags")).toEqual([]);
  });
});
