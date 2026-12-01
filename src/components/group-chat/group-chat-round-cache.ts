import {
  createMessageTurnAdapter,
  type AdaptedMessage,
  type AdapterMessageText,
} from "@/lib/adapters/ai-elements-adapter"
import { createRoundProjectionCache } from "@/lib/group-chat-prompt"
import type { GroupChatRoom } from "@/lib/types"
import type { ConversationTimelineTurn } from "@/stores/conversation-runtime-store"

export function createGroupChatRoundCache() {
  const adapter = createMessageTurnAdapter()
  const projection = createRoundProjectionCache()
  let previous: readonly ConversationTimelineTurn[] = []
  let previousText: AdapterMessageText | undefined
  let messages: AdaptedMessage[] = []

  return {
    project(
      timeline: readonly ConversationTimelineTurn[],
      text: AdapterMessageText,
      room: GroupChatRoom
    ) {
      let changedIds = previous.length !== timeline.length
      const next = timeline.map((item, i) => {
        const old = previous[i]
        if (old?.turn.id !== item.turn.id) changedIds = true
        if (
          text === previousText &&
          item.phase !== "streaming" &&
          item.inProgressToolCallIds === undefined &&
          old?.turn === item.turn &&
          old.phase === item.phase &&
          old.inProgressToolCallIds === undefined
        ) {
          return messages[i]
        }
        return adapter.adaptTurn(
          item.turn,
          text,
          item.phase === "streaming",
          item.inProgressToolCallIds
        )
      })
      if (changedIds) {
        adapter.retainTurnIds(new Set(timeline.map(({ turn }) => turn.id)))
      }
      previous = timeline
      previousText = text
      messages = next
      return projection.project(messages, room)
    },
  }
}
