import assert from "node:assert/strict"
import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"
import { spawn } from "node:child_process"
import { EventEmitter, once } from "node:events"
import { createInterface } from "node:readline"
import { PassThrough } from "node:stream"
import test from "node:test"
import { fileURLToPath } from "node:url"
import {
  runAcpRelay,
  WorkBuddyStartupError,
} from "../resources/workbuddy-acp/relay.mjs"
import { connectWorkbuddyBroker } from "../resources/workbuddy-acp/workbuddyBroker.mjs"
import { WorkbuddyHostConnection } from "../resources/workbuddy-acp/workbuddyHost.mjs"
import * as workbuddyNative from "../resources/workbuddy-acp/workbuddyNative.mjs"

const { connectOrStartDesktop } = workbuddyNative

test("cold-start 0-byte or truncated endpoint.json yields retryable E_DISCOVERY_INCOMPLETE, while bad pipe stays E_ENDPOINT_UNTRUSTED", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "wb-race-test-"))
  const wbipc = path.join(dir, "wbipc")
  fs.mkdirSync(wbipc, { recursive: true, mode: 0o700 })
  const endpointFile = path.join(wbipc, "endpoint.json")
  try {
    fs.writeFileSync(endpointFile, "", { mode: 0o600 })
    await assert.rejects(
      connectWorkbuddyBroker(dir, AbortSignal.timeout(2000)),
      { code: "E_DISCOVERY_INCOMPLETE" }
    )

    fs.writeFileSync(endpointFile, '{"endpoint":"', { mode: 0o600 })
    await assert.rejects(
      connectWorkbuddyBroker(dir, AbortSignal.timeout(2000)),
      { code: "E_DISCOVERY_INCOMPLETE" }
    )

    fs.writeFileSync(
      endpointFile,
      JSON.stringify({
        endpoint: "http://evil.invalid",
        ticket: "A".repeat(43),
      }),
      { mode: 0o600 }
    )
    await assert.rejects(
      connectWorkbuddyBroker(dir, AbortSignal.timeout(2000)),
      { code: "E_ENDPOINT_UNTRUSTED" }
    )
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("connectOrStartDesktop retries through E_DISCOVERY_INCOMPLETE, E_HANDSHAKE_TIMEOUT and E_DISCONNECTED during cold start", async () => {
  const signal = AbortSignal.timeout(3000)
  let attempts = 0
  let starts = 0
  const connect = async () => {
    attempts++
    if (attempts === 1)
      throw Object.assign(new Error(), { code: "E_DISCOVERY_MISSING" })
    if (attempts === 2)
      throw Object.assign(new Error(), { code: "E_DISCOVERY_INCOMPLETE" })
    if (attempts === 3)
      throw Object.assign(new Error(), { code: "E_HANDSHAKE_TIMEOUT" })
    if (attempts === 4)
      throw Object.assign(new Error(), { code: "E_DISCONNECTED" })
    return "ready"
  }
  assert.equal(
    await connectOrStartDesktop(connect, () => starts++, signal, 1),
    "ready"
  )
  assert.equal(starts, 1)
  assert.equal(attempts, 5)
})

test("starts WorkBuddy once on a cold connection, and reuses a ready desktop", async () => {
  const signal = AbortSignal.timeout(3000)
  let attempts = 0
  let starts = 0
  const connect = async () => {
    if (++attempts < 3)
      throw Object.assign(new Error(), { code: "E_DISCOVERY_MISSING" })
    return "ready"
  }
  const start = () => {
    starts++
  }
  assert.equal(await connectOrStartDesktop(connect, start, signal, 1), "ready")
  assert.equal(await connectOrStartDesktop(connect, start, signal, 1), "ready")
  assert.equal(starts, 1)
})

test("a rejected broker is not restarted and cancellation stops polling", async () => {
  const controller = new AbortController()
  let starts = 0
  const fail = (code) => () => {
    throw Object.assign(new Error(), { code })
  }
  await assert.rejects(
    connectOrStartDesktop(
      fail("E_SOCKET_FORBIDDEN"),
      () => starts++,
      controller.signal
    ),
    { code: "E_SOCKET_FORBIDDEN" }
  )
  assert.equal(starts, 0)
  await assert.rejects(
    connectOrStartDesktop(
      fail("E_SOCKET_UNAVAILABLE"),
      () => controller.abort(),
      controller.signal,
      1
    ),
    { name: "AbortError" }
  )
})

test("the real desktop launch gate blocks spawn and explicit 0 allows it", async (t) => {
  const key = "CODEG_WORKBUDDY_NO_AUTO_LAUNCH"
  const inherited = process.env[key]
  const electronMode = process.env.ELECTRON_RUN_AS_NODE
  t.after(() => {
    if (inherited === undefined) delete process.env[key]
    else process.env[key] = inherited
    if (electronMode === undefined) delete process.env.ELECTRON_RUN_AS_NODE
    else process.env.ELECTRON_RUN_AS_NODE = electronMode
  })
  process.env.ELECTRON_RUN_AS_NODE = "1"
  const { launchDesktop } = workbuddyNative
  assert.equal(typeof launchDesktop, "function")
  const runtime = { command: path.resolve("WorkBuddy.exe") }
  const spawnDesktop = t.mock.fn(() => {
    const child = new EventEmitter()
    child.unref = () => {}
    queueMicrotask(() => child.emit("spawn"))
    return child
  })
  const unavailable = (code) => async () => {
    throw Object.assign(new Error(), { code })
  }
  const signal = AbortSignal.timeout(1000)
  const launch = () => launchDesktop(runtime, spawnDesktop)

  for (const setting of ["1", "TrUe"]) {
    process.env[key] = setting
    await assert.rejects(
      connectOrStartDesktop(
        unavailable("E_SOCKET_UNAVAILABLE"),
        launch,
        signal
      ),
      { code: "workbuddy_desktop_required" }
    )
    for (const code of [
      "E_SOCKET_FORBIDDEN",
      "E_ENDPOINT_UNTRUSTED",
      "E_SERVER_PROOF_INVALID",
      "E_HANDSHAKE_TIMEOUT",
    ]) {
      const failure = Object.assign(new Error(`Broker error: ${code}`), {
        code,
      })
      await assert.rejects(
        connectOrStartDesktop(() => Promise.reject(failure), launch, signal),
        (error) => error === failure
      )
    }
    assert.equal(
      await connectOrStartDesktop(async () => "ready", launch, signal),
      "ready"
    )
  }
  assert.equal(spawnDesktop.mock.callCount(), 0)

  process.env[key] = "0"
  await launch()
  assert.equal(spawnDesktop.mock.callCount(), 1)
  assert.equal(
    spawnDesktop.mock.calls[0].arguments[2].env.ELECTRON_RUN_AS_NODE,
    undefined
  )
})

test("the relay keeps the WorkBuddy desktop-required marker in JSON-RPC error data", async () => {
  const { input, output, messages } = stdio()
  const run = runAcpRelay(input, output, async () => {
    throw new WorkBuddyStartupError("Start WorkBuddy desktop.", -32603, {
      code: "workbuddy_desktop_required",
    })
  })
  input.write('{"jsonrpc":"2.0","id":7,"method":"initialize"}\n')
  await run
  assert.deepEqual(messages()[0].error, {
    code: -32603,
    message: "Start WorkBuddy desktop.",
    data: { code: "workbuddy_desktop_required" },
  })
})

test(
  "the Windows stdio bridge reports the coded failure with desktop auto-launch off",
  {
    skip: process.platform !== "win32",
    timeout: 7000,
  },
  async (t) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "wb-no-desktop-test-"))
    t.after(() => fs.rmdirSync(dir))
    const bridge = spawn(
      process.execPath,
      [
        fileURLToPath(
          new URL("../resources/workbuddy-acp/bridge.mjs", import.meta.url)
        ),
      ],
      {
        env: {
          ...process.env,
          WORKBUDDY_HOME: dir,
          CODEG_WORKBUDDY_NO_AUTO_LAUNCH: "1",
        },
        signal: AbortSignal.timeout(5000),
      }
    )
    const closed = once(bridge, "close")
    const jsonl = createInterface({ input: bridge.stdout })
    try {
      bridge.stdin.write('{"jsonrpc":"2.0","id":9,"method":"initialize"}\n')
      const [line] = await Promise.race([
        once(jsonl, "line"),
        closed.then(() => assert.fail("The bridge exited before replying")),
      ])
      const response = JSON.parse(line)
      assert.equal(response.id, 9)
      assert.deepEqual(response.error.data, {
        code: "workbuddy_desktop_required",
      })
    } finally {
      bridge.stdin.end()
      jsonl.close()
      await closed
    }
  }
)

