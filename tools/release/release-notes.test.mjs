// Tests for release-notes.mjs. Run them with `node --test tools/release/release-notes.test.mjs`.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const script = join(dirname(fileURLToPath(import.meta.url)), "release-notes.mjs");

// A changelog with an Unreleased section, the latest release and an older one.
function changelog({ unreleased = [], latest = [], older = [] }) {
  return [
    "# Changelog",
    "",
    "Notable changes to Crucible, newest first.",
    "",
    "## [Unreleased]",
    "",
    ...unreleased,
    "",
    "## [0.1.4] - 2026-12-03",
    "",
    ...latest,
    "",
    "## [0.1.3] - 2026-11-26",
    "",
    ...older,
    "",
  ].join("\n");
}

// The line of the text, counted from 1, that holds `part`.
function lineOf(text, part) {
  return text.split("\n").findIndex((line) => line.includes(part)) + 1;
}

// What check prints for a phrase on a line of CHANGELOG.md.
function refusal(line, phrase) {
  return (
    `CHANGELOG.md:${line}: "${phrase}" looks like a credential to GitHub Actions, which masks it and drops the ` +
    `release manifest, so the release fails (v0.1.4, run 47019872601). Reword the line so "Bearer" is not followed ` +
    "by a word, as #234 did.\n"
  );
}

// Runs check on the text as CHANGELOG.md in a new folder.
function check(t, text) {
  const dir = mkdtempSync(join(tmpdir(), "release-notes-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, "CHANGELOG.md"), text);
  return spawnSync(process.execPath, [script, "check", "CHANGELOG.md"], {
    cwd: dir,
    encoding: "utf8",
  });
}

test("Bearer and a word in the Unreleased section fail the check, which names the file and line", (t) => {
  const text = changelog({
    unreleased: [
      "- OTLP ingest refuses the key, with Bearer or Basic, and names the missing scope.",
    ],
  });
  const result = check(t, text);
  assert.equal(result.status, 1);
  assert.equal(result.stdout, "");
  assert.equal(result.stderr, refusal(lineOf(text, "Bearer or"), "Bearer or"));
});

test("the latest release's section is read too, in any case", (t) => {
  const text = changelog({
    latest: ["- A key sent as a BEARER token is refused.", "- The bearer `csk_...` is checked."],
  });
  const result = check(t, text);
  assert.equal(result.status, 1);
  assert.equal(
    result.stderr,
    refusal(lineOf(text, "BEARER"), "BEARER token") +
      refusal(lineOf(text, "bearer `csk"), "bearer `csk_...`"),
  );
});

test("a phrase that wraps onto the next line is reported on the line that holds Bearer", (t) => {
  const text = changelog({
    unreleased: [
      "- OTLP ingest refuses the key with Bearer",
      "  or Basic, and names the missing scope.",
    ],
  });
  const result = check(t, text);
  assert.equal(result.status, 1);
  assert.equal(result.stderr, refusal(lineOf(text, "with Bearer"), "Bearer or"));
});

test("Bearer without a word after it, and older sections, pass", (t) => {
  const text = changelog({
    unreleased: [
      "- The `Bearer` scheme and `Authorization=Bearer%20<key>` both work.",
      "- Send the secret key as Bearer.",
    ],
    latest: ["- OTLP ingest refuses the key however it is sent."],
    older: ["- The proxy sends the key with Bearer or Basic."],
  });
  const result = check(t, text);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(
    result.stdout,
    'CHANGELOG.md: "## [Unreleased]" and "## [0.1.4] - 2026-12-03" hold no "Bearer" followed by a word\n',
  );
});

test("without an Unreleased section the first version section is read", (t) => {
  const text = changelog({ latest: ["- A key sent as Bearer csk_x is refused."] }).replace(
    "## [Unreleased]\n\n\n",
    "",
  );
  const result = check(t, text);
  assert.equal(result.status, 1);
  assert.equal(result.stderr, refusal(lineOf(text, "Bearer csk_x"), "Bearer csk_x"));
});

test("the repository's CHANGELOG.md passes", () => {
  const result = spawnSync(process.execPath, [script, "check"], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /^CHANGELOG\.md: "## \[Unreleased\]" and "## \[/);
});

test("a missing file and a wrong command are usage errors", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "release-notes-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const missing = spawnSync(process.execPath, [script, "check", "NOTES.md"], {
    cwd: dir,
    encoding: "utf8",
  });
  assert.equal(missing.status, 2);
  assert.match(missing.stderr, /^cannot read NOTES\.md: /);
  const wrong = spawnSync(process.execPath, [script, "lint"], { encoding: "utf8" });
  assert.equal(wrong.status, 2);
  assert.match(wrong.stderr, /^unknown command lint\nusage: /);
});
