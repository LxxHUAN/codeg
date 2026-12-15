import { act, renderHook, waitFor } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import { toast } from "sonner"
import type { TodoConversationContext } from "@/lib/types"
import { announceTodoChanged } from "./todo-shared"
import { useConversationTodo } from "./use-conversation-todo"

vi.mock("next-intl", () => {
  const t = (key: string) => key
  return { useTranslations: () => t }
})

const getContext = vi.fn<() => Promise<TodoConversationContext>>()
const updateState = vi.fn<() => Promise<TodoConversationContext>>()
const undoTurn = vi.fn<() => Promise<TodoConversationContext>>()
const linkGoal = vi.fn()
const unlinkGoal = vi.fn()

vi.mock("@/lib/api", () => ({
  todoGetConversationContext: () => getContext(),
  todoUpdateConversationState: () => updateState(),
  todoUndoConversationTurnEvent: () => undoTurn(),
  todoLinkConversationGoal: (request: unknown) => linkGoal(request),
  todoUnlinkConversationGoal: (request: unknown) => unlinkGoal(request),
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
  it("reads a saved conversation even when its draft could not track TODOs", async () => {
    getContext.mockReset().mockResolvedValue({
      ...context("Reference"),
      policy: {
        enabled: true,
        mode: "off",
        origin: "default",
        effect: "reference",
        ownerFolderId: null,
        ownerSource: "unassigned_bucket",
        canTrack: false,
        canAddMessage: true,
      },
    })
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: false })
    )
    await waitFor(() => expect(result.current.canAddMessage).toBe(true))
    expect(result.current.eligible).toBe(false)
    expect(result.current.context?.linkedGoals[0].title).toBe("Reference")
    expect(getContext).toHaveBeenCalledTimes(1)
  })

  it("only binds an assistant on explicit selection, without enabling tracking", async () => {
    const idle: TodoConversationContext = {
      ...context("History"),
      eligible: false,
      trackingEnabled: false,
      activeGoalId: null,
      policy: {
        enabled: true,
        mode: "off",
        origin: "default",
        ownerFolderId: null,
        ownerSource: "unassigned_bucket",
        effect: "off",
        canTrack: false,
        canAddMessage: true,
      },
    }
    getContext.mockReset().mockResolvedValue(idle)
    linkGoal.mockResolvedValueOnce({
      ...idle,
      activeGoalId: "goal",
      policy: {
        ...idle.policy,
        effect: "reference",
        origin: "assistant_selection",
      },
    })
    unlinkGoal.mockResolvedValueOnce(idle)
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: false })
    )
    await waitFor(() => expect(result.current.canAddMessage).toBe(true))
    expect(linkGoal).not.toHaveBeenCalled()
    act(() => result.current.linkGoal("goal"))
    await waitFor(() =>
      expect(result.current.context?.activeGoalId).toBe("goal")
    )
    expect(linkGoal).toHaveBeenCalledExactlyOnceWith({
      conversationId: 1,
      goalId: "goal",
      setActive: true,
    })
    expect(result.current.trackingEnabled).toBe(false)
    act(() => result.current.unlinkGoal("goal"))
    await waitFor(() => expect(result.current.context?.activeGoalId).toBeNull())
    expect(unlinkGoal).toHaveBeenCalledExactlyOnceWith({
      conversationId: 1,
      goalId: "goal",
    })
    expect(result.current.trackingEnabled).toBe(false)
  })

  it("keeps the live context and shows the localized undo conflict", async () => {
    const failure = vi.spyOn(toast, "error").mockImplementation(() => "")
    getContext.mockReset().mockResolvedValue(context("Current"))
    undoTurn.mockRejectedValueOnce({
      code: "undo_conflict",
      message: "Unsafe to undo",
      data: {
        conflicts: [{ goalId: "goal", reason: "legacy_version_unknown" }],
      },
    })
    try {
      const { result } = renderHook(() =>
        useConversationTodo({ conversationId: 1, enabled: true })
      )
      await waitFor(() =>
        expect(result.current.context?.linkedGoals[0].title).toBe("Current")
      )
      act(() => result.current.undoEvent("old-turn"))
      await waitFor(() =>
        expect(failure).toHaveBeenCalledWith("sessionUndoLegacyConflict")
      )
      expect(result.current.context?.linkedGoals[0].title).toBe("Current")
    } finally {
      failure.mockRestore()
    }
  })

  it("refreshes the context after replaying a stored undo result", async () => {
    getContext
      .mockReset()
      .mockResolvedValueOnce(context("Current"))
      .mockResolvedValueOnce(context("Refreshed"))
    undoTurn.mockResolvedValueOnce(context("Historical undo result"))
    const { result } = renderHook(() =>
      useConversationTodo({ conversationId: 1, enabled: true })
    )
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Current")
    )
    act(() => result.current.undoEvent("already-undone"))
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Refreshed")
    )
  })

  it("keeps a draft opt-out while the persisted context loads and resets it when returning to draft", async () => {
    getContext.mockReset()
    let finishLoad!: (value: TodoConversationContext) => void
    getContext.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishLoad = resolve
        })
    )
    const { result, rerender } = renderHook(
      ({ conversationId }) =>
        useConversationTodo({ conversationId, enabled: true }),
      { initialProps: { conversationId: null as number | null } }
    )
    act(() => result.current.toggleTracking(false))
    expect(result.current.trackingEnabled).toBe(false)

    act(() => result.current.bindDraftConversation(42, false, true))
    rerender({ conversationId: 42 })
    expect(result.current.trackingEnabled).toBe(false)
    await waitFor(() => expect(getContext).toHaveBeenCalledTimes(1))
    await act(async () =>
      finishLoad({
        ...context("Persisted"),
        conversationId: 42,
        trackingEnabled: false,
      })
    )
    expect(result.current.trackingEnabled).toBe(false)

    rerender({ conversationId: null })
    expect(result.current.trackingEnabled).toBe(true)
  })

  it("does not leak a draft opt-out to an unrelated conversation", () => {
    getContext.mockReset()
    getContext.mockResolvedValue(context("Unrelated"))
    const { result, rerender } = renderHook(
      ({ conversationId }) =>
        useConversationTodo({ conversationId, enabled: true }),
      { initialProps: { conversationId: null as number | null } }
    )
    act(() => result.current.toggleTracking(false))
    rerender({ conversationId: 99 })
    expect(result.current.trackingEnabled).toBe(true)
  })

  it("holds an unpersisted draft opt-out through a stale load until finalized", async () => {
    getContext.mockReset()
    let finishLoad!: (value: TodoConversationContext) => void
    getContext.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishLoad = resolve
        })
    )
    getContext.mockResolvedValueOnce({
      ...context("Refreshed"),
      conversationId: 42,
      trackingEnabled: false,
    })
    const { result, rerender } = renderHook(
      ({ conversationId }) =>
        useConversationTodo({ conversationId, enabled: true }),
      { initialProps: { conversationId: null as number | null } }
    )
    act(() => result.current.bindDraftConversation(42, false, false))
    rerender({ conversationId: 42 })
    await waitFor(() => expect(getContext).toHaveBeenCalledTimes(1))
    await act(async () =>
      finishLoad({
        ...context("Stale"),
        conversationId: 42,
        trackingEnabled: true,
      })
    )
    expect(result.current.trackingEnabled).toBe(false)
    expect(result.current.context?.trackingEnabled).toBe(false)

    act(() => result.current.finalizeDraftOptOut(42))
    await waitFor(() => expect(getContext).toHaveBeenCalledTimes(2))
    await waitFor(() =>
      expect(result.current.context?.linkedGoals[0].title).toBe("Refreshed")
    )
    expect(result.current.trackingEnabled).toBe(false)

    act(() => result.current.bindDraftConversation(42, false, false))
    updateState.mockReset()
    updateState.mockResolvedValueOnce({
      ...context("Explicit"),
      conversationId: 42,
      trackingEnabled: true,
    })
    act(() => result.current.toggleTracking(true))
    await waitFor(() => expect(result.current.trackingEnabled).toBe(true))
  })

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
