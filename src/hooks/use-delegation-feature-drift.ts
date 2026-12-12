import { useEffect, useState } from "react"
import {
  acpFindConnectionForConversation,
  acpListConnections,
  getDelegationSettings,
  type DelegationSettings,
} from "@/lib/api"
import { onTransportReady, subscribe } from "@/lib/platform"
import { DELEGATION_SETTINGS_CHANGED_EVENT, type AgentType } from "@/lib/types"

/** Both revisions come from the backend. Transport errors and legacy peers
 * cannot establish drift. Keep each result bound to the connection it read. */
export function useDelegationFeatureDrift(connectionId: string | null) {
  return useFeatureDrift(connectionId)?.rev ?? null
}

export function useGroupChatDelegationFeatureDrift(
  conversationId: number,
  agentType: AgentType
) {
  return useFeatureDrift(null, conversationId, agentType)
}

function useFeatureDrift(
  connectionId: string | null,
  conversationId?: number,
  agentType?: AgentType
) {
  const target = JSON.stringify([connectionId, conversationId, agentType])
  const [drift, setDrift] = useState<{
    target: string
    id: string
    rev: string
  } | null>(null)
  useEffect(() => {
    if (!connectionId && (conversationId == null || !agentType)) return
    let generation = 0
    let disposed = false
    let release: (() => void) | undefined
    async function refresh(settings?: DelegationSettings) {
      const version = ++generation
      try {
        const [desired, connections, bound] = await Promise.all([
          settings ?? getDelegationSettings(),
          acpListConnections(),
          conversationId != null && agentType
            ? acpFindConnectionForConversation(
                conversationId,
                undefined,
                agentType
              )
            : null,
        ])
        if (disposed || version !== generation) return
        const id = connectionId ?? bound?.connection_id
        const current = connections.find((c) => c.id === id)
        const rev = desired.desiredFeaturesRev
        const stale =
          desired.enabled &&
          rev &&
          current &&
          current.delegation_tools_supported !== false &&
          ((current.connection_features_rev != null &&
            current.connection_features_rev !== rev) ||
            (current.delegation_tools_supported === true &&
              current.delegation_enabled === false))
        setDrift(stale ? { target, id: current.id, rev } : null)
      } catch {
        if (!disposed && version === generation) setDrift(null)
      }
    }
    void (async () => {
      release = await subscribe<DelegationSettings>(
        DELEGATION_SETTINGS_CHANGED_EVENT,
        (settings) => void refresh(settings)
      ).catch(() => undefined)
      if (disposed) release?.()
      else void refresh()
    })()
    const onFocus = () => {
      if (!document.hidden) void refresh()
    }
    window.addEventListener("focus", onFocus)
    const ready = onTransportReady(onFocus)
    return () => {
      disposed = true
      release?.()
      ready?.()
      window.removeEventListener("focus", onFocus)
    }
  }, [agentType, connectionId, conversationId, target])
  return drift?.target === target ? drift : null
}
