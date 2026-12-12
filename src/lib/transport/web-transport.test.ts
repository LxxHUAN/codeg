import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"
import { WebTransport } from "./web-transport"

// Minimal controllable WebSocket stand-in: records instances and lets the test
// drive the lifecycle (open / __ready__ frame / drop) deterministically. The
// real browser WS is event-driven and opaque; this exposes the transitions the
// state machine reacts to.
class MockWebSocket {
  static OPEN = 1
  static CONNECTING = 0
  static CLOSING = 2
  static CLOSED = 3
  static instances: MockWebSocket[] = []
  readyState = MockWebSocket.CONNECTING
  onopen: (() => void) | null = null
  onmessage: ((ev: { data: string }) => void) | null = null
  onclose: (() => void) | null = null
  onerror: (() => void) | null = null
  sent: string[] = []
  constructor(
    public url: string,
    public protocols?: string | string[]
  ) {
    MockWebSocket.instances.push(this)
  }
  send(data: string) {
    this.sent.push(data)
  }
  close() {
    this.readyState = MockWebSocket.CLOSED
  }
  // ── test drivers ──
  open() {
    this.readyState = MockWebSocket.OPEN
    this.onopen?.()
  }
  ready(onmessage = this.onmessage) {
    onmessage?.({
      data: JSON.stringify({ channel: "__ready__", payload: null }),
    })
  }
  drop() {
    this.readyState = MockWebSocket.CLOSED
    this.onclose?.()
  }
}

function lastWs(): MockWebSocket {
  return MockWebSocket.instances[MockWebSocket.instances.length - 1]
}

let fetchMock: Mock

beforeEach(() => {
  vi.useFakeTimers()
  MockWebSocket.instances = []
  vi.stubGlobal("WebSocket", MockWebSocket)
  localStorage.setItem("codeg_token", "tok")
  fetchMock = vi.fn()
  vi.stubGlobal("fetch", fetchMock)
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  vi.useRealTimers()
  localStorage.clear()
})

// Bring a fresh transport to the application-ready "connected" state.
// `eventStream()` synchronously triggers the WS connect (no await, unlike
// `subscribe()`), which keeps the timer/promise interleaving simple.
function connectReady() {
  const t = new WebTransport("http://localhost")
  t.eventStream()
  const ws = lastWs()
  ws.open()
  ws.ready()
  return { t, ws }
}

const ok200 = () => ({ status: 200, ok: true, json: async () => ({}) })
// Codeg's own 401 carries its bearer challenge (`web/auth.rs`); a 401 from an
// identity-aware proxy in front of it carries the proxy's challenge instead.
const resp401 = () => ({
  status: 401,
  ok: false,
  headers: new Headers({ "WWW-Authenticate": 'Bearer realm="codeg"' }),
  json: async () => ({}),
})
const proxy401 = () => ({
  status: 401,
  ok: false,
  headers: new Headers({
    "WWW-Authenticate":
      'Cloudflare-Access resource_metadata="https://example.test/.well-known/x"',
  }),
  json: async () => ({}),
})

function trackReady(t: WebTransport, withSubscription = false) {
  const settled = vi.fn()
  void t.waitForReady().then(settled)
  if (withSubscription) void t.subscribe("folders", vi.fn()).then(settled)
  return settled
}

async function expectSettled(count: number, waiters: Mock[], ms = 0) {
  await vi.advanceTimersByTimeAsync(ms)
  for (const waiter of waiters) expect.soft(waiter).toHaveBeenCalledTimes(count)
}

