import { describe, expect, test } from "vitest";
import { FILTER_FIELDS, filtersFromParams } from "./filters";

describe("list filters", () => {
  test("the filter bars of Traces, Spans and Search offer Service, typed, right after Environment", () => {
    const keys = FILTER_FIELDS.map((field) => field.key);
    expect(keys.slice(0, 2)).toEqual(["environment", "service_name"]);
    const service = FILTER_FIELDS.find((field) => field.key === "service_name");
    expect(service).toEqual({ key: "service_name", label: "Service", placeholder: "service name" });
  });

  test("a page URL's service_name values are the filter's services", () => {
    const params = new URLSearchParams("service_name=go-orders-service&service_name=billing");
    expect(filtersFromParams(params)).toEqual({ service_name: ["go-orders-service", "billing"] });
  });
});
