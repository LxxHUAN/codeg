"use client"

import { useCallback, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { todoUpdateGoal } from "@/lib/api"
import type { TodoGoalDetail } from "@/lib/types"
import { useTodoGoalSync } from "@/components/todo/use-todo-goal-sync"
import {
  TodoPriorityIcon,
  TodoProgressRing,
  TodoStatusIcon,
} from "@/components/todo/todo-icons"
import {
  countSubgoalBlocksProgress,
  parseSubgoalsMd,
  serializeSubgoalsMd,
} from "@/components/todo/todo-markdown"
import {
  announceTodoChanged,
  normalizeTodoPriority,
  requestSelectTodoGoal,
  todoPriorityRank,
} from "@/components/todo/todo-shared"

function isOpenGoal(goal: TodoGoalDetail) {
  return goal.status === "active" || goal.status === "planning"
}

export function AuxPanelTodoTab() {
  const t = useTranslations("Todo")
  const { setRoute } = useWorkbenchRoute()
  const [goals, setGoals] = useState<TodoGoalDetail[]>([])
  const [quick, setQuick] = useState<Record<string, string>>({})
  const cards = useMemo(
    () =>
      [...goals]
        .sort(
          (a, b) =>
            Number(b.pinned) - Number(a.pinned) ||
            todoPriorityRank(a.priority) - todoPriorityRank(b.priority)
        )
        .map((goal) => {
          const blocks = parseSubgoalsMd(goal.subgoalsMd)
          return { goal, blocks, progress: countSubgoalBlocksProgress(blocks) }
        }),
    [goals]
  )
  const onList = useCallback(
    (list: TodoGoalDetail[]) => setGoals(list.filter(isOpenGoal)),
    []
  )
  const onGoal = useCallback((goal: TodoGoalDetail) => {
    setGoals((list) => {
      if (!isOpenGoal(goal)) return list.filter((g) => g.id !== goal.id)
      return list.some((g) => g.id === goal.id)
        ? list.map((g) => (g.id === goal.id ? goal : g))
        : [...list, goal]
    })
  }, [])
  const { changed } = useTodoGoalSync("aux-panel", onList, onGoal)
  const save = async (goal: TodoGoalDetail, md: string) => {
    try {
      const updated = await todoUpdateGoal(goal.id, { subgoalsMd: md })
      changed(updated)
      announceTodoChanged({ source: "aux-panel", goal: updated })
    } catch (error) {
      toast.error(String(error))
    }
  }
  return (
    <div className="h-full space-y-2 overflow-y-auto p-3">
      <button
        type="button"
        className="w-full rounded-md border border-border px-2 py-1.5 text-sm text-primary hover:bg-muted"
        onClick={() => setRoute("todo")}
      >
        {t("openFull")}
      </button>
      {goals.length === 0 && (
        <p className="text-xs text-muted-foreground">{t("noGoals")}</p>
      )}
      {cards.map(({ goal, blocks, progress }) => {
        const status = t(goal.status === "active" ? "inProgress" : "notStarted")
        const priority = normalizeTodoPriority(goal.priority).toUpperCase()
        return (
          <section
            key={goal.id}
            className="rounded-md border border-border/70 bg-card p-2.5"
          >
            <div className="mb-1 flex items-center gap-1.5">
              <span role="img" aria-label={status} title={status}>
                <TodoStatusIcon status={goal.status} className="size-3.5" />
              </span>
              <button
                type="button"
                className="min-w-0 flex-1 truncate rounded-sm text-start text-sm font-medium hover:text-primary focus-visible:outline-2 focus-visible:outline-ring"
                title={goal.title}
                onClick={() => {
                  requestSelectTodoGoal(goal.id)
                  setRoute("todo")
                }}
              >
                {goal.title}
              </button>
              <span
                role="img"
                aria-label={priority}
                title={priority}
                className="text-muted-foreground"
              >
                <TodoPriorityIcon
                  priority={goal.priority}
                  className="size-3.5"
                />
              </span>
              <span className="inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground tabular-nums">
                <TodoProgressRing {...progress} />
                {progress.done}/{progress.total}
              </span>
            </div>
            {blocks.map((block, idx) =>
              block.kind === "task" ? (
                <label
                  key={idx}
                  className="flex items-start gap-2 py-1 text-xs"
                  style={{ paddingInlineStart: block.level * 12 }}
                >
                  <input
                    type="checkbox"
                    checked={block.checked}
                    onChange={(e) =>
                      void save(
                        goal,
                        serializeSubgoalsMd(
                          blocks.map((b, i) =>
                            i === idx && b.kind === "task"
                              ? { ...b, checked: e.target.checked }
                              : b
                          )
                        )
                      )
                    }
                  />
                  <span
                    className={
                      block.checked ? "line-through text-muted-foreground" : ""
                    }
                  >
                    {block.text}
                  </span>
                </label>
              ) : null
            )}
            <form
              className="mt-1.5 flex gap-1"
              onSubmit={(event) => {
                event.preventDefault()
                const text = quick[goal.id]?.trim()
                if (!text) return
                void save(
                  goal,
                  serializeSubgoalsMd([
                    ...blocks,
                    {
                      kind: "task",
                      level: 0,
                      checked: false,
                      text,
                      description: "",
                    },
                  ])
                )
                setQuick((q) => ({ ...q, [goal.id]: "" }))
              }}
            >
              <input
                aria-label={t("addSubgoal")}
                className="min-w-0 flex-1 rounded border bg-background px-2 text-xs"
                placeholder={t("addSubgoal")}
                value={quick[goal.id] ?? ""}
                onChange={(e) =>
                  setQuick((q) => ({ ...q, [goal.id]: e.target.value }))
                }
              />
              <button
                type="submit"
                className="rounded border px-2 py-0.5 text-xs hover:bg-muted"
              >
                {t("add")}
              </button>
            </form>
          </section>
        )
      })}
    </div>
  )
}
