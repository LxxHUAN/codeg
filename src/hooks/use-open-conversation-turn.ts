"use client"

import { useCallback, useRef } from "react"
import { useTabActions } from "@/contexts/tab-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { personalAgentConversationTarget } from "@/lib/api"
import { getActiveTransportGeneration } from "@/lib/transport"
import type { ConversationTarget } from "@/lib/types"
import {
  clearConversationTurnFocus,
  peekConversationTurnFocus,
  requestConversationTurnFocus,
  requestGroupChatFocus,
} from "@/lib/workbench-focus"

export function useOpenConversationTurn() {
  const route = useOptionalWorkbenchRoute()
  const { openTab } = useTabActions()
  const latestRequest = useRef(0)

  return useCallback(
    async (
      conversationId: number,
      turnKey?: string | null,
      roomId?: string | null,
      createdAt?: string
    ): Promise<void> => {
      const generation = getActiveTransportGeneration()
      const request = ++latestRequest.current
      if (roomId && route) {
        clearConversationTurnFocus(peekConversationTurnFocus())
        requestGroupChatFocus({
          roomId,
          source: turnKey ? { conversationId, turnKey } : undefined,
          generation,
        })
        route.setRoute("groupChat")
        return
      }

      const isCurrent = () =>
        request === latestRequest.current &&
        generation === getActiveTransportGeneration()
      let target: ConversationTarget
      try {
        target = await personalAgentConversationTarget(conversationId)
      } catch (error) {
        if (isCurrent()) throw error
        return
      }
      if (!isCurrent()) return

      if (turnKey) {
        requestConversationTurnFocus({
          conversationId: target.conversation_id,
          turnKey,
          createdAt,
          generation,
        })
      } else {
        clearConversationTurnFocus(peekConversationTurnFocus())
      }
      route?.openConversations()
      openTab(
        target.folder_id,
        target.conversation_id,
        target.agent_type,
        false,
        target.title ?? undefined
      )
    },
    [openTab, route]
  )
}
