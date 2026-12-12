"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { useGroupChatDelegationFeatureDrift } from "@/hooks/use-delegation-feature-drift"
import { acpDisconnect, acpFindConnectionForConversation } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"

export function GroupChatDelegationReconnect({
  conversationId,
  agentType,
  busy,
}: {
  conversationId: number
  agentType: AgentType
  busy: boolean
}) {
  const t = useTranslations("DelegationParallel")
  const drift = useGroupChatDelegationFeatureDrift(conversationId, agentType)
  const [releasing, setReleasing] = useState(false)
  const [released, setReleased] = useState<string>()
  if (!drift || drift.id === released) return null

  async function releaseIdleConnection(id: string) {
    setReleasing(true)
    try {
      const bound = await acpFindConnectionForConversation(
        conversationId,
        undefined,
        agentType
      )
      if (bound?.connection_id !== id) {
        setReleased(id)
        return
      }
      if (await acpDisconnect(id, true)) setReleased(id)
      else toast.info(t("idleReconnect"))
    } catch (error) {
      toast.error(toErrorMessage(error))
    } finally {
      setReleasing(false)
    }
  }

  return (
    <div className="flex items-center justify-between gap-3 border-t border-amber-500/30 bg-amber-500/10 px-4 py-2 text-xs">
      <span>{t("idleReconnect")}</span>
      <Button
        type="button"
        size="xs"
        variant="outline"
        disabled={busy || releasing}
        onClick={() => void releaseIdleConnection(drift.id)}
      >
        {t("roomReconnect")}
      </Button>
    </div>
  )
}
