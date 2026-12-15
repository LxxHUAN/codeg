"use client"

import { useState } from "react"
import { Link2, Unlink } from "lucide-react"
import { toast } from "sonner"
import { todoListGoals } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { useTranslations } from "next-intl"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import type { TodoConversationContext } from "@/lib/types"
import { countSubgoalProgress } from "./todo-markdown"
import { requestSelectTodoGoal } from "./todo-shared"

type ReferenceActions = {
  mutating?: boolean
  onLinkGoal?: (id: string) => void
  onUnlinkGoal?: (id: string) => void
}

type Choice = { id: string; title: string; folderName?: string | null }

function AssistantGoalPicker({
  onLinkGoal,
  mutating,
}: {
  onLinkGoal: (id: string) => void
  mutating?: boolean
}) {
  const t = useTranslations("Todo")
  const [choices, setChoices] = useState<Choice[] | null>(null)
  const [choice, setChoice] = useState("")
  const [loading, setLoading] = useState(false)

  async function open() {
    setLoading(true)
    try {
      const goals = await todoListGoals()
      setChoices(
        goals
          .filter((goal) => goal.status === "active")
          .map(({ id, title, folderName }) => ({ id, title, folderName }))
      )
    } catch (error) {
      toast.error(toErrorMessage(error))
    } finally {
      setLoading(false)
    }
  }

  if (!choices)
    return (
      <button
        type="button"
        className="flex w-fit items-center gap-1 px-3 py-1 text-xs text-muted-foreground hover:text-foreground"
        disabled={mutating || loading}
        onClick={() => void open()}
      >
        <Link2 aria-hidden className="size-3" />
        {t("linkToAssistant")}
      </button>
    )

  return (
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-1.5 text-xs">
      {choices.length ? (
        <>
          <select
            aria-label={t("sessionChooseGoal")}
            className="min-w-0 max-w-full flex-1 rounded border bg-background px-2 py-1"
            value={choice}
            disabled={mutating}
            onChange={(event) => setChoice(event.target.value)}
          >
            <option value="">{t("sessionChooseGoal")}</option>
            {choices.map(({ id, title, folderName }) => (
              <option key={id} value={id}>
                {folderName ? folderName + " · " : ""}
                {title}
              </option>
            ))}
          </select>
          <button
            type="button"
            className="text-primary disabled:opacity-50"
            disabled={mutating || !choice}
            onClick={() => onLinkGoal(choice)}
          >
            {t("linkToAssistant")}
          </button>
        </>
      ) : (
        <span className="text-muted-foreground">
          {t("sessionNoActiveGoal")}
        </span>
      )}
      <button
        type="button"
        disabled={mutating}
        onClick={() => {
          setChoice("")
          setChoices(null)
        }}
      >
        {t("cancel")}
      </button>
    </div>
  )
}

export function TodoGoalReference({
  context,
  onLinkGoal,
  onUnlinkGoal,
  mutating,
}: ReferenceActions & {
  context: TodoConversationContext | null
}) {
  const route = useOptionalWorkbenchRoute()
  const t = useTranslations("Todo")
  if (!context?.policy?.enabled) return null
  const goal =
    context.policy.effect === "reference" &&
    context.policy.origin === "assistant_selection"
      ? context.linkedGoals.find(
          (item) =>
            item.id === context.activeGoalId &&
            item.status === "active" &&
            item.linkedConversationIds.includes(context.conversationId)
        )
      : undefined
  if (!goal) {
    if (!onLinkGoal || !context.policy.canAddMessage) return null
    return (
      <AssistantGoalPicker
        key={context.conversationId}
        onLinkGoal={onLinkGoal}
        mutating={mutating}
      />
    )
  }
  const { done, total } = countSubgoalProgress(goal.subgoalsMd)
  return (
    <div className="flex items-start gap-2 border-b px-3 py-1.5 text-xs">
      <details className="min-w-0 flex-1">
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
      {onUnlinkGoal && (
        <button
          type="button"
          className="flex shrink-0 items-center gap-1 text-muted-foreground hover:text-foreground"
          disabled={mutating}
          onClick={() => onUnlinkGoal(goal.id)}
        >
          <Unlink aria-hidden className="size-3" />
          {t("sessionUnlinkGoal")}
        </button>
      )}
    </div>
  )
}
