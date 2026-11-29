import { act, renderHook, waitFor } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import type { TodoConversationContext } from "@/lib/types"
import { announceTodoChanged } from "./todo-shared"
import { useConversationTodo } from "./use-conversation-todo"

const getContext = vi.fn<() => Promise<TodoConversationContext>>()
const updateState = vi.fn<() => Promise<TodoConversationContext>>()

vi.mock("@/lib/api", () => ({
  todoGetConversationContext: () => getContext(),
  todoUpdateConversationState: () => updateState(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
  onTransportReconnect: () => () => {},
}))

function context(title: string): TodoConversationContext {
  return {
    conversationId: 1,
    eligible: true,
    trackingEnabled: true,
    activeGoalId: "goal",
    linkedGoals: [
      {
        id: "goal",
        title,
        descriptionMd: "",
        subgoalsMd: "",
        status: "active",
        folderId: null,
        origin: "agent",
        lockedFields: [],
        rev: 1,
        linkedConversationIds: [1],
      },
    ],
    recentEvents: [],
  }
}

describe("useConversationTodo", () => {
  it("keeps context and loading stable during a background refresh", async () => {
    getContext.mockReset()
    getContext.mockResolvedValueOnce(context("Before"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Before")
    )
    let finish!: (value: TodoConversationContext) => void
    getContext.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        })
    )
    act(() => {
      void result.current.refresh()
    })
    expect(result.current.loading).toBe(false)
    expect(result.current.context?.linkedGoals[0].title).toBe("Before")
    await act(async () => finish(context("After")))
    expect(result.current.context?.linkedGoals[0].title).toBe("After")
  })

  it("exposes a failed initial load and permits retry", async () => {
    getContext.mockReset()
    getContext.mockRejectedValueOnce(new Error("offline"))
    getContext.mockResolvedValueOnce(context("Recovered"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() => expect(result.current.loadFailed).toBe(true))
    expect(result.current.loading).toBe(false)
    await act(async () => {
      await result.current.refresh()
    })
    expect(result.current.loadFailed).toBe(false)
    expect(result.current.context?.linkedGoals[0].title).toBe("Recovered")
  })

  it("refreshes the conversation goal after a local TODO edit", async () => {
    getContext.mockReset()
    getContext.mockResolvedValueOnce(context("Before"))
    getContext.mockResolvedValue(context("After"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Before")
    )
    act(() => announceTodoChanged())
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("After")
    )
    expect(getContext).toHaveBeenCalledTimes(2)
  })

  it("keeps a mutation response when an older refresh arrives later", async () => {
    getContext.mockReset()
    updateState.mockReset()
    getContext.mockResolvedValueOnce(context("Before"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Before")
    )
    let resolveRefresh!: (value: TodoConversationContext) => void
    getContext.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRefresh = resolve
        })
    )
    act(() => {
      void result.current.refresh()
    })
    updateState.mockResolvedValueOnce(context("Mutated"))
    act(() => result.current.toggleTracking(false))
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Mutated")
    )
    await act(async () => resolveRefresh(context("Stale")))
    expect(result.current.context?.linkedGoals[0].title).toBe("Mutated")
  })

  it("blocks duplicate mutations while one is pending", async () => {
    getContext.mockReset()
    updateState.mockReset()
    getContext.mockResolvedValue(context("Before"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() => expect(result.current.context).not.toBeNull())
    let resolveMutation!: (value: TodoConversationContext) => void
    updateState.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveMutation = resolve
        })
    )
    act(() => {
      result.current.toggleTracking(false)
      result.current.toggleTracking(false)
    })
    expect(updateState).toHaveBeenCalledTimes(1)
    expect(result.current.mutating).toBe(true)
    await act(async () => resolveMutation(context("After")))
    expect(result.current.mutating).toBe(false)
  })

  it("refreshes after a TODO change received during a mutation", async () => {
    getContext.mockReset()
    updateState.mockReset()
    getContext.mockResolvedValueOnce(context("Before"))
    getContext.mockResolvedValueOnce(context("Synced"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Before")
    )
    let resolveMutation!: (value: TodoConversationContext) => void
    updateState.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveMutation = resolve
        })
    )
    act(() => result.current.toggleTracking(false))
    act(() => announceTodoChanged())
    expect(getContext).toHaveBeenCalledTimes(1)
    await act(async () => resolveMutation(context("Mutated")))
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Synced")
    )
    expect(getContext).toHaveBeenCalledTimes(2)
  })
})