describe("WebTransport connection state machine", () => {
  it("starts connected and waits through two drops for the first __ready__", async () => {
    const t = new WebTransport("http://localhost")
    const onReconnect = vi.fn()
    const onReady = vi.fn()
    t.onReconnect(onReconnect)
    t.onReady(onReady)
    expect(t.getConnectionSnapshot()).toBe("connected")

    vi.spyOn(console, "warn").mockImplementation(() => {})
    const settled = trackReady(t, true)
    lastWs().open()
    await expectSettled(0, [settled])
    fetchMock.mockResolvedValue(ok200())
    // Advance to 999ms, 1000ms, 2999ms, and 3000ms.
    for (const [checkpoint, ms] of [999, 1, 1999, 1].entries()) {
      if (checkpoint % 2 === 0) lastWs().drop()
      await vi.advanceTimersByTimeAsync(ms)
      expect(fetchMock).toHaveBeenCalledTimes([0, 1, 1, 2][checkpoint])
      expect(MockWebSocket.instances).toHaveLength([1, 2, 2, 3][checkpoint])
    }
    const ws = lastWs()
    ws.open()
    await expectSettled(0, [settled])
    ws.ready()
    await expectSettled(2, [settled])
    // First ready = initial connect, not a reconnect.
    await expectSettled(0, [vi.mocked(console.warn), onReconnect], 2000)
    expect(vi.getTimerCount()).toBe(0)

    expect(t.getConnectionSnapshot()).toBe("connected")
    expect(onReady).toHaveBeenCalledTimes(1)
  })

  it("treats a dropped socket as reconnecting — never logs out or wipes the token", () => {
    const { t, ws } = connectReady()

    ws.drop()

    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    // The token survives a transient drop (this is the whole point of the fix).
    expect(localStorage.getItem("codeg_token")).toBe("tok")
    // Probe is scheduled on backoff, not fired synchronously.
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it.each([false, true])("reconnects on 200 (manual: %s)", async (manual) => {
    const { t, ws } = connectReady()
    const onReconnect = vi.fn()
    const onReady = vi.fn()
    t.onReconnect(onReconnect)
    t.onReady(onReady)
    const { onmessage, onerror, onclose } = ws
    fetchMock.mockImplementation(
      () => new Promise((resolve) => setTimeout(() => resolve(ok200()), 1))
    )

    if (manual) t.reconnectNow()
    else ws.drop()
    const ready = trackReady(t)
    expect(fetchMock).toHaveBeenCalledTimes(manual ? 1 : 0)
    await vi.advanceTimersByTimeAsync(manual ? 1 : 1001)

    expect(fetchMock).toHaveBeenCalledWith(
      "http://localhost/api/health",
      expect.objectContaining({ method: "POST" })
    )
    const ws2 = lastWs()
    expect(ws2).not.toBe(ws) // a fresh socket was opened

    ws2.open()
    await expectSettled(0, [ready])
    if (manual) {
      onerror?.()
      expect.soft(ws2.readyState).toBe(MockWebSocket.OPEN)
      onclose?.()
      ws.ready(onmessage)
      await expectSettled(0, [ready, onReady, onReconnect])
    }
    ws2.ready()
    await expectSettled(1, [ready, onReady, onReconnect])
    expect(t.getConnectionSnapshot()).toBe("connected")
    expect(vi.getTimerCount()).toBe(0)
  })

  it("enters unauthorized on a 401 probe and stops retrying (token left intact)", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockResolvedValue(resp401())

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)

    expect(t.getConnectionSnapshot()).toBe("unauthorized")
    // markUnauthorized must NOT clear the token — only the user's "Go to
    // login" action does, so a spurious 401 can't silently wipe a session.
    expect(localStorage.getItem("codeg_token")).toBe("tok")

    const callsSoFar = fetchMock.mock.calls.length
    await vi.advanceTimersByTimeAsync(60_000)
    expect(fetchMock.mock.calls.length).toBe(callsSoFar) // no further probing
  })

  it("stays reconnecting on an unreachable probe and keeps backing off", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockRejectedValue(new TypeError("Failed to fetch"))

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000) // first probe fails
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    const calls1 = fetchMock.mock.calls.length

    await vi.advanceTimersByTimeAsync(2000) // second backoff tick (2s)
    expect(fetchMock.mock.calls.length).toBeGreaterThan(calls1)
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
  })

  it("reconnectNow() probes immediately without waiting for backoff", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockResolvedValue(ok200())

    ws.drop() // schedules a probe at 1s
    const ready = trackReady(t)
    t.reconnectNow() // should fire one now and cancel the scheduled one
    await vi.advanceTimersByTimeAsync(0)

    expect(fetchMock).toHaveBeenCalledTimes(1)
    const ws2 = lastWs()
    ws2.open()
    await expectSettled(0, [ready])
    ws2.ready()
    await expectSettled(1, [ready])
    expect(t.getConnectionSnapshot()).toBe("connected")
  })

  it("de-dupes concurrent probes (a button mash fires a single fetch)", () => {
    const { t, ws } = connectReady()
    // A probe that never settles, so the in-flight guard stays set.
    fetchMock.mockReturnValue(new Promise(() => {}))

    ws.drop()
    t.reconnectNow()
    t.reconnectNow()

    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it("aborts a hung probe at the timeout and resumes reconnecting", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockImplementation(
      (_url: string, opts: { signal: AbortSignal }) =>
        new Promise((_resolve, reject) => {
          opts.signal.addEventListener("abort", () =>
            reject(new DOMException("Aborted", "AbortError"))
          )
        })
    )

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000) // probe starts, fetch hangs
    expect(t.getConnectionSnapshot()).toBe("reconnecting")

    await vi.advanceTimersByTimeAsync(8000) // HEALTH_PROBE_TIMEOUT_MS → abort
    expect(t.getConnectionSnapshot()).toBe("reconnecting") // recovered, not hung
  })

  it("ignores a late onclose after destroy() and schedules nothing", async () => {
    const { t, ws } = connectReady()
    const lateClose = ws.onclose // capture before destroy detaches it

    t.destroy()
    lateClose?.() // simulate the browser's async close landing post-destroy

    expect(t.getConnectionSnapshot()).toBe("connected") // guard short-circuits
    await vi.advanceTimersByTimeAsync(60_000)
    expect(fetchMock).not.toHaveBeenCalled() // no backoff was scheduled
  })

  it("keeps waiters through a synchronous 401 from a connection listener", async () => {
    const { t, ws } = connectReady()
    const listener = vi.fn(() => {
      if (t.getConnectionSnapshot() === "connected") {
        unsub()
        t.markUnauthorized()
      }
    })
    const unsub = t.subscribeConnection(listener)

    ws.drop()
    expect(listener).toHaveBeenCalledTimes(1) // connected → reconnecting

    fetchMock.mockResolvedValue(ok200())
    const ready = trackReady(t)
    for (const releases of [0, 1]) {
      t.reconnectNow()
      await vi.advanceTimersByTimeAsync(0)
      lastWs().open()
      await expectSettled(0, [ready])
      lastWs().ready()
      await expectSettled(releases, [ready])
    }
    expect(listener).toHaveBeenCalledTimes(2)
  })

  it("ignores a probe that resolves 200 after a definitive 401 (no resurrection)", async () => {
    const { t, ws } = connectReady()
    let resolveProbe: (v: unknown) => void = () => {}
    fetchMock.mockReturnValue(
      new Promise((resolve) => {
        resolveProbe = resolve
      })
    )

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000) // probe starts, stays pending
    expect(t.getConnectionSnapshot()).toBe("reconnecting")

    // A definitive 401 arrives via another path while the probe is in flight.
    t.markUnauthorized()
    expect(t.getConnectionSnapshot()).toBe("unauthorized")

    // The stale probe now resolves 200 — it must NOT reopen the socket.
    resolveProbe(ok200())
    await vi.advanceTimersByTimeAsync(0)
    expect(t.getConnectionSnapshot()).toBe("unauthorized")
    expect(MockWebSocket.instances).toHaveLength(1) // no second socket opened

    const calls = fetchMock.mock.calls.length
    await vi.advanceTimersByTimeAsync(60_000)
    expect(fetchMock.mock.calls.length).toBe(calls) // no further probing
  })

  it("treats a token cleared between probe and reconnect as unauthorized", async () => {
    const { t, ws } = connectReady()
    // The probe succeeds, but the token is gone by the time connectWs runs
    // (e.g. a logout in another tab landed mid-probe).
    fetchMock.mockImplementation(async () => {
      localStorage.removeItem("codeg_token")
      return ok200()
    })

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)

    // Must not dead-end in "reconnecting" with no socket and no timer.
    expect(t.getConnectionSnapshot()).toBe("unauthorized")
  })

  it("releases waiters on destroy after the first connect fails", async () => {
    const t = new WebTransport("http://localhost")
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const settled = trackReady(t, true)
    const ws = lastWs()
    const { onopen, onmessage, onerror, onclose } = ws

    ws.drop() // closes before it ever opened or readied
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    expect(localStorage.getItem("codeg_token")).toBe("tok") // token preserved
    t.destroy()
    await expectSettled(2, [settled])
    onopen?.()
    ws.ready(onmessage)
    onerror?.()
    onclose?.()
    await expectSettled(1, [trackReady(t)])
    t.destroy()
    await vi.advanceTimersByTimeAsync(60_000)
    expect.soft(t.getConnectionSnapshot()).toBe("reconnecting")
    expect.soft(warn).not.toHaveBeenCalled()
    expect(fetchMock).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it("sends X-Requested-With on health probes so a proxy answers 401, not a redirect", async () => {
    const { ws } = connectReady()
    fetchMock.mockResolvedValue(ok200())

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)

    const [, init] = fetchMock.mock.calls[0]
    expect(init.headers).toMatchObject({
      Authorization: "Bearer tok",
      "X-Requested-With": "XMLHttpRequest",
    })
  })

  it("enters proxyUnauthorized on a 401 without Codeg's challenge, keeps the token, stops retrying", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockResolvedValue(proxy401())

    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)

    expect(t.getConnectionSnapshot()).toBe("proxyUnauthorized")
    // The Codeg token is still valid; only the proxy's session expired.
    expect(localStorage.getItem("codeg_token")).toBe("tok")

    const callsSoFar = fetchMock.mock.calls.length
    await vi.advanceTimersByTimeAsync(60_000)
    expect(fetchMock.mock.calls.length).toBe(callsSoFar)
  })

  it.each([
    ["unauthorized", resp401],
    ["proxyUnauthorized", proxy401],
  ] as const)("waits after a live call enters %s", async (state, response) => {
    const { t, ws } = connectReady()
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    fetchMock.mockResolvedValueOnce(response())
    await expect(t.call("x")).rejects.toThrow("Unauthorized")
    expect(ws.readyState).toBe(MockWebSocket.CLOSED)
    expect(t.getConnectionSnapshot()).toBe(state)
    expect(localStorage.getItem("codeg_token")).toBe("tok")
    const ready = trackReady(t)
    await expectSettled(0, [ready], 4999)
    await expectSettled(1, [ready], 1)
    expect.soft(warn).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(55_000)
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it("expires only the waiter whose own deadline has elapsed", async () => {
    const t = new WebTransport("http://localhost")
    t.eventStream()
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const first = trackReady(t)
    await vi.advanceTimersByTimeAsync(1000)
    const second = trackReady(t)
    await expectSettled(1, [first], 4000)
    expect(second).not.toHaveBeenCalled()
    expect(warn).toHaveBeenCalledTimes(1)
    lastWs().ready()
    await expectSettled(1, [second])
    expect(vi.getTimerCount()).toBe(0)
    await vi.advanceTimersByTimeAsync(1000)
    expect(warn).toHaveBeenCalledTimes(1)
  })
})

