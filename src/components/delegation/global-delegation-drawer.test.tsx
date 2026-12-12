import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import type {
  DelegationObservabilityItem,
  DelegationObservabilityPage,
  DelegationObservabilityQuery,
  EventEnvelope,
} from "@/lib/types"
import { GlobalDelegationDrawer } from "./global-delegation-drawer"

const mocks = vi.hoisted(() => ({
  list: vi.fn(),
  open: vi.fn(),
  callbacks: new Map<string, () => void>(),
  acp: null as null | ((envelope: EventEnvelope) => void),
  reconnect: null as null | (() => void),
  onSwitch: null as null | (() => void),
  generation: 0,
}))

vi.mock("@/lib/api", () => ({ delegationListObservability: mocks.list }))
vi.mock("@/hooks/use-open-conversation-turn", () => ({
  useOpenConversationTurn: () => mocks.open,
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpEvent: (callback: typeof mocks.acp) => {
    mocks.acp = callback
  },
}))
vi.mock("@/lib/transport", () => ({
  getActiveTransportGeneration: () => mocks.generation,
  onActiveTransportChange: (callback: () => void) => {
    mocks.onSwitch = callback
    return () => {
      mocks.onSwitch = null
    }
  },
  getTransport: () => ({
    subscribe: async (name: string, handler: () => void) => {
      mocks.callbacks.set(name, handler)
      return () => {
        if (mocks.callbacks.get(name) === handler) mocks.callbacks.delete(name)
      }
    },
    onReconnect: (handler: () => void) => {
      mocks.reconnect = handler
      return () => {
        if (mocks.reconnect === handler) mocks.reconnect = null
      }
    },
  }),
}))

const t = messages.DelegationMonitor
const waiting: DelegationObservabilityItem = {
  id: "wait",
  kind: "todo_dispatch",
  status: "waiting_lock",
  folderId: 20,
  projectName: "Beta workspace",
  agentType: "claude",
  parentConversationId: 19,
  childConversationId: null,
  sourceTurnKey: "room-turn",
  roomId: "room-2",
  concurrencyUsed: null,
  concurrencyLimit: null,
  degradationReason: null,
  errorSummary: "workspace_lease_conflict",
  updatedAt: "2026-12-11T01:02:03Z",
}
const running: DelegationObservabilityItem = {
  ...waiting,
  id: "run",
  kind: "delegation",
  status: "running",
  folderId: 8,
  projectName: "Alpha workspace",
  agentType: "codex",
  parentConversationId: 7,
  childConversationId: 9,
  sourceTurnKey: "turn-7",
  roomId: null,
  concurrencyUsed: 1,
  concurrencyLimit: 2,
  degradationReason: "parallel_rollout_disabled",
  errorSummary: null,
}

const summary = {
  running: 1,
  queued: 0,
  waitingLock: 1,
  blockedApproval: 0,
  failedRetryable: 0,
}

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={messages} timeZone="UTC">
      <GlobalDelegationDrawer />
    </NextIntlClientProvider>
  )
}

const trigger = () => screen.getByRole("button", { name: t.title })

beforeEach(() => {
  mocks.callbacks.clear()
  mocks.generation = 0
  mocks.open.mockReset()
  mocks.open.mockResolvedValue(undefined)
  mocks.list.mockReset()
  mocks.list.mockImplementation(
    async (
      query: DelegationObservabilityQuery
    ): Promise<DelegationObservabilityPage> => ({
      items:
        query.limit === 1
          ? []
          : [running, waiting].filter(
              (item) => !query.status || item.status === query.status
            ),
      summary,
      nextOffset: query.offset === 0 && !query.status ? 25 : null,
    })
  )
})

afterEach(() => {
  vi.useRealTimers()
})

