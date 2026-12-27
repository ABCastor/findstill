import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => JSON.parse(readFileSync(join(root, rel), "utf8"));

const pkg = read("package.json");
const server = read("server.json");
const claude = read("claude-plugin/.claude-plugin/plugin.json");
const market = read(".claude-plugin/marketplace.json");
const openai = read("plugin/plugin.json");
const openaiMcp = read("plugin/mcp.json");
const cargo = readFileSync(join(root, "Cargo.toml"), "utf8");
const cargoVersion = /^version\s*=\s*"([^"]+)"/m.exec(cargo)?.[1];

const problems = [];
if (cargoVersion !== pkg.version) problems.push(`Cargo.toml version ${cargoVersion} != package.json ${pkg.version}`);
if (server.name !== pkg.mcpName) problems.push(`server.json name ${server.name} != package.json mcpName ${pkg.mcpName}`);
if (server.version !== pkg.version) problems.push(`server.json version ${server.version} != package.json ${pkg.version}`);
if (claude.version !== pkg.version) problems.push(`claude-plugin version ${claude.version} != package.json ${pkg.version}`);
if (market.metadata?.version !== pkg.version) problems.push(`marketplace metadata version != package.json ${pkg.version}`);
if (market.plugins?.[0]?.version !== pkg.version) problems.push(`marketplace plugin version != package.json ${pkg.version}`);
if (openai.version !== pkg.version) problems.push(`plugin/plugin.json version ${openai.version} != package.json ${pkg.version}`);
if (openai.extensions?.["com.openai"]?.requires_local_executor !== true) {
  problems.push("plugin/plugin.json must set extensions['com.openai'].requires_local_executor = true");
}
if (!openaiMcp.mcpServers?.findstill || openaiMcp.mcpServers.findstill.type !== "stdio") {
  problems.push("plugin/mcp.json must define stdio mcpServers.findstill");
}
if (!existsSync(join(root, "plugin/skills/findstill/SKILL.md"))) {
  problems.push("plugin/skills/findstill/SKILL.md is missing");
}
for (const p of server.packages ?? []) {
  if (p.registryType === "npm" && p.identifier !== pkg.name) problems.push(`server.json npm identifier ${p.identifier} != ${pkg.name}`);
  if (p.registryType === "npm" && p.version !== pkg.version) problems.push(`server.json npm version ${p.version} != ${pkg.version}`);
}
if (!server.$schema || !server.repository?.url || !server.icons?.length || !server.websiteUrl) {
  problems.push("server.json missing required schema, repository, websiteUrl, or icons fields");
}
if (!pkg.homepage || !pkg.homepage.startsWith("https://abcastor.com/")) {
  problems.push("package.json homepage must point to the Findstill page on abcastor.com");
}

if (problems.length) {
  console.error("Manifest consistency check failed:\n" + problems.map((p) => "  - " + p).join("\n"));
  process.exit(1);
}
console.log(`All manifests match (${pkg.name} ${pkg.version}, ${pkg.mcpName})`);
