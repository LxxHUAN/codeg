// Snapshot the running desktop before installing, then check the same desktop
// after restarting it. Use the installed CLI so both probes see the user's app.
import { execFileSync } from "node:child_process"
import { readFileSync, writeFileSync } from "node:fs"
import { isAbsolute } from "node:path"

const [mode, cli, file] = process.argv.slice(2)
if (!["before", "after"].includes(mode) || !cli || !isAbsolute(cli) || !file) {
  throw new Error(
    "Usage: node check-agent-upgrade.mjs before|after <absolute codeg-cli path> <snapshot.json>"
  )
}
const agents = JSON.parse(
  execFileSync(cli, ["--runtime", "desktop", "agents", "--json"], {
    encoding: "utf8",
    timeout: 60_000,
  })
)
function validate(rows) {
  if (
    !Array.isArray(rows) ||
    !rows.length ||
    rows.some(
      (row) =>
        !row ||
        typeof row.slug !== "string" ||
        !row.slug ||
        typeof row.enabled !== "boolean" ||
        typeof row.installed !== "boolean"
    ) ||
    new Set(rows.map((row) => row.slug)).size !== rows.length
  ) {
    throw new Error("Invalid Agent list")
  }
}
validate(agents)
if (mode === "before") {
  const snapshot = agents.map(({ slug, enabled, installed }) => ({
    slug,
    enabled,
    installed,
  }))
  writeFileSync(file, JSON.stringify(snapshot, null, 2) + "\n", {
    flag: "wx",
    mode: 0o600,
  })
  console.log(`Saved ${agents.length} Agent states`)
} else {
  const before = JSON.parse(readFileSync(file, "utf8"))
  validate(before)
  const current = new Map(agents.map((row) => [row.slug, row]))
  const failures = []
  for (const saved of before) {
    const agent = current.get(saved.slug)
    if (!agent) failures.push(`${saved.slug}: missing`)
    else {
      if (agent.enabled !== saved.enabled)
        failures.push(`${saved.slug}: enabled changed`)
      if (saved.installed && !agent.installed)
        failures.push(`${saved.slug}: installation no longer detected`)
    }
  }
  if (failures.length) throw new Error(failures.join("\n"))
  console.log(`Verified ${before.length} existing Agent states`)
}