function stdio() {
  const input = new PassThrough()
  const output = new PassThrough()
  let received = ""
  output.setEncoding("utf8")
  output.on("data", (chunk) => (received += chunk))
  return {
    input,
    output,
    messages: () => received.trim().split("\n").filter(Boolean).map(JSON.parse),
  }
}

test("passes streamed WorkBuddy updates and JSON-RPC responses through Codeg stdio", async () => {
  const { input, output, messages } = stdio()
  let disposed = false
  let completed
  const run = runAcpRelay(input, output, async (publish) => ({
    async send(request) {
      assert.equal(request.method, "session/prompt")
      publish({
        jsonrpc: "2.0",
        method: "session/update",
        params: { data: "chunk" },
      })
      publish({
        jsonrpc: "2.0",
        id: request.id,
        result: { stopReason: "end_turn" },
      })
      completed = true
      input.end()
    },
    async dispose() {
      disposed = true
    },
  }))
  input.write('{"jsonrpc":"2.0","id":7,"method":"session/prompt"}\n')
  await run
  assert.equal(completed, true)
  assert.deepEqual(messages(), [
    { jsonrpc: "2.0", method: "session/update", params: { data: "chunk" } },
    { jsonrpc: "2.0", id: 7, result: { stopReason: "end_turn" } },
  ])
  assert.equal(disposed, true)
})

