import { act, renderHook, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { todoListTurnEvents, todoReviewTurnEvents } from "@/lib/api"
import type {
  TodoConversationTurnEventItem as TurnEvent,
  TodoReviewTurnEventsRequest,
  TodoReviewTurnEventsResult,
} from "@/lib/types"
import {
  loadReviewedTurnEvents,
  saveReviewedTurnEvents,
  turnEventReviewSignature,
} from "./todo-shared"
import { useTodoTriageEvents } from "./use-todo-triage-events"

vi.mock("@/lib/api", () => ({
  todoListTurnEvents: vi.fn(),
  todoReviewTurnEvents: vi.fn(),
}))
const backend = vi.hoisted(() => ({ generation: 0 }))
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  getActiveTransportGeneration: () => backend.generation,
}))

beforeEach(() => {
  localStorage.clear()
  backend.generation = 0
  vi.mocked(todoReviewTurnEvents).mockReset()
})

function deferredPage() {
  let resolve!: (events: TurnEvent[]) => void
  const promise = new Promise<TurnEvent[]>((done) => (resolve = done))
  return { promise, resolve }
}

function turnEvent(id: number): TurnEvent {
  return {
    id: String(id),
    conversationId: 1,
    conversationTitle: "Conversation",
    turnKey: String(id),
    summary: `Turn ${id}`,
    goalId: "original",
    goalTitle: "Original goal",
    relation: "continue",
    source: "agent",
    ops: [],
    skippedLocked: [],
    createdAt: "2026-11-30T12:00:00Z",
    revertedAt: null,
  }
}

it.each([
  ["undo", "refresh"],
  ["undo", "load more"],
  ["rebind", "refresh"],
  ["rebind", "load more"],
] as const)(
  "discards an older page after %s when %s returns first",
  async (action, firstResponse) => {
    const head = Array.from({ length: 50 }, (_, index) => turnEvent(99 - index))
    const original = turnEvent(49)
    const updated =
      action === "undo"
        ? { ...original, revertedAt: "2026-11-30T13:00:00Z" }
        : { ...original, goalId: "new", goalTitle: "New goal" }
    const older = deferredPage()
    const refreshed = deferredPage()
    const retry = deferredPage()
    const read = vi.mocked(todoListTurnEvents).mockReset()
    read
      .mockResolvedValueOnce(head)
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(refreshed.promise)
      .mockReturnValueOnce(retry.promise)

    const { result } = renderHook(useTodoTriageEvents)
    await act(async () => result.current.refreshEvents())
    act(() => void result.current.loadMoreEvents())
    act(() => void result.current.refreshEvents(original.id))

    if (firstResponse === "refresh") {
      await act(async () => refreshed.resolve(head))
      expect(result.current.events).toEqual(head)
      await act(async () => older.resolve([original]))
    } else {
      await act(async () => older.resolve([original]))
      expect(result.current.events).toEqual(head)
      await act(async () => refreshed.resolve(head))
    }

    expect(result.current.events).toEqual(head)
    expect(read).toHaveBeenCalledTimes(4)
    expect(read.mock.calls[3]).toEqual(read.mock.calls[1])
    await act(async () => retry.resolve([updated]))
    expect(result.current.events).toEqual([...head, updated])
    expect(result.current.loadingEvents).toBe(false)
  }
)

it("imports only pending legacy signatures that match and keeps unseen page entries", async () => {
  const firstPage = Array.from({ length: 50 }, (_, index) => ({
    ...turnEvent(99 - index),
    signature: `server-${99 - index}`,
    reviewState: "pending" as TurnEvent["reviewState"],
  }))
  firstPage[2].reviewState = "dismissed"
  let later = {
    ...turnEvent(49),
    signature: "server-49",
    reviewState: "pending" as TurnEvent["reviewState"],
  }
  const legacy = turnEventReviewSignature(firstPage[0])
  saveReviewedTurnEvents({
    "99": legacy,
    "98": "stale signature",
    "97": legacy,
    "49": legacy,
  })
  const read = vi.mocked(todoListTurnEvents).mockReset()
  read.mockImplementation(async (query) =>
    query?.beforeId
      ? [later]
      : query?.limit === 51
        ? [...firstPage, later]
        : firstPage
  )
  const review = vi
    .mocked(todoReviewTurnEvents)
    .mockImplementation(async ({ items }) => {
      for (const { eventId } of items) {
        if (eventId === "49") later = { ...later, reviewState: "reviewed" }
        else if (eventId === "99")
          firstPage[0] = { ...firstPage[0], reviewState: "reviewed" }
      }
      return { updated: items.map(({ eventId }) => eventId), skipped: [] }
    })
  const { result } = renderHook(useTodoTriageEvents)
  await act(async () => result.current.refreshEvents())
  expect(review).toHaveBeenCalledExactlyOnceWith({
    pendingOnly: true,
    items: [{ eventId: "99", signature: "server-99", state: "reviewed" }],
  })
  await waitFor(() =>
    expect(loadReviewedTurnEvents()).toEqual({ "49": legacy })
  )
  expect(result.current.events.find(({ id }) => id === "97")?.reviewState).toBe(
    "dismissed"
  )
  await act(async () => result.current.loadMoreEvents())
  expect(review).toHaveBeenNthCalledWith(2, {
    pendingOnly: true,
    items: [{ eventId: "49", signature: "server-49", state: "reviewed" }],
  })
  await waitFor(() => expect(loadReviewedTurnEvents()).toEqual({}))
  await act(async () => result.current.refreshEvents())
  expect(review).toHaveBeenCalledTimes(2)
})

