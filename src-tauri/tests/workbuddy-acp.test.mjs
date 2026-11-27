import assert from "node:assert/strict"
import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"
import { PassThrough } from "node:stream"
import test from "node:test"
import {
  runAcpRelay,
  WorkBuddyStartupError,
} from "../resources/workbuddy-acp/relay.mjs"
import { connectWorkbuddyBroker } from "../resources/workbuddy-acp/workbuddyBroker.mjs"
import { WorkbuddyHostConnection } from "../resources/workbuddy-acp/workbuddyHost.mjs"
import { connectOrStartDesktop } from "../resources/workbuddy-acp/workbuddyNative.mjs"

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
