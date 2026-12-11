"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { todoGetGoalTombstone } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import type {
  TodoAuditGoalSnapshot,
  TodoConversationTurnEventItem,
  TodoGoalTombstoneResult,
} from "@/lib/types"
import { countSubgoalProgress } from "./todo-markdown"
import { statusLabels, todoStatuses } from "./todo-shared"

type Translate = ReturnType<typeof useTranslations<"Todo">>

const FIELDS = {
  title: "reviewTitle",
  description_md: "description",
  status: "status",
  subgoals_md: "subgoals",
} as const

function statusName(status: string, t: Translate) {
  const key = todoStatuses.find((value) => value === status)
  return key ? t(statusLabels[key]) : status
}

function fieldLabel(field: string, t: Translate) {
  return Object.prototype.hasOwnProperty.call(FIELDS, field)
    ? t(FIELDS[field as keyof typeof FIELDS])
    : field
}

function BeforeAfter({
  label,
  before,
  after,
}: {
  label: string
  before: string
  after: string
}) {
  const t = useTranslations("Todo")
  return (
    <div className="grid gap-1">
      <strong>{label}</strong>
      <dl className="grid min-w-0 grid-cols-2 gap-1">
        {[
          [t("reviewBefore"), before],
          [t("reviewAfter"), after],
        ].map(([heading, text]) => (
          <div className="min-w-0 rounded bg-muted/60 px-2 py-1" key={heading}>
            <dt className="text-muted-foreground">{heading}</dt>
            <dd className="max-h-28 overflow-auto whitespace-pre-wrap break-words">
              {text || "—"}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  )
}

export function TodoAuditDiff({
  event,
}: {
  event: TodoConversationTurnEventItem
}) {
  const t = useTranslations("Todo")
  const { beforeSnapshot, afterSnapshot } = event
  if (!afterSnapshot || (event.schemaVersion ?? 1) < 2) {
    return (
      <div className="text-muted-foreground">
        {t("reviewHistoricalMissing")}
      </div>
    )
  }

  const before = new Map(beforeSnapshot?.goals.map((goal) => [goal.id, goal]))
  const after = new Map(afterSnapshot.goals.map((goal) => [goal.id, goal]))
  const created = new Set([
    ...(beforeSnapshot?.createdGoalIds ?? []),
    ...(afterSnapshot.createdGoalIds ?? []),
  ])
  const ids = new Set([...before.keys(), ...after.keys()])
  const progress = (snapshot?: TodoAuditGoalSnapshot) => {
    const { done, total } = countSubgoalProgress(snapshot?.subgoalsMd ?? "")
    return t("doneCount", { done, total })
  }
  return (
    <div className="space-y-2">
      {!beforeSnapshot && (
        <p className="text-muted-foreground">{t("reviewHistoricalMissing")}</p>
      )}
      {[...ids].map((id) => {
        const prev = before.get(id)
        const next = after.get(id)
        if (!next || (!prev && !created.has(id))) return null
        const splitCount = event.ops.filter(
          (op) =>
            op.op === "split_subgoal" && (op.goalId ?? event.goalId) === id
        ).length
        const fields = [
          [t("reviewTitle"), prev?.title ?? "", next.title],
          [t("description"), prev?.descriptionMd ?? "", next.descriptionMd],
          [
            t("status"),
            prev ? statusName(prev.status, t) : "",
            statusName(next.status, t),
          ],
        ]
        return (
          <section key={id} className="space-y-1.5">
            {ids.size > 1 && <h4 className="font-semibold">{next.title}</h4>}
            {fields
              .filter(([, oldValue, newValue]) => oldValue !== newValue)
              .map(([label, oldValue, newValue]) => (
                <BeforeAfter
                  key={label}
                  label={label}
                  before={oldValue}
                  after={newValue}
                />
              ))}
            {(prev?.subgoalsMd !== next.subgoalsMd || splitCount > 0) && (
              <BeforeAfter
                label={t("subgoals")}
                before={progress(prev)}
                after={progress(next)}
              />
            )}
            {splitCount > 0 && (
              <p>{t("reviewSplitCount", { count: splitCount })}</p>
            )}
          </section>
        )
      })}
      {!!event.skippedLockedPreview?.length && (
        <dl className="space-y-1 border-s-2 border-amber-500 ps-2">
          <dt className="font-semibold">{t("reviewLockedPreview")}</dt>
          {event.skippedLockedPreview.map(({ goalId, field, value }, index) => (
            <dd className="space-y-0.5" key={`${goalId}:${field}:${index}`}>
              <span className="text-muted-foreground">
                {after.get(goalId)?.title ??
                  before.get(goalId)?.title ??
                  goalId}{" "}
                · {fieldLabel(field, t)}
              </span>
              <p className="max-h-24 overflow-auto whitespace-pre-wrap break-words">
                {value || "—"}
              </p>
            </dd>
          ))}
        </dl>
      )}
    </div>
  )
}

export function TodoGoalTombstoneDialog({
  goalId,
  onClose,
}: {
  goalId: string
  onClose: () => void
}) {
  const t = useTranslations("Todo")
  const [result, setResult] = useState<TodoGoalTombstoneResult | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    const backend = getActiveTransportGeneration()
    let open = true
    const live = () => open && backend === getActiveTransportGeneration()
    void todoGetGoalTombstone(goalId).then(
      (data) => {
        if (live()) setResult(data)
      },
      (failure) => {
        if (live()) setError(toErrorMessage(failure))
      }
    )
    return () => {
      open = false
    }
  }, [goalId])
  const snapshot = result?.tombstone?.snapshot
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="max-h-[85vh] overflow-auto">
        <DialogHeader>
          <DialogTitle>{t("reviewTombstone")}</DialogTitle>
          <DialogDescription>
            {error ??
              (result?.status === "expired"
                ? t("reviewExpired")
                : result
                  ? result.tombstone
                    ? t("reviewDeletedAt", {
                        time: new Date(
                          result.tombstone.deletedAt
                        ).toLocaleString(),
                      })
                    : t("reviewSnapshotMissing")
                  : t("reviewLoading"))}
          </DialogDescription>
        </DialogHeader>
        {result?.status === "available" && snapshot && (
          <div className="space-y-3 text-sm">
            <h3 className="font-semibold">{snapshot.title}</h3>
            <dl className="space-y-2">
              <div>
                <dt className="font-medium">{t("status")}</dt>
                <dd>{statusName(snapshot.status, t)}</dd>
              </div>
              {snapshot.priority && (
                <div>
                  <dt className="font-medium">{t("priority")}</dt>
                  <dd>{snapshot.priority.toUpperCase()}</dd>
                </div>
              )}
              <div>
                <dt className="font-medium">{t("description")}</dt>
                <dd className="whitespace-pre-wrap break-words">
                  {snapshot.descriptionMd || "—"}
                </dd>
              </div>
              <div>
                <dt className="font-medium">{t("subgoals")}</dt>
                <dd className="whitespace-pre-wrap break-words">
                  {snapshot.subgoalsMd || "—"}
                </dd>
              </div>
              {snapshot.lockedFields.length > 0 && (
                <div>
                  <dt className="font-medium">{t("locks")}</dt>
                  <dd>
                    {snapshot.lockedFields
                      .map((field) => fieldLabel(field, t))
                      .join(" · ")}
                  </dd>
                </div>
              )}
            </dl>
            {!!snapshot.linkedConversationIds?.length && (
              <p className="text-muted-foreground">
                {t("sessionLinkedCount", {
                  count: snapshot.linkedConversationIds.length,
                })}
              </p>
            )}
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