test("startup rejection returns a matching ACP error instead of silently dropping the request", async () => {
  const { input, output, messages } = stdio()
  const run = runAcpRelay(input, output, async () => {
    throw new WorkBuddyStartupError("请先打开并登录 WorkBuddy。", -32000)
  })
  input.write('{"jsonrpc":"2.0","id":3,"method":"initialize"}\n')
  await run
  assert.deepEqual(messages(), [
    {
      jsonrpc: "2.0",
      id: 3,
      error: { code: -32000, message: "请先打开并登录 WorkBuddy。" },
    },
  ])
})

test(
  "a failed WorkBuddy POST returns an ACP error and leaves the event stream open",
  { timeout: 3000 },
  async () => {
    const { input, output, messages } = stdio()
    const run = runAcpRelay(input, output, async (publish, disconnect) => {
      const host = new WorkbuddyHostConnection(
        new URL("http://127.0.0.1"),
        publish,
        disconnect
      )
      host.request = async (method, pathname, body) => {
        assert.equal(method, "POST")
        assert.equal(pathname, "/api/v1/acp")
        const request = JSON.parse(body)
        if (request.id === 8) throw new Error("WorkBuddy HTTP 500")
        publish({
          jsonrpc: "2.0",
          id: request.id,
          result: { stopReason: "end_turn" },
        })
      }
      return host
    })
    output.on("data", () => {
      const last = messages().at(-1)
      if (last.id === 8)
        input.write('{"jsonrpc":"2.0","id":9,"method":"session/prompt"}\n')
      if (last.id === 9) input.end()
    })
    input.write('{"jsonrpc":"2.0","id":8,"method":"session/prompt"}\n')
    await run
    assert.equal(messages()[0]?.id, 8)
    assert.equal(messages()[0]?.error?.code, -32603)
    assert.deepEqual(messages()[1], {
      jsonrpc: "2.0",
      id: 9,
      result: { stopReason: "end_turn" },
    })
  }
)
