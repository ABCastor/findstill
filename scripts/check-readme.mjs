// Verify README links, local images, badge target, headings, and style hygiene.
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const readme = readFileSync(join(root, "README.md"), "utf8");
const problems = [];

if (readme.includes("\u2014")) {
  problems.push("README.md contains an em dash (use commas, colons, or full stops)");
}
if (!readme.includes("https://github.com/ABCastor/findstill/actions/workflows/checks.yml/badge.svg?branch=main")) {
  problems.push("README.md must carry the live Checks badge for ABCastor/findstill main");
}
const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
if (pkg.homepage !== "https://abcastor.com/works/findstill/") {
  problems.push("package.json homepage must link to https://abcastor.com/works/findstill/");
}
if (!readme.includes('src="docs/castor-footer.svg"')) {
  problems.push("README.md must close with docs/castor-footer.svg");
}

// Verify every local relative markdown or HTML image/link target exists on disk.
const slug = (h) =>
  h
    .toLowerCase()
    .replace(/[`*_~]/g, "")
    .replace(/[^a-z0-9\s-]/g, "")
    .trim()
    .replace(/\s+/g, "-");
const headings = new Set(
  [...readme.matchAll(/^#{1,6}\s+(.+)$/gm)].map((m) => slug(m[1])),
);

for (const m of readme.matchAll(/(?:src|href)="([^"]+)"|\]\(([^)\s]+)\)/g)) {
  const raw = m[1] || m[2];
  if (!raw || /^(?:https?:|mailto:|data:)/.test(raw)) continue;
  if (raw.startsWith("#")) {
    const anchor = raw.slice(1);
    if (!headings.has(anchor)) {
      problems.push(`README.md broken internal anchor: #${anchor}`);
    }
    continue;
  }
  const clean = raw.split(/[?#]/)[0];
  if (clean && !existsSync(join(root, clean))) {
    problems.push(`README.md references missing local file: ${clean}`);
  }
}

if (problems.length) {
  console.error("README check failed:\n" + problems.map((p) => "  - " + p).join("\n"));
  process.exit(1);
}
console.log("README structure, badge, anchors, and local assets passed");
