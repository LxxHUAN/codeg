import type { Transport } from "@/lib/transport"
import type {
  GroupChatContinueRoundRequest,
  GroupChatRebindFolderRequest,
  GroupChatSendRequest,
  GroupChatSendResult,
} from "@/lib/types"
import type { GroupChatDraft } from "@/lib/message-input-draft"

export interface GroupChatSubmission {
  draft: GroupChatDraft
  request: GroupChatSendRequest | GroupChatContinueRoundRequest
  phase: "sending" | "accepted" | "unknown" | "rejected"
  error?: string
  result?: GroupChatSendResult
}

function createGroupChatScope(transport: Transport) {
  const listeners = new Set<() => void>()
  const submissions = new Map<string, GroupChatSubmission>()
  return {
    transport,
    deletingRooms: new Set<string>(),
    rebindRequests: new Map<string, GroupChatRebindFolderRequest>(),
    getSubmission: (roomId: string) => submissions.get(roomId),
    setSubmission(roomId: string, submission: GroupChatSubmission | undefined) {
      if (submission) submissions.set(roomId, submission)
      else submissions.delete(roomId)
      for (const listener of listeners) listener()
    },
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
}

export type GroupChatScope = ReturnType<typeof createGroupChatScope>
const scopes = new WeakMap<Transport, GroupChatScope>()

export function getGroupChatScope(transport: Transport) {
  const existing = scopes.get(transport)
  if (existing) return existing
  const scope = createGroupChatScope(transport)
  scopes.set(transport, scope)
  return scope
}