function reviewItems(): TodoReviewTurnEventsRequest["items"] {
  return Array.from({ length: 205 }, (_, index) => ({
    eventId: String(index),
    signature: `signed-${index}`,
    state: "reviewed",
  }))
}

it("slices a large visible selection and aggregates both review responses", async () => {
  const items = reviewItems()
  const first: TodoReviewTurnEventsResult = {
    updated: items.slice(0, 199).map(({ eventId }) => eventId),
    skipped: [{ eventId: "199", reason: "signature_mismatch" }],
  }
  const second: TodoReviewTurnEventsResult = {
    updated: items.slice(200, 204).map(({ eventId }) => eventId),
    skipped: [{ eventId: "204", reason: "scope_changed" }],
  }
  const review = vi.mocked(todoReviewTurnEvents)
  review.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
  const read = vi.mocked(todoListTurnEvents).mockReset().mockResolvedValue([])
  const { result } = renderHook(useTodoTriageEvents)
  await act(async () => {
    await expect(result.current.reviewEvents(items)).resolves.toEqual({
      updated: [...first.updated, ...second.updated],
      skipped: [...first.skipped, ...second.skipped],
    })
  })
  expect(review.mock.calls).toEqual([
    [{ items: items.slice(0, 200) }],
    [{ items: items.slice(200) }],
  ])
  await waitFor(() =>
    expect(read).toHaveBeenCalledExactlyOnceWith({ limit: 50 })
  )
})

it("merges a multi-conversation review and its notifications into one history read", async () => {
  vi.useFakeTimers()
  try {
    const read = vi.mocked(todoListTurnEvents).mockReset().mockResolvedValue([])
    let finishReview!: (value: TodoReviewTurnEventsResult) => void
    vi.mocked(todoReviewTurnEvents).mockReturnValueOnce(
      new Promise((resolve) => {
        finishReview = resolve
      })
    )
    const { result } = renderHook(useTodoTriageEvents)
    const items = reviewItems().slice(0, 2)
    const review = result.current.reviewEvents(items)
    await act(async () => {
      // Other clients' individual events and this batch's invalidation can
      // arrive before the mutation response has made it back.
      result.current.scheduleRefresh(items[0].eventId)
      result.current.scheduleRefresh(items[1].eventId)
      result.current.scheduleRefresh()
      await vi.advanceTimersByTimeAsync(300)
    })
    expect(read).not.toHaveBeenCalled()
    await act(async () => {
      finishReview({
        updated: items.map(({ eventId }) => eventId),
        skipped: [],
      })
      await review
      result.current.scheduleRefresh()
      await vi.advanceTimersByTimeAsync(150)
    })
    expect(read).toHaveBeenCalledExactlyOnceWith({ limit: 50 })
  } finally {
    vi.useRealTimers()
  }
})

it("queues one trailing refresh for notifications received during a history read", async () => {
  vi.useFakeTimers()
  try {
    const blocked = deferredPage()
    const read = vi
      .mocked(todoListTurnEvents)
      .mockReset()
      .mockReturnValueOnce(blocked.promise)
      .mockResolvedValue([])
    const { result } = renderHook(useTodoTriageEvents)
    await act(async () => {
      result.current.scheduleRefresh()
      await vi.advanceTimersByTimeAsync(150)
      result.current.scheduleRefresh("first")
      result.current.scheduleRefresh("second")
      await vi.advanceTimersByTimeAsync(150)
    })
    expect(read).toHaveBeenCalledTimes(1)
    await act(async () => {
      blocked.resolve([])
      await vi.advanceTimersByTimeAsync(150)
    })
    expect(read).toHaveBeenCalledTimes(2)
  } finally {
    vi.useRealTimers()
  }
})

it("discards a stale batch response and leaves later chunks unsent after changing transport", async () => {
  const read = vi
    .mocked(todoListTurnEvents)
    .mockReset()
    .mockResolvedValue([turnEvent(9)])
  let resolve!: (result: TodoReviewTurnEventsResult) => void
  vi.mocked(todoReviewTurnEvents).mockReturnValueOnce(
    new Promise((done) => {
      resolve = done
    })
  )
  const { result } = renderHook(useTodoTriageEvents)
  await act(async () => result.current.refreshEvents())
  const review = result.current.reviewEvents(reviewItems())
  backend.generation++
  act(() => result.current.resetEvents())
  await act(async () => resolve({ updated: ["9"], skipped: [] }))
  expect(await review).toBeNull()
  expect(todoReviewTurnEvents).toHaveBeenCalledTimes(1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(result.current.events).toEqual([])
})
