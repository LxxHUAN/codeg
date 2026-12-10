"use client"

import { useEffect, useState, useSyncExternalStore } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { ConversationTodoToggle } from "@/components/todo/conversation-todo-bar"
import { Button } from "@/components/ui/button"
import { todoGetRoomPolicy, todoListGoals, todoSetRoomPolicy } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import {
  TODO_POLICY_CHANGED_EVENT,
  type SetTodoRoomPolicyRequest,
  type TodoConversationPolicy,
  type TodoGoalDetail,
} from "@/lib/types"

export function useGroupChatTodoPolicy(roomId: string, bindingRev: string) {
  const backend = useSyncExternalStore(
    onActiveTransportChange,
    getActiveTransportGeneration,
    getActiveTransportGeneration
  )
  const key = JSON.stringify([backend, roomId, bindingRev])
  const [loaded, setLoaded] = useState<{
    key: string
    policy: TodoConversationPolicy
  } | null>(null)
  useEffect(() => {
    let disposed = false
    let revision = 0
    let unsubscribe: (() => void) | undefined
    const read = async () => {
      const current = ++revision
      try {
        const policy = await todoGetRoomPolicy(roomId)
        if (!disposed && current === revision) setLoaded({ key, policy })
      } catch {
        if (!disposed && current === revision) setLoaded(null)
      }
    }
    void read()
    const reconnect = onTransportReconnect(read)
    void subscribe(TODO_POLICY_CHANGED_EVENT, read).then(
      (stop) => {
        if (disposed) stop()
        else unsubscribe = stop
      },
      () => {}
    )
    return () => {
      disposed = true
      reconnect?.()
      unsubscribe?.()
    }
  }, [roomId, key])

  return {
    policy: loaded?.key === key ? loaded.policy : null,
    updatePolicy: async (update: Omit<SetTodoRoomPolicyRequest, "roomId">) => {
      if (backend !== getActiveTransportGeneration()) return
      const policy = await todoSetRoomPolicy({ roomId, ...update })
      if (backend === getActiveTransportGeneration()) setLoaded({ key, policy })
    },
  }
}

export function GroupChatTodoControls({
  policy,
  updatePolicy,
  disabled,
}: {
  policy: TodoConversationPolicy
  updatePolicy: (
    update: Omit<SetTodoRoomPolicyRequest, "roomId">
  ) => Promise<void>
  disabled: boolean
}) {
  const t = useTranslations("Todo")
  const [targets, setTargets] = useState<TodoGoalDetail[] | null>(null)
  const [busy, setBusy] = useState(false)
  const update = async (request: Omit<SetTodoRoomPolicyRequest, "roomId">) => {
    if (busy || disabled) return
    setBusy(true)
    try {
      await updatePolicy(request)
    } catch (error) {
      toast.error(toErrorMessage(error))
    } finally {
      setBusy(false)
    }
  }
  const open = async () => {
    if (targets != null) {
      setTargets(null)
      return
    }
    try {
      setTargets(await todoListGoals())
    } catch (error) {
      toast.error(toErrorMessage(error))
    }
  }
  return (
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-1.5 text-xs">
      <ConversationTodoToggle
        enabled={policy.effect === "sync" || policy.effect === "suggest"}
        disabled={busy || disabled}
        onToggle={(enabled) => void update({ mode: enabled ? "track" : "off" })}
      />
      <Button
        size="xs"
        variant="outline"
        disabled={disabled}
        aria-expanded={targets != null}
        onClick={() => void open()}
      >
        {t("sessionLinkGoal")}
      </Button>
      {targets && (
        <select
          aria-label={t("sessionLinkGoal")}
          className="max-w-48 rounded border bg-background p-1"
          value={policy.activeGoalId ?? ""}
          disabled={busy || disabled}
          onChange={(event) => {
            void update({ mode: "inherit", goalId: event.target.value || null })
          }}
        >
          <option value="">
            {t(policy.activeGoalId ? "sessionUnlinkGoal" : "sessionChooseGoal")}
          </option>
          {targets
            .filter(
              (goal) =>
                goal.status !== "archived" &&
                (goal.folderId == null ||
                  goal.folderId === policy.ownerFolderId)
            )
            .map((goal) => (
              <option key={goal.id} value={goal.id}>
                {goal.title}
              </option>
            ))}
        </select>
      )}
    </div>
  )
}
