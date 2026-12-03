#!/usr/bin/env node
// The release notes in CHANGELOG.md hold no phrase that GitHub Actions masks as a credential.
//
// The Actions runner masks text of the form "Bearer <word>", and it drops a job output that holds a masked value
// ("Skip output 'val' since it may contain secret"). release.yml passes cargo-dist's manifest, which holds the release
// notes, from job to job as an output, so such a phrase in the notes skips every build and fails the release: the
// 0.1.4 notes read "with Bearer or Basic", and its Release run 47019872601 failed until #234 reworded the line.
//
// Usage:
//   node tools/release/release-notes.mjs check [path]   fail when the "## [Unreleased]" section of the changelog
//                                                        (CHANGELOG.md at the root when no path is given), or the
//                                                        first version section below it, holds "Bearer" in any case
//                                                        followed by whitespace and a word
//
// Exit code 0 means the notes hold no such phrase; 1 means they do, with one line per phrase naming the file and the
// line; 2 is a usage error.
//
// Tests: node --test tools/release/release-notes.test.mjs

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

// The pattern GitHub Actions masks is not published, so this reads the shape that failed 0.1.4 broadly: "Bearer" in
// any case, whitespace (a line break too, since the notes wrap) and a word, which is any run of characters other than
// whitespace, so that a token in backticks counts.
const masked = /(bearer)\s+(\S+)/gi;

function usage(message) {
  console.error(`${message}\nusage: node tools/release/release-notes.mjs check [path]`);
  process.exit(2);
}

// The headings and the text of the sections the next release reads: "## [Unreleased]" and the first version section
// below it, or the first version section alone when there is no Unreleased one.
function releaseSections(text) {
  const headings = [...text.matchAll(/^## \[.*$/gm)];
  const unreleased = headings.findIndex((heading) => heading[0].startsWith("## [Unreleased]"));
  const first = Math.max(unreleased, 0);
  const read = headings.slice(first, first + (unreleased === -1 ? 1 : 2));
  if (read.length === 0) {
    return { headings: [], start: 0, end: 0 };
  }
  const next = headings[first + read.length];
  return {
    headings: read.map((heading) => heading[0].trim()),
    start: read[0].index,
    end: next === undefined ? text.length : next.index,
  };
}

function main() {
  const [command, path, ...rest] = process.argv.slice(2);
  if (command !== "check") {
    usage(command === undefined ? "no command" : `unknown command ${command}`);
  }
  if (rest.length > 0) {
    usage("too many arguments");
  }
  const file = path ?? "CHANGELOG.md";
  let text;
  try {
    text = readFileSync(path ?? join(root, file), "utf8");
  } catch (error) {
    usage(`cannot read ${file}: ${error.message}`);
  }

  const { headings, start, end } = releaseSections(text);
  const found = [...text.slice(start, end).matchAll(masked)];
  for (const match of found) {
    const line = text.slice(0, start + match.index).split("\n").length;
    console.error(
      `${file}:${line}: "${match[1]} ${match[2]}" looks like a credential to GitHub Actions, which masks it and ` +
        "drops the release manifest, so the release fails (v0.1.4, run 47019872601). Reword the line so " +
        '"Bearer" is not followed by a word, as #234 did.',
    );
  }
  if (found.length > 0) {
    process.exit(1);
  }
  if (headings.length === 0) {
    console.log(`${file}: no "## [" section to read`);
  } else {
    const sections = headings.map((heading) => `"${heading}"`).join(" and ");
    const verb = headings.length === 1 ? "holds" : "hold";
    console.log(`${file}: ${sections} ${verb} no "Bearer" followed by a word`);
  }
}

main();
