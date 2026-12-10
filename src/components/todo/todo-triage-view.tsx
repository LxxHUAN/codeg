"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import {
  isTodoVersionConflict,
  todoUndoConflictKey,
  toErrorMessage,
} from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  todoRebindConversationTurnEvent,
  todoUndoConversationTurnEvent,
  todoUpdateGoal,
} from "@/lib/api"
import type { TodoConversationTurnEventItem, TodoGoalDetail } from "@/lib/types"
import { TodoSuggestionList } from "./todo-suggestions"
import {
  announceTodoChanged,
  todoRelationKey,
  turnEventReviewSignature,
} from "./todo-shared"

export function isPendingTurn(
  ev: TodoConversationTurnEventItem,
  reviewed: Record<string, string>
) {
  return !ev.revertedAt && reviewed[ev.id] !== turnEventReviewSignature(ev)
}

interface EventActions {
  goals: TodoGoalDetail[]
  onSelect: (id: string) => void
  onRefresh: () => Promise<void>
  onReview?: (ev: TodoConversationTurnEventItem) => void
  onChanged?: (goal: TodoGoalDetail) => void
}

function affectedFields(ev: TodoConversationTurnEventItem) {
  const fields = new Map<string, Set<string>>()
  const add = (id: string, field: string) => {
    if (!fields.has(id)) fields.set(id, new Set())
    fields.get(id)!.add(field)
  }
  for (const op of ev.ops) {
    const id = op.goalId ?? ev.goalId
    if (!id || op.op === "rebind" || op.op === "switch_goal") continue
    if (op.op === "create_goal") {
      for (const field of ["title", "description_md", "subgoals_md", "status"])
        add(id, field)
    } else if (op.op === "update_goal") {
      const fields = op.detail.trim()
        ? op.detail.split(",").map((field) => field.trim())
        : ev.relation === "complete"
          ? ["status"]
          : ["title", "description_md", "status"]
      for (const field of fields)
        if (["title", "description_md", "status"].includes(field))
          add(id, field)
    } else if (
      ["add_subgoals", "split_subgoal", "toggle_subgoal"].includes(op.op)
    ) {
      add(id, "subgoals_md")
    }
  }
  return fields
}

