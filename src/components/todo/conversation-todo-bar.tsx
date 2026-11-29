"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Link2, Target, Unlink } from "lucide-react"
import { toast } from "sonner"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { todoListGoals } from "@/lib/api"
import type { TodoConversationContext, TodoGoalDetail } from "@/lib/types"
import { countSubgoalProgress } from "./todo-markdown"
import { requestSelectTodoGoal } from "./todo-shared"

export function ConversationTodoToggle({
  enabled,
  onToggle,
  disabled = false,
}: {
  enabled: boolean
  onToggle: (next: boolean) => void
  disabled?: boolean
}) {
  const t = useTranslations("Todo")
  return (
    <button
      type="button"
      aria-pressed={enabled}
      disabled={disabled}
      title={t("sessionTrackTooltip")}
      onClick={() => onToggle(!enabled)}
      className={`inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full border px-2 py-1 text-xs cursor-pointer transition-colors hover:bg-muted/60 disabled:cursor-not-allowed disabled:opacity-50 ${enabled ? "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" : "border-border text-muted-foreground"}`}
    >
      <Target className="size-3.5" />
      {t(enabled ? "sessionTrackOn" : "sessionTrackOff")}
    </button>
  )
}

export function ConversationTodoBar({
  context,
  onSetActiveGoal,
  onLinkGoal,
  onUnlinkGoal,
  onUndoEvent,
  onRebindEvent,
  mutating = false,
}: {
  context: TodoConversationContext | null
  mutating?: boolean
  onSetActiveGoal: (goalId: string | null) => void
  onLinkGoal: (goalId: string) => void
  onUnlinkGoal: (goalId: string) => void
  onUndoEvent: (eventId: string) => void
  onRebindEvent: (eventId: string, goalId: string) => void
}) {
  const t = useTranslations("Todo")
  const { setRoute } = useWorkbenchRoute()
  const [menuOpen, setMenuOpen] = useState(false)
  const [activityOpen, setActivityOpen] = useState(false)
  const [expandedEvents, setExpandedEvents] = useState(false)
  const [allGoals, setAllGoals] = useState<TodoGoalDetail[]>([])
  if (!context?.eligible) return null
  const empty = !context.linkedGoals.length && !context.recentEvents.length

  const active = context.activeGoalId
    ? (context.linkedGoals.find((goal) => goal.id === context.activeGoalId) ??
      null)
    : null
  const progress = active ? countSubgoalProgress(active.subgoalsMd) : null
  const openGoal = (goalId: string) => {
    requestSelectTodoGoal(goalId)
    setRoute("todo")
  }
  const loadGoals = () => {
    setMenuOpen((open) => !open)
    void todoListGoals()
      .then(setAllGoals)
      .catch((error) => toast.error(String(error)))
  }
  const toggleActivity = () => {
    setActivityOpen((open) => !open)
    void todoListGoals()
      .then(setAllGoals)
      .catch((error) => toast.error(String(error)))
  }
  const originLabel = (origin?: string) =>
    t(
      origin === "agent" || origin === "agent_auto" || origin === "fallback"
        ? "sessionOriginAgent"
        : origin === "system"
          ? "sessionOriginSystem"
          : "sessionOriginUser"
    )
  const relationLabel = (relation: string) => {
    switch (relation) {
      case "create_goal":
        return t("sessionRelationCreate")
      case "fallback_create":
        return t("sessionRelationFallbackCreate")
      case "continue":
        return t("sessionRelationContinue")
      case "split":
        return t("sessionRelationSplit")
      case "split_subgoal":
        return t("sessionRelationSplitSubgoal")
      case "switch_goal":
        return t("sessionRelationSwitch")
      case "complete":
        return t("sessionRelationComplete")
      case "update_goal":
        return t("sessionRelationUpdateGoal")
      case "add_subgoals":
        return t("sessionRelationAddSubgoals")
      case "toggle_subgoal":
        return t("sessionRelationToggleSubgoal")
      case "rebind":
        return t("sessionRelationRebind")
      case "none":
        return t("sessionRelationNone")
      default:
        return relation
    }
  }

  return (
    <div className="border-b border-border bg-background/95 px-3 py-1.5 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <Target
          className={`size-3.5 ${empty ? "text-muted-foreground" : "text-emerald-600"}`}
        />
        <span className="text-muted-foreground">{t("sessionGoal")}</span>
        {active ? (
          <>
            <span
              className="max-w-64 truncate font-medium"
              title={active.title}
            >
              {active.title}
            </span>
            <span className="text-muted-foreground">
              {t("doneCount", {
                done: progress?.done ?? 0,
                total: progress?.total ?? 0,
              })}
            </span>
            <span className="rounded bg-muted px-1.5 py-0.5">
              {originLabel(active.origin)}
            </span>
          </>
        ) : (
          <span className="text-muted-foreground">
            {t(empty ? "sessionNoLinkedGoal" : "sessionNoActiveGoal")}
          </span>
        )}
        <button
          type="button"
          onClick={loadGoals}
          className="rounded border px-2 py-0.5"
        >
          {t("sessionManageGoals")}
        </button>
        {!empty && (
          <button
            type="button"
            onClick={toggleActivity}
            className="rounded border px-2 py-0.5"
            aria-expanded={activityOpen}
          >
            {t("sessionRecentSync", { count: context.recentEvents.length })}
          </button>
        )}
      </div>
      {menuOpen && (
        <div className="mt-2 flex flex-wrap items-center gap-2 rounded border p-2">
          {context.linkedGoals.map((goal) => (
            <div
              key={goal.id}
              className="inline-flex items-center gap-1 rounded border px-1.5 py-1"
            >
              <button
                type="button"
                onClick={() => onSetActiveGoal(goal.id)}
                disabled={mutating}
                aria-label={t("sessionSwitchGoal", { title: goal.title })}
              >
                {goal.title}
              </button>
              <button
                type="button"
                onClick={() => onUnlinkGoal(goal.id)}
                disabled={mutating}
                title={t("sessionUnlinkGoal")}
                aria-label={t("sessionUnlinkGoal")}
              >
                <Unlink className="size-3" />
              </button>
              <button
                type="button"
                onClick={() => openGoal(goal.id)}
                title={t("sessionEditGoal")}
              >
                {t("edit")}
              </button>
            </div>
          ))}
          <label className="inline-flex items-center gap-1">
            <Link2 className="size-3" />
            {t("sessionLinkGoal")}
            <select
              aria-label={t("sessionLinkGoal")}
              defaultValue=""
              disabled={mutating}
              onChange={(event) => {
                if (event.target.value) onLinkGoal(event.target.value)
                event.target.value = ""
              }}
              className="max-w-44 rounded border bg-background p-1"
            >
              <option value="">{t("sessionChooseGoal")}</option>
              {allGoals
                .filter(
                  (goal) =>
                    !context.linkedGoals.some((linked) => linked.id === goal.id)
                )
                .map((goal) => (
                  <option key={goal.id} value={goal.id}>
                    {goal.title}
                  </option>
                ))}
            </select>
          </label>
          {active && (
            <button
              type="button"
              className="text-primary"
              onClick={() => openGoal(active.id)}
            >
              {t("sessionEditGoal")}
            </button>
          )}
        </div>
      )}
      {activityOpen && (
        <div className="mt-2 space-y-2">
          {(expandedEvents
            ? context.recentEvents
            : context.recentEvents.slice(0, 5)
          ).map((event) => (
            <div key={event.id} className="rounded border p-2">
              <div className="flex flex-wrap items-center gap-2">
                <span className="rounded bg-muted px-1.5 py-0.5">
                  {relationLabel(event.relation)}
                </span>
                <span className="font-medium">
                  {event.goalTitle ?? t("sessionNoActiveGoal")}
                </span>
                {event.revertedAt && (
                  <span className="text-muted-foreground">
                    {t("sessionReverted")}
                  </span>
                )}
              </div>
              <p className="mt-1">{event.summary}</p>
              {event.ops.length > 0 && (
                <ul className="mt-1 list-inside list-disc text-muted-foreground">
                  {event.ops.map((op, index) => (
                    <li key={`${op.op}-${index}`}>{op.detail}</li>
                  ))}
                </ul>
              )}
              {event.skippedLocked.length > 0 && (
                <p className="mt-1 text-amber-700 dark:text-amber-300">
                  {t("sessionSkippedLocked", {
                    fields: event.skippedLocked.join(", "),
                  })}
                </p>
              )}
              {!event.revertedAt && (
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    className="text-primary"
                    onClick={() => onUndoEvent(event.id)}
                    disabled={mutating}
                  >
                    {t("sessionUndoTurn")}
                  </button>
                  <label>
                    {t("sessionRebindGoal")}
                    <select
                      aria-label={t("sessionRebindGoal")}
                      defaultValue=""
                      disabled={mutating}
                      onChange={(e) => {
                        if (e.target.value)
                          onRebindEvent(event.id, e.target.value)
                        e.target.value = ""
                      }}
                      className="ml-1 rounded border bg-background p-1"
                    >
                      <option value="">{t("sessionChooseGoal")}</option>
                      {allGoals
                        .filter((goal) => goal.id !== event.goalId)
                        .map((goal) => (
                          <option key={goal.id} value={goal.id}>
                            {goal.title}
                          </option>
                        ))}
                    </select>
                  </label>
                  {event.goalId && (
                    <button
                      type="button"
                      className="text-primary"
                      onClick={() => openGoal(event.goalId!)}
                    >
                      {t("edit")}
                    </button>
                  )}
                </div>
              )}
            </div>
          ))}
          {context.recentEvents.length > 5 && (
            <button
              type="button"
              className="text-primary"
              aria-expanded={expandedEvents}
              onClick={() => setExpandedEvents((value) => !value)}
            >
              {t(
                expandedEvents
                  ? "sessionShowFewerEvents"
                  : "sessionShowAllEvents"
              )}
            </button>
          )}
        </div>
      )}
    </div>
  )
}
