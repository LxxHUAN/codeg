import { act, renderHook } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import { todoListTurnEvents } from "@/lib/api"
import type { TodoConversationTurnEventItem as TurnEvent } from "@/lib/types"
import { useTodoTriageEvents } from "./use-todo-triage-events"

vi.mock("@/lib/api", () => ({ todoListTurnEvents: vi.fn() }))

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
