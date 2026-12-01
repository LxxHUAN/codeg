import { act, cleanup, render } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect } from "react"
import messages from "@/i18n/messages/en.json"
import { TaskProvider } from "@/contexts/task-context"
import type { EventEnvelope } from "@/lib/types"
import {
  getRuntimeSession,
  registerRuntimeConsumer,
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { ConversationDetailPanel } from "./conversation-detail-panel"

const mock = vi.hoisted(() => ({
  eventHandlers: new Set<(envelope: EventEnvelope) => void>(),
  disconnectIfIdle: vi.fn(),
  hasTurnCompletionOwner: () => true,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: null }),
}))

vi.mock("@/contexts/acp-connections-context", async (importOriginal) => {
  const { useEffect } = await import("react")
  return {
    ...(await importOriginal<
      typeof import("@/contexts/acp-connections-context")
    >()),
    useAcpActions: () => mock,
    useAcpEvent: (handler: (envelope: EventEnvelope) => void) => {
      useEffect(() => {
        mock.eventHandlers.add(handler)
        return () => {
          mock.eventHandlers.delete(handler)
        }
      }, [handler])
    },
  }
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  resetConversationRuntimeStore()
})

function SharedSurface() {
  useEffect(() => registerRuntimeConsumer(17), [])
  return null
}

it.each([false, true])(
  "cleans up a closed tab only when no other view is mounted (shared view: %s)",
  (sharedView) => {
    const runtime = useConversationRuntimeStore.getState().actions
    runtime.setExternalId(17, "closed-tab-session")
    runtime.setLiveMessage(17, {
      id: "reply",
      role: "assistant",
      startedAt: Date.now(),
      content: [{ type: "text", text: "Final reply" }],
    })
    runtime.setPendingCleanup(17, true)
    const completeTurn = vi.spyOn(runtime, "completeTurn")
    render(
      <NextIntlClientProvider locale="en" messages={messages} timeZone="UTC">
        <TaskProvider>
          <ConversationDetailPanel />
          {sharedView && <SharedSurface />}
        </TaskProvider>
      </NextIntlClientProvider>
    )

    act(() => {
      for (const handler of mock.eventHandlers) {
        handler({
          type: "turn_complete",
          connection_id: "shared-connection",
          session_id: "closed-tab-session",
          stop_reason: "end_turn",
          seq: 1,
        })
      }
    })

    if (sharedView) {
      expect(getRuntimeSession(17)).toMatchObject({
        pendingCleanup: false,
        liveMessage: { id: "reply" },
      })
    } else {
      expect(getRuntimeSession(17)).toBeNull()
    }
    expect(completeTurn).not.toHaveBeenCalled()
  }
)
