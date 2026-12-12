"use client"

import { useCallback, useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { useTabActions } from "@/contexts/tab-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import {
  personalAgentConversationTarget,
  todoGetDispatch,
  todoListDispatches,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { getActiveTransportGeneration } from "@/lib/transport"
import {
  TODO_DISPATCH_CHANGED_EVENT,
  type TodoDispatchReceipt,
} from "@/lib/types"
import { requestGroupChatFocus, requestTasksFocus } from "@/lib/workbench-focus"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

const CHANNEL_LABEL = {
  continue_conversation: "continueConversation",
  new_conversation: "conversation",
  work_task: "taskBoard",
  assistant: "assistant",
} as const

const STATUS_LABEL = {
  pending: "dispatchPending",
  sending: "dispatchSending",
  sent: "dispatchSent",
  failed: "dispatchFailed",
  delivery_unknown: "dispatchUnknown",
} as const

function isPending(receipt: TodoDispatchReceipt) {
  return receipt.status === "pending" || receipt.status === "sending"
}

function canStillSettle(receipt: TodoDispatchReceipt) {
  return (
    isPending(receipt) ||
    (receipt.status === "delivery_unknown" && receipt.roomId != null)
  )
}

export function useTodoDispatchReceipt(initial: TodoDispatchReceipt | null) {
  const [latest, setLatest] = useState<TodoDispatchReceipt | null>(null)
  const dispatchId = initial?.dispatchId
  const receipt = latest?.dispatchId === dispatchId ? latest : initial
  const pending = receipt != null && canStillSettle(receipt)
  const readReceipt = useCallback(async () => {
    if (dispatchId == null) return
    const backend = getActiveTransportGeneration()
    try {
      const result = await todoGetDispatch(dispatchId)
      if (backend === getActiveTransportGeneration())
        setLatest((current) =>
          current?.dispatchId === dispatchId && !canStillSettle(current)
            ? current
            : result
        )
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    }
  }, [dispatchId])
  useEffect(() => {
    if (!pending || dispatchId == null) return
    let disposed = false
    let stop: (() => void) | undefined
    const backend = getActiveTransportGeneration()
    const reconnect = onTransportReconnect(readReceipt)
    void subscribe<TodoDispatchReceipt>(
      TODO_DISPATCH_CHANGED_EVENT,
      (result) => {
        if (
          !disposed &&
          backend === getActiveTransportGeneration() &&
          result.dispatchId === dispatchId
        )
          setLatest((current) =>
            current?.dispatchId === dispatchId && !canStillSettle(current)
              ? current
              : result
          )
      }
    ).then(
      (unsubscribe) => {
        if (disposed) unsubscribe()
        else {
          stop = unsubscribe
          void readReceipt()
        }
      },
      () => {}
    )
    return () => {
      disposed = true
      stop?.()
      reconnect?.()
    }
  }, [dispatchId, pending, readReceipt])
  return { receipt, readReceipt }
}

export function TodoDispatchReceiptRow({
  receipt,
  onRefresh,
}: {
  receipt: TodoDispatchReceipt
  onRefresh: () => void
}) {
  const t = useTranslations("Todo")
  const route = useOptionalWorkbenchRoute()
  const { openTab } = useTabActions()
  const openDestination = async () => {
    if (!route) return
    if (receipt.channel === "work_task") {
      requestTasksFocus({ folderId: receipt.target.folderId })
      route.setRoute("tasks")
    } else if (receipt.channel === "assistant") {
      const ui = usePersonalAgentUi.getState()
      ui.setViewBot(receipt.target.assistantId)
      ui.showConversation()
      if (receipt.assistantMessageId != null) {
        ui.setPendingJump({
          bot: receipt.target.assistantId,
          row: receipt.assistantMessageId,
        })
      }
      route.setRoute("personalAgent")
    } else if (receipt.roomId) {
      requestGroupChatFocus({ roomId: receipt.roomId })
      route.setRoute("groupChat")
    } else if (receipt.conversationId != null) {
      const backend = getActiveTransportGeneration()
      try {
        const target = await personalAgentConversationTarget(
          receipt.conversationId
        )
        if (backend !== getActiveTransportGeneration()) return
        openTab(
          target.folder_id,
          target.conversation_id,
          target.agent_type,
          false,
          target.title ?? undefined
        )
        route.openConversations()
      } catch (error) {
        if (backend === getActiveTransportGeneration())
          toast.error(toErrorMessage(error))
      }
    }
  }
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-md border p-2 text-xs">
      <span className="font-medium">{t(CHANNEL_LABEL[receipt.channel])}</span>
      <Badge variant="outline" role="status">
        {t(STATUS_LABEL[receipt.status])}
      </Badge>
      <time className="text-muted-foreground" dateTime={receipt.createdAt}>
        {new Date(receipt.createdAt).toLocaleString()}
      </time>
      {receipt.status === "sent" && route && (
        <Button
          variant="ghost"
          size="xs"
          className="ms-auto"
          onClick={() => void openDestination()}
        >
          {t("openDispatchDestination")}
        </Button>
      )}
      {isPending(receipt) && (
        <Button
          variant="ghost"
          size="xs"
          className="ms-auto"
          onClick={onRefresh}
        >
          {t("refreshDispatchReceipt")}
        </Button>
      )}
    </div>
  )
}

export function TodoDispatchHistory({ goalId }: { goalId: string }) {
  const t = useTranslations("Todo")
  const [open, setOpen] = useState(false)
  const [receipts, setReceipts] = useState<TodoDispatchReceipt[] | null>(null)
  const backend = getActiveTransportGeneration()
  useEffect(() => {
    if (!open) return
    let disposed = false
    let release: (() => void) | undefined
    const read = async () => {
      try {
        const items = await todoListDispatches(goalId)
        if (!disposed && backend === getActiveTransportGeneration())
          setReceipts(items)
      } catch (error) {
        if (!disposed && backend === getActiveTransportGeneration())
          toast.error(toErrorMessage(error))
      }
    }
    void read()
    const reconnect = onTransportReconnect(read)
    void subscribe<TodoDispatchReceipt>(
      TODO_DISPATCH_CHANGED_EVENT,
      (receipt) => {
        if (receipt.goalId === goalId && !disposed) void read()
      }
    ).then(
      (stop) => {
        if (disposed) stop()
        else release = stop
      },
      () => {}
    )
    return () => {
      disposed = true
      release?.()
      reconnect?.()
    }
  }, [goalId, open, backend])
  const refresh = async (id: string) => {
    try {
      const updated = await todoGetDispatch(id)
      if (backend === getActiveTransportGeneration())
        setReceipts(
          (current) =>
            current?.map((item) => (item.dispatchId === id ? updated : item)) ??
            null
        )
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    }
  }
  return (
    <details
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
      className="space-y-2 rounded-md border p-3"
    >
      <summary className="cursor-pointer text-sm font-semibold">
        {t("dispatchHistory")}
      </summary>
      {receipts?.length === 0 && (
        <p className="text-xs text-muted-foreground">{t("noDispatches")}</p>
      )}
      {receipts?.map((receipt) => (
        <TodoDispatchReceiptRow
          key={receipt.dispatchId}
          receipt={receipt}
          onRefresh={() => void refresh(receipt.dispatchId)}
        />
      ))}
    </details>
  )
}
