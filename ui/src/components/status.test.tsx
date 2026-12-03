import { render } from "@testing-library/react";
import { describe, expect, test } from "vitest";
import type { Level } from "@/api/generated/Level";
import type { StatusCode } from "@/api/generated/StatusCode";
import { TraceStatusLabel } from "./status";

function label(errors: number, status: StatusCode, level?: Level) {
  const { container, unmount } = render(
    <TraceStatusLabel errors={errors} status={status} level={level} />,
  );
  const cell = container.querySelector("[data-status]");
  const read = [cell?.getAttribute("data-status"), cell?.textContent];
  unmount();
  return read;
}

describe("a trace's status", () => {
  test("the error count comes first, then Error, Warning, OK and No error", () => {
    expect(label(2, "ok", "warning")).toEqual(["error", "2 errors"]);
    expect(label(1, "unset")).toEqual(["error", "1 error"]);
    expect(label(0, "error", "warning")).toEqual(["error", "Error"]);
    expect(label(0, "ok", "error")).toEqual(["error", "Error"]);
    expect(label(0, "ok", "warning")).toEqual(["warning", "Warning"]);
    expect(label(0, "unset", "warning")).toEqual(["warning", "Warning"]);
    expect(label(0, "ok", "default")).toEqual(["ok", "OK"]);
    expect(label(0, "unset", "debug")).toEqual(["unset", "No error"]);
  });

  test("without a level, as on the sessions and users pages, no errors reads OK", () => {
    expect(label(0, "ok")).toEqual(["ok", "OK"]);
  });
});
