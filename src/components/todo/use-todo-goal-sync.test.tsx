import { act, renderHook, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { todoGetGoal, todoListGoals } from "@/lib/api"
import type {
  TodoConversationSyncEventPayload,
  TodoGoalDetail,
} from "@/lib/types"
import { announceTodoChanged } from "./todo-shared"
import { useTodoGoalSync } from "./use-todo-goal-sync"

const transport = vi.hoisted(() => ({
  generation: 0,
  subscription: vi.fn(),
  listeners: new Set<() => void>(),
}))
vi.mock("@/lib/transport", () => ({
  getActiveTransportGeneration: () => transport.generation,
  onActiveTransportChange: (callback: () => void) => {
    transport.listeners.add(callback)
    return () => transport.listeners.delete(callback)
  },
}))
vi.mock("@/lib/platform", () => ({
  subscribe: transport.subscription,
  onTransportReconnect: () => null,
}))
vi.mock("@/lib/api", () => ({ todoListGoals: vi.fn(), todoGetGoal: vi.fn() }))
vi.mock("next-intl", () => {
  const t = (key: string) => key
  return { useTranslations: () => t }
})

const list = vi.mocked(todoListGoals)
const get = vi.mocked(todoGetGoal)
const edited = {
  id: "one",
  title: "Edited",
  rev: 5,
  writeVersion: 10,
} as TodoGoalDetail
const undone = { ...edited, title: "Before", rev: 4, writeVersion: 11 }

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

const payload = (reason: string): TodoConversationSyncEventPayload => ({
  conversationId: 1,
  activeGoalId: edited.id,
  eventId: null,
  reason,
})
function emit(reason: string) {
  const [, receive] = transport.subscription.mock.lastCall!
  receive(payload(reason))
}

beforeEach(() => {
  vi.resetAllMocks()
  transport.generation = 0
  transport.listeners.clear()
  transport.subscription.mockResolvedValue(() => {})
  list.mockResolvedValue([edited])
})

function mount() {
  const onList = vi.fn<(goals: TodoGoalDetail[]) => void>()
  const onGoal = vi.fn<(goal: TodoGoalDetail) => void>()
  const hook = renderHook(() => useTodoGoalSync("test", onList, onGoal))
  return { ...hook, onList, onGoal }
}

it("keeps a lower-rev undo across late detail responses and subsequent stale lists", async () => {
  const { result, onList, onGoal } = mount()
  await waitFor(() => expect(onList).toHaveBeenCalledWith([edited]))
  const detail = deferred<TodoGoalDetail>()
  get.mockReturnValueOnce(detail.promise)
  act(() => emit("manual_goal_change"))
  await waitFor(() => expect(get).toHaveBeenCalledWith(edited.id))
  act(() => announceTodoChanged({ goal: undone }))
  await act(async () => result.current.refresh())
  await act(async () => detail.resolve(edited))
  expect(onGoal.mock.calls).toEqual([[undone]])
  expect(onList).toHaveBeenLastCalledWith([undone])
})

it.each(["manual_goal_delete", "goal_deleted"])(
  "tombstones %s across a pending list and detail",
  async (reason) => {
    const { result, onList, onGoal } = mount()
    await waitFor(() => expect(onList).toHaveBeenCalledWith([edited]))
    const detail = deferred<TodoGoalDetail>()
    const listing = deferred<TodoGoalDetail[]>()
    get.mockReturnValueOnce(detail.promise)
    list.mockReturnValueOnce(listing.promise)
    act(() => {
      emit("manual_goal_change")
      void result.current.refresh()
    })
    await waitFor(() => expect(get).toHaveBeenCalled())
    act(() => emit(reason))
    await act(async () => {
      listing.resolve([edited])
      detail.resolve(edited)
    })
    expect(onList).toHaveBeenLastCalledWith([])
    expect(onGoal).not.toHaveBeenCalled()
  }
)

it("clears versions and discards reads and events from the retired transport", async () => {
  const { result, onList, onGoal } = mount()
  await waitFor(() => expect(onList).toHaveBeenCalledWith([edited]))
  const listReply = deferred<TodoGoalDetail[]>()
  const detail = deferred<TodoGoalDetail>()
  const [, oldReceive] = transport.subscription.mock.calls[0]
  list.mockReturnValueOnce(listReply.promise)
  get.mockReturnValueOnce(detail.promise)
  act(() => {
    emit("manual_goal_change")
    void result.current.refresh()
  })
  await waitFor(() => expect(get).toHaveBeenCalled())
  const other = { ...edited, title: "New backend", rev: 1, writeVersion: 0 }
  list.mockResolvedValue([other])
  act(() => {
    transport.generation++
    for (const notify of transport.listeners) notify()
  })
  await waitFor(() => expect(onList).toHaveBeenLastCalledWith([other]))
  await act(async () => {
    detail.resolve(undone)
    listReply.resolve([undone])
    oldReceive(payload("manual_goal_delete"))
  })
  expect(onGoal).not.toHaveBeenCalled()
  expect(onList).toHaveBeenLastCalledWith([other])
})