describe("WebTransport.call", () => {
  it("sends X-Requested-With alongside the bearer token", async () => {
    const t = new WebTransport("http://localhost")
    fetchMock.mockResolvedValue({
      status: 200,
      ok: true,
      text: async () => "{}",
    })

    await t.call("list_things")

    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe("http://localhost/api/list_things")
    expect(init.headers).toMatchObject({
      Authorization: "Bearer tok",
      "X-Requested-With": "XMLHttpRequest",
    })
  })

  it("classifies a 401 by its challenge: Codeg's → unauthorized, a proxy's → proxyUnauthorized", async () => {
    const codeg = new WebTransport("http://localhost")
    fetchMock.mockResolvedValueOnce(resp401())
    await expect(codeg.call("x")).rejects.toThrow("Unauthorized")
    expect(codeg.getConnectionSnapshot()).toBe("unauthorized")

    const proxied = new WebTransport("http://localhost")
    fetchMock.mockResolvedValueOnce(proxy401())
    await expect(proxied.call("x")).rejects.toThrow("Unauthorized")
    expect(proxied.getConnectionSnapshot()).toBe("proxyUnauthorized")
  })

  it("aborts the request when the caller cancels it, rejecting with the cancel, not a timeout", async () => {
    const t = new WebTransport("http://localhost")
    let requestSignal: AbortSignal | undefined
    fetchMock.mockImplementation(
      (_url: string, opts: { signal: AbortSignal }) =>
        new Promise((_resolve, reject) => {
          requestSignal = opts.signal
          opts.signal.addEventListener("abort", () =>
            reject(new DOMException("Aborted", "AbortError"))
          )
        })
    )
    const controller = new AbortController()
    const pending = t.call("extensions_logs", {}, { signal: controller.signal })
    const outcome = pending.catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(0)
    expect(requestSignal?.aborted).toBe(false)

    controller.abort()
    const error = await outcome
    expect(requestSignal?.aborted).toBe(true)
    // The cancel's own reason, not "Request timed out".
    expect(error).toMatchObject({ name: "AbortError" })

    // Cancelled before it was sent: nothing is sent.
    const early = new AbortController()
    early.abort()
    await expect(
      t.call("extensions_logs", {}, { signal: early.signal })
    ).rejects.toMatchObject({ name: "AbortError" })
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })
})

