// Optional, out-of-process checks. No app dependencies or resident service.
// Browser cases: scripts/dev-qa/<name>.json or browser --steps '[["click","button"],["text","h1","Ready"]]'.
import {
  existsSync,
  mkdirSync,
  readFileSync,
  statSync,
  readdirSync,
  writeFileSync,
} from "node:fs"
import { execFileSync } from "node:child_process"
import { createRequire } from "node:module"
import { join } from "node:path"
import { randomUUID } from "node:crypto"

const [name, ...args] = process.argv.slice(2)
const flag = (key) => (args.includes(key) ? args[args.indexOf(key) + 1] : null)
const candidate = flag("--candidate")
const version = Number(flag("--version") ?? 1)
const requirement = flag("--requirement") ?? "R1"
const dir = join(import.meta.dirname, "dev-qa")
const json = (file) => JSON.parse(readFileSync(file, "utf8"))
const nonempty = (x) => typeof x === "string" && x.trim().length > 0
function cases() {
  try {
    return readdirSync(dir)
      .filter((x) => /^[\w-]+\.json$/.test(x))
      .map((x) => x.slice(0, -5))
  } catch (e) {
    if (e.code === "ENOENT") return []
    throw e
  }
}
function desktop() {
  const file = process.env.CODEG_DESKTOP_RECEIPT
  if (!file) throw Error("Missing external CODEG_DESKTOP_RECEIPT")
  const r = json(
    statSync(file).isDirectory() ? join(file, requirement + ".json") : file
  )
  if (
    r.kind !== "desktop" ||
    r.version !== version ||
    r.requirement !== requirement ||
    r.candidate !== candidate ||
    !nonempty(r.receipt) ||
    !nonempty(r.evidence) ||
    !["pass", "fail"].includes(r.status)
  ) {
    throw Error("Missing or mismatched external desktop evidence")
  }
  return { status: r.status, receipt: r.receipt, evidence: r.evidence }
}

function playwright() {
  const load = createRequire(import.meta.url)
  if (process.env.CODEG_PLAYWRIGHT_PATH)
    return load(process.env.CODEG_PLAYWRIGHT_PATH)
  try {
    return load("playwright")
  } catch {
    // Reuse an installed Python Playwright driver. Never install on demand.
    const driver = execFileSync(
      "python",
      [
        "-I",
        "-c",
        "import pathlib,playwright;print(pathlib.Path(playwright.__file__).parent/'driver'/'package')",
      ],
      { encoding: "utf8", windowsHide: true, timeout: 5000 }
    ).trim()
    return load(driver)
  }
}

