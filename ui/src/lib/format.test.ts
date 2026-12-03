import { describe, expect, test } from "vitest";
import { ENDS_WITH_ZONE } from "@/test/render";
import { formatTime, formatUtc } from "./format";

const AT = "2026-11-26T04:51:36.610886Z";

describe("times", () => {
  test("a time names the zone it is shown in, whatever the machine's zone", () => {
    expect(formatTime(AT)).toMatch(ENDS_WITH_ZONE);
  });

  test("the UTC form is the date and the time to the second", () => {
    expect(formatUtc(AT)).toBe("2026-11-26 04:51:36 UTC");
  });

  test("text that isn't a time is shown as it came", () => {
    expect(formatUtc("not a time")).toBe("not a time");
  });
});