describe("WebTransport signed in through a proxy (no token)", () => {
  beforeEach(() => {
    localStorage.removeItem("codeg_token")
    localStorage.setItem("codeg_proxy_auth", "1")
  })

  it("opens the event socket without a token protocol", () => {
    const t = new WebTransport("http://localhost")
    t.eventStream()
    expect(MockWebSocket.instances).toHaveLength(1)
    expect(lastWs().protocols).toEqual(["codeg-events"])
  })

  it("calls the API without an Authorization header", async () => {
    const t = new WebTransport("http://localhost")
    fetchMock.mockResolvedValue({
      status: 200,
      ok: true,
      text: async () => "{}",
    })
    await t.call("list_things")
    const [, init] = fetchMock.mock.calls[0]
    expect(init.headers).not.toHaveProperty("Authorization")
  })

  it("probes health after a drop instead of declaring the session gone", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockResolvedValue(ok200())
    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)
    expect(fetchMock).toHaveBeenCalled()
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
  })

  it("treats any 401 as the proxy's: a reload is the only way back in", async () => {
    const { t, ws } = connectReady()
    fetchMock.mockResolvedValue(resp401())
    ws.drop()
    await vi.advanceTimersByTimeAsync(1000)
    expect(t.getConnectionSnapshot()).toBe("proxyUnauthorized")
  })
})