describe("Global delegation drawer", () => {
  it("reads a compact badge, groups by project or agent, and filters with a bounded page", async () => {
    mount()
    expect(mocks.list).toHaveBeenCalledWith({ limit: 1 })
    await within(trigger()).findByText("2")
    fireEvent.click(trigger())
    expect(
      await screen.findByRole("heading", { name: "Alpha workspace" })
    ).toBeVisible()
    expect(
      screen.getByRole("heading", { name: "Beta workspace" })
    ).toBeVisible()
    expect(screen.getByText("Session #7 · 1 of 2 slots in use")).toBeVisible()
    expect(screen.getByText(/Parallel dispatch is disabled/)).toBeVisible()

    fireEvent.change(screen.getByLabelText(t.groupBy), {
      target: { value: "agent" },
    })
    expect(screen.getByRole("heading", { name: /codex/i })).toBeVisible()
    expect(screen.getByRole("heading", { name: /claude/i })).toBeVisible()
    expect(
      screen.queryByRole("heading", { name: "Alpha workspace" })
    ).not.toBeInTheDocument()
    fireEvent.change(screen.getByLabelText(t.filterStatus), {
      target: { value: "waiting_lock" },
    })
    await waitFor(() =>
      expect(mocks.list).toHaveBeenLastCalledWith({
        limit: 25,
        offset: 0,
        status: "waiting_lock",
      })
    )
    expect(
      await screen.findByText(/The workspace is locked by another task/)
    ).toBeVisible()
    expect(
      screen.queryByRole("heading", { name: /codex/i })
    ).not.toBeInTheDocument()
  })

  it("pages results and links directly to the source turn and child session", async () => {
    mount()
    fireEvent.click(trigger())
    await screen.findByRole("heading", { name: "Alpha workspace" })
    fireEvent.click(screen.getByRole("button", { name: t.next }))
    expect(mocks.list).toHaveBeenLastCalledWith({
      limit: 25,
      offset: 25,
      status: undefined,
    })
    let alpha = await screen.findByRole("heading", { name: "Alpha workspace" })
    fireEvent.click(
      within(alpha.parentElement!).getByRole("button", {
        name: t.openSourceTurn,
      })
    )
    await waitFor(() =>
      expect(mocks.open).toHaveBeenCalledWith(
        7,
        "turn-7",
        null,
        running.updatedAt
      )
    )
    fireEvent.click(trigger())
    alpha = await screen.findByRole("heading", { name: "Alpha workspace" })
    fireEvent.click(
      within(alpha.parentElement!).getByRole("button", { name: t.openResult })
    )
    await waitFor(() =>
      expect(mocks.open).toHaveBeenCalledWith(
        9,
        undefined,
        undefined,
        undefined
      )
    )
  })

  it("coalesces lifecycle events and reloads after reconnect without idle polling", async () => {
    vi.useFakeTimers()
    mount()
    await act(async () => {})
    expect(mocks.list).toHaveBeenCalledTimes(1)
    await act(async () => {
      mocks.acp?.({
        type: "delegation_child_running",
        connection_id: "parent",
        child_connection_id: "child",
        seq: 1,
        running: false,
      })
      await vi.advanceTimersByTimeAsync(500)
    })
    expect(mocks.list).toHaveBeenCalledTimes(2)
    await act(async () => {
      mocks.callbacks.get("conversation://changed")?.()
      mocks.callbacks.get("todo://dispatch-changed")?.()
      await vi.advanceTimersByTimeAsync(500)
    })
    expect(mocks.list).toHaveBeenCalledTimes(3)
    await act(async () => {
      expect(mocks.callbacks.has("task://changed")).toBe(true)
      expect(mocks.callbacks.has("personal-agent://changed")).toBe(true)
      mocks.callbacks.get("task://changed")?.()
      mocks.callbacks.get("personal-agent://changed")?.()
      await vi.advanceTimersByTimeAsync(500)
    })
    expect(mocks.list).toHaveBeenCalledTimes(4)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000)
    })
    expect(mocks.list).toHaveBeenCalledTimes(4)
    await act(async () => {
      mocks.reconnect?.()
    })
    expect(mocks.list).toHaveBeenCalledTimes(5)
  })

  it("drops badge values from a previous transport generation", async () => {
    mount()
    await within(trigger()).findByText("2")
    mocks.list.mockResolvedValue({
      items: [],
      summary: { ...summary, running: 0, waitingLock: 0 },
      nextOffset: null,
    })
    await act(async () => {
      mocks.generation += 1
      mocks.onSwitch?.()
    })
    expect(within(trigger()).queryByText("2")).not.toBeInTheDocument()
  })
})