async function browser() {
  // A named component case bundles this checkout directly. Its page never
  // contacts a live app. Full integration cases require a versioned loopback URL.
  const named = cases().includes(name)
  const fixture = named && existsSync(join(dir, name + ".tsx"))
  const target = fixture ? "http://127.0.0.1/" : process.env.CODEG_QA_URL
  if (!target) throw Error("Set CODEG_QA_URL to the isolated local test app")
  const url = new URL(target)
  if (
    !["127.0.0.1", "localhost", "[::1]"].includes(url.hostname) ||
    url.protocol !== "http:" ||
    url.username ||
    url.password
  )
    throw Error("Local HTTP test app required")
  const steps =
    name === "browser"
      ? JSON.parse(flag("--steps"))
      : named
        ? json(join(dir, name + ".json"))
        : null
  const ops = { click: 2, fill: 3, text: 3, count: 3, visible: 2 }
  if (
    !Array.isArray(steps) ||
    steps.length > 40 ||
    !steps.every(
      (step) =>
        Array.isArray(step) &&
        step.length === ops[step[0]] &&
        nonempty(step[1]) &&
        (step[0] === "count"
          ? Number.isInteger(step[2]) && step[2] >= 0
          : step[0] === "fill"
            ? typeof step[2] === "string"
            : step[0] !== "text" || nonempty(step[2]))
    ) ||
    !["text", "count", "visible"].includes(steps.at(-1)?.[0])
  ) {
    throw Error("Supply 1–40 valid actions ending in an assertion")
  }
  const { chromium } = playwright()
  const instance = await chromium.launch({ headless: true })
  try {
    const page = await instance.newPage({ serviceWorkers: "block" })
    page.setDefaultTimeout(5000)
    await page.route("**/*", (route) =>
      !fixture && new URL(route.request().url()).origin === url.origin
        ? route.continue()
        : route.abort()
    )
    if (fixture) {
      const { build } = await import("esbuild")
      const built = await build({
        entryPoints: [join(dir, name + ".tsx")],
        bundle: true,
        write: false,
        jsx: "automatic",
        define: { "process.env.NODE_ENV": '"production"' },
      })
      await page.setContent('<div id="root"></div>')
      await page.addScriptTag({ content: built.outputFiles[0].text })
    } else {
      const response = await page.goto(url.href, {
        waitUntil: "domcontentloaded",
      })
      if (
        !response?.ok() ||
        response.headers()["x-codeg-candidate"] !== candidate
      )
        throw Error("Test app unavailable or X-Codeg-Candidate header differs")
    }
    const receipt = randomUUID()
    const observed = [fixture ? "component: " + name : "app: " + url.pathname]
    for (const [op, selector, value] of steps) {
      const el = page.locator(selector)
      const desc = op + " " + selector
      try {
        if (op === "click") await el.click()
        if (op === "fill") await el.fill(value)
        if (op === "visible") await el.waitFor({ state: "visible" })
        if (op === "text")
          await el
            .filter({ hasText: value })
            .first()
            .waitFor({ state: "visible" })
        if (op === "count") {
          const n = await el.count()
          if (n !== value) throw Error("expected " + value + ", got " + n)
        }
        observed.push(
          desc + (op === "text" || op === "count" ? " = " + value : "")
        )
      } catch (e) {
        return {
          status: "fail",
          component: fixture,
          receipt,
          evidence: desc + ": " + e.message.split("\n")[0],
        }
      }
    }
    return {
      status: "pass",
      component: fixture,
      receipt,
      evidence: observed.join(" → "),
    }
  } finally {
    await instance.close()
  }
}

if (name === "--list") {
  console.log(
    JSON.stringify({
      cases: ["browser", "desktop", ...cases()],
      browser:
        "CODEG_QA_URL, X-Codeg-Candidate, --steps JSON, optional CODEG_PLAYWRIGHT_PATH",
      desktop: "CODEG_DESKTOP_RECEIPT JSON",
    })
  )
} else {
  const kind = name === "desktop" ? "desktop" : "browser"
  let result
  try {
    if (!/^R[1-8]$/.test(requirement)) throw Error("Invalid requirement id")
    if (!Number.isSafeInteger(version) || version < 1)
      throw Error("Invalid requirement version")
    if (!/^[a-f0-9]{64}$/.test(candidate))
      throw Error("Expected --candidate <worktree fingerprint>")
    result = kind === "desktop" ? desktop() : await browser()
    if (kind === "browser") {
      const folder = join(process.cwd(), "logs", "dev-qa")
      if (existsSync(".git")) {
        execFileSync(
          "git",
          [
            "check-ignore",
            "-q",
            "--",
            "logs/dev-qa/" + result.receipt + ".json",
          ],
          { windowsHide: true }
        )
      }
      mkdirSync(folder, { recursive: true })
      writeFileSync(
        join(folder, result.receipt + ".json"),
        JSON.stringify({
          case: name,
          kind,
          candidate,
          version,
          requirement,
          ...result,
        }),
        { flag: "wx" }
      )
    }
  } catch (e) {
    result = {
      status: "unverified",
      evidence: e.message.split("\n")[0],
      receipt: null,
    }
  }
  console.log(
    JSON.stringify({
      case: name,
      kind,
      candidate,
      version,
      requirement,
      ...result,
    })
  )
  process.exitCode = { pass: 0, fail: 1, unverified: 2 }[result.status]
}