// A browser that opens the workspace directly (a bookmark, a restored tab)
// holds neither a token nor the proxy mark, though a proxy in front of the
// server may already vouch for it: HTTP calls then succeed without either,
// so only asking the server can tell whether to open the event socket.
describe("WebTransport opened without any credential", () => {
  beforeEach(() => {
    localStorage.removeItem("codeg_token")
    localStorage.removeItem("codeg_proxy_auth")
  })

  it("asks the server, and opens the socket once a proxy admits the browser", async () => {
    fetchMock.mockResolvedValue(ok200())
    const t = new WebTransport("http://localhost")
    const handler = vi.fn()
    let resolved = false
    const subscribed = t.subscribe("folders", handler).then(() => {
      resolved = true
    })
    await vi.advanceTimersByTimeAsync(0)

    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe("/api/health")
    expect(init.headers).not.toHaveProperty("Authorization")
    expect(localStorage.getItem("codeg_proxy_auth")).toBe("1")
    expect(MockWebSocket.instances).toHaveLength(1)
    expect(lastWs().protocols).toEqual(["codeg-events"])

    // subscribe() still resolves only once the server-side receiver is in.
    lastWs().open()
    await vi.advanceTimersByTimeAsync(0)
    expect(resolved).toBe(false)
    lastWs().ready()
    await subscribed
    expect(resolved).toBe(true)
    lastWs().onmessage?.({
      data: JSON.stringify({ channel: "folders", payload: 1 }),
    })
    expect(handler).toHaveBeenCalledWith(1)
  })

  it("changes nothing when the server wants a token, and asks only once", async () => {
    fetchMock.mockResolvedValue(resp401())
    const t = new WebTransport("http://localhost")
    t.eventStream()
    await vi.advanceTimersByTimeAsync(0)
    await t.subscribe("folders", () => {})
    await vi.advanceTimersByTimeAsync(60_000)

    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(MockWebSocket.instances).toHaveLength(0)
    // No dialog: on the login page there is nothing to sign back in to.
    expect(t.getConnectionSnapshot()).toBe("connected")
    expect(localStorage.getItem("codeg_proxy_auth")).toBeNull()
  })

  it("asks again, quietly, while the server cannot be reached", async () => {
    fetchMock
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValue(ok200())
    const t = new WebTransport("http://localhost")
    t.eventStream()
    await vi.advanceTimersByTimeAsync(0)
    expect(MockWebSocket.instances).toHaveLength(0)
    expect(t.getConnectionSnapshot()).toBe("connected")

    await vi.advanceTimersByTimeAsync(1000)
    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(MockWebSocket.instances).toHaveLength(1)
  })

  it("stops asking once destroyed", async () => {
    fetchMock.mockRejectedValue(new TypeError("Failed to fetch"))
    const t = new WebTransport("http://localhost")
    t.eventStream()
    await vi.advanceTimersByTimeAsync(0)
    t.destroy()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })
})
