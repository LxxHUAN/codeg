import { cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { ConversationTarget } from "@/lib/types"
import {
  clearConversationTurnFocus,
  clearGroupChatFocus,
  peekConversationTurnFocus,
  peekGroupChatFocus,
} from "@/lib/workbench-focus"
import { useOpenConversationTurn } from "./use-open-conversation-turn"

const shell = vi.hoisted(() => ({
  generation: 0,
  target: vi.fn<(id: number) => Promise<ConversationTarget>>(),
  openTab: vi.fn(),
  openConversations: vi.fn(),
  setRoute: vi.fn(),
}))

vi.mock("@/lib/api", () => ({ personalAgentConversationTarget: shell.target }))
vi.mock("@/lib/transport", () => ({
  getActiveTransportGeneration: () => shell.generation,
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: shell.openTab }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => shell,
}))

const target: ConversationTarget = {
  folder_id: 7,
  conversation_id: 42,
  agent_type: "codex",
  title: "Source conversation",
}

describe("useOpenConversationTurn", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    shell.generation = 0
    shell.target.mockResolvedValue(target)
  })

  afterEach(() => {
    cleanup()
    clearConversationTurnFocus(peekConversationTurnFocus())
    clearGroupChatFocus(peekGroupChatFocus())
  })

  it("opens the resolved tab and preserves its exact turn key", async () => {
    const { result } = renderHook(useOpenConversationTurn)
    const createdAt = "2026-12-11T01:02:03Z"
    await result.current(42, "native-user-turn", null, createdAt)

    expect(shell.target).toHaveBeenCalledWith(42)
    expect(shell.openConversations).toHaveBeenCalledOnce()
    expect(shell.openTab).toHaveBeenCalledWith(
      7,
      42,
      "codex",
      false,
      "Source conversation"
    )
    expect(peekConversationTurnFocus()).toEqual({
      conversationId: 42,
      turnKey: "native-user-turn",
      createdAt,
      generation: 0,
    })
  })

  it("clears a stale turn when opening a child result tab", async () => {
    const { result } = renderHook(useOpenConversationTurn)
    await result.current(42, "native-user-turn")
    await result.current(42)

    expect(shell.openTab).toHaveBeenCalledTimes(2)
    expect(peekConversationTurnFocus()).toBeNull()
  })

  it("hands a room its exact source pair", async () => {
    const { result } = renderHook(useOpenConversationTurn)
    await result.current(42, "delivery-turn", "room-7")

    expect(shell.setRoute).toHaveBeenCalledWith("groupChat")
    expect(peekGroupChatFocus()).toEqual({
      roomId: "room-7",
      source: { conversationId: 42, turnKey: "delivery-turn" },
      generation: 0,
    })
    expect(shell.target).not.toHaveBeenCalled()
    expect(shell.openTab).not.toHaveBeenCalled()
  })

  it("drops a slow target after switching the active transport", async () => {
    let resolveTarget!: (value: ConversationTarget) => void
    shell.target.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveTarget = resolve
      })
    )
    const { result } = renderHook(useOpenConversationTurn)
    const opening = result.current(42, "old-transport-turn")
    shell.generation++
    resolveTarget(target)
    await opening

    expect(shell.openTab).not.toHaveBeenCalled()
    expect(shell.openConversations).not.toHaveBeenCalled()
    expect(peekConversationTurnFocus()).toBeNull()
  })
})
