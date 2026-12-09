"use client"

import { useState } from "react"
import { ConnectionBlockingPromptCards } from "@/components/chat/connection-blocking-prompts"
import {
  acpAnswerPlanApproval,
  acpAnswerQuestion,
  acpRespondPermission,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { BlockingPrompts } from "@/lib/blocking-prompts"
import type { GroupMemberSpec } from "@/lib/types"

export function GroupChatMemberPrompts({
  member,
  connectionId,
  prompts,
  refresh,
}: {
  member: GroupMemberSpec
  connectionId: string
  prompts: BlockingPrompts
  refresh: () => void
}) {
  const [error, setError] = useState("")

  async function decide(operation: () => Promise<void>) {
    try {
      await operation()
    } finally {
      refresh()
    }
  }

  return (
    <section className="space-y-1 border-b px-4 py-2">
      <h3 className="text-xs font-medium">{member.name}</h3>
      <ConnectionBlockingPromptCards
        agentType={member.agentType}
        prompts={prompts}
        onRespondPermission={(requestId, optionId) => {
          setError("")
          void decide(() =>
            acpRespondPermission(connectionId, requestId, optionId)
          ).catch((cause) => setError(toErrorMessage(cause)))
        }}
        onAnswerAskQuestion={(questionId, answer) =>
          decide(() => acpAnswerQuestion(connectionId, questionId, answer))
        }
        onAnswerPlanApproval={(approvalId, answer) =>
          decide(() => acpAnswerPlanApproval(connectionId, approvalId, answer))
        }
      />
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </section>
  )
}
