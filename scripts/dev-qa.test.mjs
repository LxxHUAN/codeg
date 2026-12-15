import assert from "node:assert/strict"
import { spawnSync, execFile } from "node:child_process"
import { createServer } from "node:http"
import { createRequire } from "node:module"
import { mkdtempSync, readFileSync, writeFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { fileURLToPath } from "node:url"

const candidate = "a".repeat(64)
const script = fileURLToPath(new URL("dev-qa.mjs", import.meta.url))
function run(args, env = {}) {
  const r = spawnSync(process.execPath, [script, ...args], {
    env: {
      ...process.env,
      CODEG_DESKTOP_RECEIPT: "",
      CODEG_QA_URL: "",
      ...env,
    },
    encoding: "utf8",
  })
  const result = JSON.parse(r.stdout)
  assert.equal(r.status, { pass: 0, fail: 1, unverified: 2 }[result.status])
  return result
}

test("no test target, unknown case or missing evidence cannot pass", () => {
  for (const name of ["browser", "desktop", "unknown"]) {
    assert.equal(run([name, "--candidate", candidate]).status, "unverified")
  }
})

test("only a complete desktop observation for this candidate counts", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "codeg-qa-"))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const path = join(dir, "result.json")
  const check = (data) => {
    writeFileSync(path, JSON.stringify(data))
    return run(["desktop", "--candidate", candidate], {
      CODEG_DESKTOP_RECEIPT: path,
    }).status
  }
  const valid = {
    kind: "desktop",
    version: 1,
    requirement: "R1",
    candidate,
    status: "pass",
    evidence: "click A → B visible",
    receipt: "run-7",
  }
  assert.equal(check(valid), "pass")
  assert.equal(check({ ...valid, status: "fail" }), "fail")
  for (const changed of [
    { candidate: "b".repeat(64) },
    { kind: "browser" },
    { version: 2 },
    { requirement: "R2" },
    { evidence: " " },
    { receipt: "" },
    { status: "ok" },
  ]) {
    assert.equal(check({ ...valid, ...changed }), "unverified")
  }
})

let hasBrowser = true
try {
  createRequire(import.meta.url).resolve(
    process.env.CODEG_PLAYWRIGHT_PATH || "playwright"
  )
} catch {
  hasBrowser = false
}
test(
  "real pointer and assertions distinguish duplicate UI, fix and stale build",
  { skip: !hasBrowser },
  async (t) => {
    let build = candidate
    let copies = 2
    const server = createServer((_, res) => {
      res.writeHead(200, {
        "content-type": "text/html",
        "x-codeg-candidate": build,
      })
      res.end(
        "<button onclick=\"document.body.insertAdjacentHTML('beforeend', '<nav>Members</nav>'.repeat(" +
          copies +
          '))">Refresh</button>'
      )
    })
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve))
    t.after(() => server.close())
    const env = {
      ...process.env,
      CODEG_QA_URL: "http://127.0.0.1:" + server.address().port,
    }
    const cwd = mkdtempSync(join(tmpdir(), "codeg-browser-"))
    t.after(() => rmSync(cwd, { recursive: true, force: true }))
    const args = [
      script,
      "browser",
      "--candidate",
      candidate,
      "--steps",
      JSON.stringify([
        ["click", "button"],
        ["text", "nav", "Members"],
        ["count", "nav", 1],
      ]),
    ]
    const check = () =>
      new Promise((resolve, reject) => {
        execFile(process.execPath, args, { env, cwd }, (err, stdout) => {
          if (!stdout) return reject(err)
          resolve(JSON.parse(stdout))
        })
      })
    assert.equal((await check()).status, "fail")
    copies = 1
    const result = await check()
    assert.equal(result.status, "pass")
    assert.deepEqual(
      JSON.parse(
        readFileSync(
          join(cwd, "logs", "dev-qa", result.receipt + ".json"),
          "utf8"
        )
      ),
      result
    )
    build = "b".repeat(64)
    assert.equal((await check()).status, "unverified")
  }
)
