"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { LockKeyhole } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { personalAgentBots, todoDispatch, todoReopenGoal } from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import type {
  RosterEntry,
  TodoDispatchDestination,
  TodoDispatchReceipt,
  TodoDispatchRequest,
  TodoGoalDetail,
} from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  TodoDispatchReceiptRow,
  useTodoDispatchReceipt,
} from "./todo-dispatch-history"
import { parseSubgoalsMd, resolveTodoSubgoalBlocks } from "./todo-markdown"
import { statusLabels, todoStatuses } from "./todo-shared"

const CHANNELS = {
  continue_conversation: "continueConversation",
  new_conversation: "conversation",
  work_task: "taskBoard",
  assistant: "assistant",
} as const

const REJECTED = new Set([
  "invalid_input",
  "not_found",
  "permission_denied",
  "todo_version_conflict",
  "idempotency_conflict",
])

// Keep an unanswered submission available when the dialog is closed and
// reopened during the same workspace session.
const attempts = new Map<
  string,
  { goal: TodoGoalDetail; request: TodoDispatchRequest }
>()
onActiveTransportChange(() => attempts.clear())

export function TodoVersionedDispatch({
  goal,
  subgoalId,
  subgoalIndex,
  onClose,
  onGoalChanged,
  onRefreshGoal,
}: {
  goal: TodoGoalDetail
  subgoalId: string | null
  subgoalIndex: number | null
  onClose: () => void
  onGoalChanged: (goal: TodoGoalDetail) => void
  onRefreshGoal: () => Promise<void>
}) {
  const t = useTranslations("Todo")
  const [backend] = useState(getActiveTransportGeneration)
  const active = () => backend === getActiveTransportGeneration()
  const attemptKey = JSON.stringify([backend, goal.id, subgoalId])
  const [initial] = useState(() => attempts.get(attemptKey))
  const [snapshot] = useState(() => initial?.goal ?? goal)
  const [attempt, setAttempt] = useState(initial?.request ?? null)
  const [received, setReceived] = useState<TodoDispatchReceipt | null>(null)
  const { receipt, readReceipt } = useTodoDispatchReceipt(received)
  const [submitting, setSubmitting] = useState(false)
  const [conflict, setConflict] = useState<string | null>(null)
  const inFlight = useRef(false)
  const closing = useRef(false)
  const folders = useAppWorkspaceStore((state) => state.allFolders)
  const conversations = useAppWorkspaceStore((state) => state.conversations)
  const projectFolders = folders.filter((folder) => folder.kind === "regular")
  const linkedIds = snapshot.linkedConversationIds ?? []
  const retryTarget = initial?.request.target
  const [channel, setChannel] = useState<TodoDispatchDestination["channel"]>(
    initial?.request.channel ??
      (linkedIds.length > 0 ? "continue_conversation" : "new_conversation")
  )
  const [folderId, setFolderId] = useState<number | null>(
    retryTarget && "folderId" in retryTarget
      ? (retryTarget.folderId ?? null)
      : (projectFolders.find((folder) => folder.id === snapshot.folderId)?.id ??
          null)
  )
  const [conversationId, setConversationId] = useState<number | null>(
    retryTarget && "conversationId" in retryTarget
      ? retryTarget.conversationId
      : (linkedIds[0] ?? null)
  )
  const initialDescription =
    retryTarget && "changeDescription" in retryTarget
      ? retryTarget.changeDescription
      : ""
  const changeDescription = useRef(initialDescription)
  const mountDescription = useCallback((input: HTMLTextAreaElement | null) => {
    if (input) input.value = changeDescription.current
  }, [])
  const [hasChanges, setHasChanges] = useState(
    () => initialDescription.trim().length > 0
  )
  const [assistantId, setAssistantId] = useState<number | null>(
    retryTarget && "assistantId" in retryTarget ? retryTarget.assistantId : null
  )
  const [assistants, setAssistants] = useState<RosterEntry[]>([])
  const [attachmentIds, setAttachmentIds] = useState(
    () =>
      initial?.request.attachmentIds ??
      snapshot.attachments
        .filter((a) => a.includeInDispatch && a.exists)
        .map((a) => a.id)
  )

  useEffect(() => {
    if (channel !== "assistant") return
    let disposed = false
    void personalAgentBots().then(
      (list) => {
        if (disposed || backend !== getActiveTransportGeneration()) return
        const available = list.filter((bot) => bot.has_brain && !bot.hidden)
        setAssistants(available)
        setAssistantId((current) => current ?? available[0]?.id ?? null)
      },
      (error) => {
        if (!disposed && backend === getActiveTransportGeneration())
          toast.error(toErrorMessage(error))
      }
    )
    return () => {
      disposed = true
    }
  }, [channel, backend])

  const subgoal = useMemo(() => {
    if (subgoalId == null) return null
    const blocks = parseSubgoalsMd(snapshot.subgoalsMd)
    const subgoals = resolveTodoSubgoalBlocks(blocks, snapshot.subgoals ?? [])
    const index = [...subgoals].find(([, id]) => id === subgoalId)?.[0]
    const selected = index == null ? null : blocks[index]
    return selected?.kind === "task" ? selected : null
  }, [snapshot, subgoalId])
  const expectedWriteVersion =
    snapshot.writeVersionDecimal ??
    (snapshot.writeVersion != null &&
    Number.isSafeInteger(snapshot.writeVersion)
      ? String(snapshot.writeVersion)
      : null)
  const canReopen =
    snapshot.status === "done" ||
    snapshot.status === "archived" ||
    subgoal?.checked === true
  const versionReady =
    expectedWriteVersion != null && (subgoalIndex == null || subgoal != null)
  const frozen =
    submitting || attempt != null || receipt != null || conflict != null
  const destination = (): TodoDispatchDestination | null => {
    switch (channel) {
      case "continue_conversation": {
        const changes = changeDescription.current.trim()
        return conversationId != null && changes
          ? {
              channel,
              target: {
                conversationId,
                changeDescription: changes,
              },
            }
          : null
      }
      case "new_conversation":
        return { channel, target: folderId == null ? {} : { folderId } }
      case "work_task":
        return folderId != null ? { channel, target: { folderId } } : null
      case "assistant":
        return assistantId != null ? { channel, target: { assistantId } } : null
    }
  }
  const destinationReady =
    channel === "continue_conversation"
      ? conversationId != null && hasChanges
      : channel === "work_task"
        ? folderId != null
        : channel === "assistant"
          ? assistantId != null
          : true
  const submit = async (reopenOnly: boolean) => {
    if (inFlight.current || !active() || conflict || receipt) return
    const destinationValue = reopenOnly ? null : destination()
    if (!attempt && (!versionReady || (!reopenOnly && !destinationValue)))
      return
    const basis = {
      goalId: snapshot.id,
      ...(subgoalId != null && { subgoalId }),
      expectedWriteVersion: expectedWriteVersion ?? "",
    }
    inFlight.current = true
    setSubmitting(true)
    try {
      if (reopenOnly) {
        const updated = await todoReopenGoal(basis)
        if (!active()) return
        onGoalChanged(updated)
        toast.success(t("goalReopened"))
        onClose()
        return
      }
      if (!attempt && !destinationValue) return
      const request = attempt ?? {
        ...basis,
        ...destinationValue!,
        idempotencyKey: randomUUID(),
        reopen: canReopen,
        attachmentIds,
      }
      attempts.set(attemptKey, { goal: snapshot, request })
      setAttempt(request)
      const created = await todoDispatch(request)
      if (!active()) return
      attempts.delete(attemptKey)
      setAttempt(null)
      setReceived(created)
      if (request.reopen) void onRefreshGoal()
    } catch (error) {
      if (!active()) return
      const code = extractAppCommandError(error)?.code
      if (code && REJECTED.has(code)) {
        attempts.delete(attemptKey)
        setAttempt(null)
      }
      if (code === "todo_version_conflict" || code === "idempotency_conflict") {
        setConflict(
          t(
            code === "todo_version_conflict"
              ? "goalWriteConflict"
              : "dispatchRequestConflict"
          )
        )
      } else toast.error(toErrorMessage(error))
    } finally {
      inFlight.current = false
      setSubmitting(false)
    }
  }
  const closeConflict = async () => {
    if (closing.current) return
    closing.current = true
    try {
      await onRefreshGoal()
      if (active()) onClose()
    } finally {
      closing.current = false
    }
  }

  return (
    <DialogContent className="max-h-[85vh] max-w-2xl overflow-y-auto">
      <DialogHeader>
        <DialogTitle>
          {t(subgoalIndex == null ? "dispatchGoal" : "dispatchSubgoal")}
        </DialogTitle>
        <DialogDescription>{t("dispatchSnapshot")}</DialogDescription>
      </DialogHeader>
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 rounded-md border bg-muted/40 p-3 text-xs">
        <dt className="flex items-center gap-1">
          <LockKeyhole className="size-3" />
          {t("sessionGoal")}
        </dt>
        <dd className="font-medium break-words">{snapshot.title}</dd>
        {subgoal && (
          <>
            <dt>{t("subgoals")}</dt>
            <dd className="break-words">{subgoal.text}</dd>
          </>
        )}
        <dt>{t("status")}</dt>
        <dd>
          {todoStatuses.includes(snapshot.status as keyof typeof statusLabels)
            ? t(statusLabels[snapshot.status as keyof typeof statusLabels])
            : snapshot.status}
        </dd>
        <dt>{t("folder")}</dt>
        <dd>{snapshot.folderName ?? t("noFolder")}</dd>
        <dt>{t("goalVersion")}</dt>
        <dd className="tabular-nums">{expectedWriteVersion ?? "—"}</dd>
      </dl>
      {receipt ? (
        <TodoDispatchReceiptRow receipt={receipt} onRefresh={readReceipt} />
      ) : (
        <fieldset
          disabled={frozen}
          className="space-y-3 text-sm disabled:opacity-70"
        >
          <div className="flex flex-wrap gap-2">
            {(Object.keys(CHANNELS) as (keyof typeof CHANNELS)[]).map(
              (value) => (
                <label key={value} className="flex items-center gap-1">
                  <input
                    type="radio"
                    name="todo-dispatch-destination"
                    checked={channel === value}
                    disabled={
                      value === "continue_conversation" &&
                      linkedIds.length === 0
                    }
                    onChange={() => setChannel(value)}
                  />
                  {t(CHANNELS[value])}
                </label>
              )
            )}
          </div>
          {channel === "continue_conversation" && (
            <div className="grid gap-2">
              <select
                aria-label={t("targetConversation")}
                className="h-9 w-full rounded border bg-background px-2"
                value={conversationId ?? ""}
                onChange={(e) => setConversationId(Number(e.target.value))}
              >
                {linkedIds.map((id) => (
                  <option key={id} value={id}>
                    {conversations.find((item) => item.id === id)?.title ??
                      `#${id}`}
                  </option>
                ))}
              </select>
              <label className="grid gap-1">
                {t("changeDescription")}
                <textarea
                  className="min-h-20 rounded border bg-background p-2"
                  ref={mountDescription}
                  defaultValue={initialDescription}
                  onChange={(e) => {
                    changeDescription.current = e.target.value
                    const hasText = e.target.value.trim().length > 0
                    if (hasText !== hasChanges) setHasChanges(hasText)
                  }}
                />
              </label>
            </div>
          )}
          {(channel === "work_task" || channel === "new_conversation") && (
            <select
              aria-label={t("targetFolder")}
              className="h-9 w-full rounded border bg-background px-2"
              value={folderId ?? ""}
              onChange={(e) =>
                setFolderId(e.target.value ? Number(e.target.value) : null)
              }
            >
              <option value="">
                {t(channel === "work_task" ? "chooseFolder" : "noFolder")}
              </option>
              {projectFolders.map((folder) => (
                <option key={folder.id} value={folder.id}>
                  {folder.name}
                </option>
              ))}
            </select>
          )}
          {channel === "assistant" && (
            <select
              aria-label={t("targetAssistant")}
              className="h-9 w-full rounded border bg-background px-2"
              value={assistantId ?? ""}
              onChange={(e) =>
                setAssistantId(e.target.value ? Number(e.target.value) : null)
              }
            >
              <option value="">{t("targetAssistant")}</option>
              {assistants.map((bot) => (
                <option key={bot.id} value={bot.id}>
                  {bot.name || t("assistant")}
                </option>
              ))}
            </select>
          )}
          {snapshot.attachments.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {snapshot.attachments.map((attachment) => (
                <label
                  key={attachment.id}
                  className="flex items-center gap-1 rounded border p-1 text-xs"
                >
                  <input
                    type="checkbox"
                    disabled={!attachment.exists}
                    checked={attachmentIds.includes(attachment.id)}
                    onChange={(event) => {
                      const checked = event.target.checked
                      setAttachmentIds((ids) =>
                        checked
                          ? [...ids, attachment.id]
                          : ids.filter((id) => id !== attachment.id)
                      )
                    }}
                  />
                  {attachment.displayName}
                </label>
              ))}
            </div>
          )}
        </fieldset>
      )}
      {conflict && (
        <p role="alert" className="text-sm text-destructive">
          {conflict}
        </p>
      )}
      {attempt && !submitting && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("dispatchRetryHint")}
        </p>
      )}
      <DialogFooter>
        <Button variant="outline" onClick={onClose} disabled={submitting}>
          {t(receipt ? "closeDetail" : "cancel")}
        </Button>
        {conflict ? (
          <Button onClick={() => void closeConflict()}>
            {t("reviewLatestGoal")}
          </Button>
        ) : (
          !receipt && (
            <>
              {canReopen && attempt == null && (
                <Button
                  variant="outline"
                  disabled={submitting || !versionReady}
                  onClick={() => void submit(true)}
                >
                  {t("reopenOnly")}
                </Button>
              )}
              <Button
                disabled={
                  submitting ||
                  (!attempt && (!versionReady || !destinationReady))
                }
                onClick={() => void submit(false)}
              >
                {t(
                  attempt
                    ? "retryDispatch"
                    : canReopen
                      ? "reopenAndDispatch"
                      : "dispatch"
                )}
              </Button>
            </>
          )
        )}
      </DialogFooter>
    </DialogContent>
  )
}