export function TodoTurnCard({
  ev,
  goals,
  onSelect,
  onRefresh,
  onReview,
  onChanged,
}: EventActions & { ev: TodoConversationTurnEventItem }) {
  const t = useTranslations("Todo")
  const [target, setTarget] = useState("")
  const [busy, setBusy] = useState(false)
  const backend = getActiveTransportGeneration()
  const live = () => backend === getActiveTransportGeneration()
  const goal = goals.find((g) => g.id === ev.goalId)
  const relation = (value: string) => {
    const key = todoRelationKey(value)
    return key ? t(key) : value
  }
  const run = async (action: () => Promise<void>) => {
    if (!live()) return
    setBusy(true)
    try {
      await action()
    } catch (error) {
      if (!live()) return
      if (isTodoVersionConflict(error)) {
        toast.error(t("goalWriteConflict"))
        void onRefresh()
      } else {
        const key = todoUndoConflictKey(error)
        toast.error(key ? t(key) : toErrorMessage(error))
      }
    } finally {
      setBusy(false)
    }
  }
  const lock = async () => {
    for (const [id, fields] of affectedFields(ev)) {
      const affected = goals.find((g) => g.id === id)
      if (!affected) throw new Error(t("sessionNoLinkedGoal"))
      const locked = new Set(affected.lockedFields)
      if ([...fields].every((field) => locked.has(field))) continue
      const updated = await todoUpdateGoal(id, {
        lockedFields: [...new Set([...locked, ...fields])],
        ...(affected.writeVersion !== undefined && {
          expectedVersion: affected.writeVersion,
        }),
      })
      if (!live()) return
      onChanged?.(updated)
      announceTodoChanged({ source: "todo-page", goal: updated })
    }
    onReview?.(ev)
  }
  return (
    <article className="space-y-2 border-b px-3 py-3 text-xs">
      <header className="flex flex-wrap items-center gap-2">
        <strong>{ev.conversationTitle || `#${ev.conversationId}`}</strong>
        <span className="rounded bg-muted px-1.5">{relation(ev.relation)}</span>
        {ev.revertedAt && <span>{t("sessionReverted")}</span>}
        <time className="ms-auto text-muted-foreground" dateTime={ev.createdAt}>
          {new Date(ev.createdAt).toLocaleString()}
        </time>
      </header>
      {ev.goalId && (
        <button
          disabled={!goal}
          className="text-primary"
          onClick={() => goal && onSelect(goal.id)}
        >
          {goal?.title || ev.goalTitle || ev.goalId}
        </button>
      )}
      <p className="whitespace-pre-wrap">{ev.summary}</p>
      {!!ev.omittedCount && (
        <p className="text-muted-foreground">
          {t("omittedContextItems", { count: ev.omittedCount })}
        </p>
      )}
      {!!ev.ops.length && (
        <ul className="list-inside list-disc text-muted-foreground">
          {ev.ops.map((op, i) => (
            <li key={i}>
              {[relation(op.op), op.goalTitle, op.detail]
                .filter(Boolean)
                .join(" · ")}
            </li>
          ))}
        </ul>
      )}
      {!!ev.skippedLocked.length && (
        <p className="text-amber-600">
          {t("sessionSkippedLocked", { fields: ev.skippedLocked.join(", ") })}
        </p>
      )}
      {!ev.revertedAt && (
        <fieldset disabled={busy} className="flex flex-wrap items-center gap-1">
          {onReview && (
            <>
              <Button size="sm" variant="outline" onClick={() => onReview(ev)}>
                {t("approve")}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                disabled={!affectedFields(ev).size}
                onClick={() => void run(lock)}
              >
                {t("lockAffected")}
              </Button>
            </>
          )}
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void run(async () => {
                await todoUndoConversationTurnEvent({ eventId: ev.id })
                if (!live()) return
                await onRefresh()
              })
            }
          >
            {t("sessionUndoTurn")}
          </Button>
          <select
            aria-label={t("sessionChooseGoal")}
            className="max-w-36 rounded border bg-background p-1"
            value={target}
            onChange={(e) => setTarget(e.target.value)}
          >
            <option value="">{t("sessionChooseGoal")}</option>
            {goals
              .filter((g) => g.id !== ev.goalId)
              .map((g) => (
                <option value={g.id} key={g.id}>
                  {g.title}
                </option>
              ))}
          </select>
          <Button
            size="sm"
            variant="ghost"
            disabled={
              !target ||
              target === ev.goalId ||
              !goals.some((g) => g.id === target)
            }
            onClick={() =>
              void run(async () => {
                await todoRebindConversationTurnEvent({
                  eventId: ev.id,
                  targetGoalId: target,
                })
                if (!live()) return
                setTarget("")
                await onRefresh()
              })
            }
          >
            {t("sessionRebindGoal")}
          </Button>
        </fieldset>
      )}
    </article>
  )
}

export function TodoTriageView({
  events,
  reviewed,
  onReview,
  hasMoreEvents,
  loadingEvents,
  onLoadMore,
  showSuggestions = false,
  ...actions
}: EventActions & {
  hasMoreEvents: boolean
  loadingEvents: boolean
  onLoadMore: () => void
  showSuggestions?: boolean
  events: TodoConversationTurnEventItem[]
  reviewed: Record<string, string>
}) {
  const t = useTranslations("Todo")
  return (
    <div className="min-h-0 flex-1 overflow-auto">
      {showSuggestions && <TodoSuggestionList className="p-3" />}
      {(["pending", "reviewed"] as const).map((section) => {
        const items = events.filter(
          (ev) => isPendingTurn(ev, reviewed) === (section === "pending")
        )
        return (
          <section key={section}>
            <h3 className="border-b bg-muted/50 px-3 py-2 text-xs font-semibold">
              {t(section)} · {items.length}
            </h3>
            {items.map((ev) => (
              <TodoTurnCard
                key={ev.id}
                ev={ev}
                {...actions}
                onReview={section === "pending" ? onReview : undefined}
              />
            ))}
          </section>
        )
      })}
      {hasMoreEvents && (
        <Button variant="ghost" disabled={loadingEvents} onClick={onLoadMore}>
          {t("sessionShowAllEvents")}
        </Button>
      )}
    </div>
  )
}
