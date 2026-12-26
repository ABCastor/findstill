// Automated icon centering and mark consistency check for Findstill UI assets.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const html = readFileSync(join(root, "static/index.html"), "utf8");
const css = readFileSync(join(root, "static/styles.css"), "utf8");

const problems = [];
if (!/\.icon-control\s*\{[^}]*display:\s*grid;[^}]*place-items:\s*center;[^}]*padding:\s*0;/s.test(css)) {
  problems.push(".icon-control must use display: grid; place-items: center; padding: 0;");
}
if (!/\.nav-arrow\s*\{[^}]*display:\s*grid;[^}]*place-items:\s*center;/s.test(css)) {
  problems.push(".nav-arrow must use display: grid; place-items: center;");
}
if (!html.includes('class="brand-mark"') || html.includes("brand-asterisk") || html.includes("product-badge")) {
  problems.push("index.html header must render the consolidated brand-mark without stray badge classes");
}
for (const svgPath of ["docs/findstill-mark.svg", "static/favicon.svg"]) {
  const svg = readFileSync(join(root, svgPath), "utf8");
  if (!/viewBox="0 0 (\d+) \1"/.test(svg)) {
    problems.push(`${svgPath} must use a square 0 0 N N viewBox for optical centering`);
  }
}

if (problems.length) {
  console.error("UI icon check failed:\n" + problems.map((p) => "  - " + p).join("\n"));
  process.exit(1);
}
console.log("UI icon centering and consistency checks passed");
