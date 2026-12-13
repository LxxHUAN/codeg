"use client"

import { useTranslations } from "next-intl"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import type { TodoConversationContext } from "@/lib/types"
import { countSubgoalProgress } from "./todo-markdown"
import { requestSelectTodoGoal } from "./todo-shared"

export function TodoGoalReference({
  context,
}: {
  context: TodoConversationContext | null
}) {
  const route = useOptionalWorkbenchRoute()
  const t = useTranslations("Todo")
  if (context?.policy?.effect !== "reference") return null
  const goal = context.linkedGoals.find(
    (goal) => goal.id === context.activeGoalId
  )
  if (
    goal?.status !== "active" ||
    !goal.linkedConversationIds.includes(context.conversationId)
  )
    return null
  const { done, total } = countSubgoalProgress(goal.subgoalsMd)
  return (
    <details className="border-b px-3 py-1.5 text-xs">
      <summary className="cursor-pointer text-muted-foreground">
        {t("sessionGoal")} ·{" "}
        <strong className="text-foreground">{goal.title}</strong>
        {total > 0 && ` · ${t("doneCount", { done, total })}`}
      </summary>
      {goal.descriptionMd && (
        <p className="mt-1 line-clamp-3 whitespace-pre-wrap">
          {goal.descriptionMd}
        </p>
      )}
      {route && (
        <button
          type="button"
          className="mt-1 text-primary"
          onClick={() => {
            requestSelectTodoGoal(goal.id)
            route.setRoute("todo")
          }}
        >
          {t("openFull")}
        </button>
      )}
    </details>
  )
}
