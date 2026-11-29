"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { todoListGoals, todoUpdateGoal } from "@/lib/api"
import type { TodoGoalDetail } from "@/lib/types"
import { TODO_CONVERSATION_SYNC_EVENT } from "@/lib/types"
import { subscribe, onTransportReconnect } from "@/lib/platform"
import {
  countSubgoalProgress,
  parseSubgoalsMd,
  serializeSubgoalsMd,
} from "@/components/todo/todo-markdown"
import {
  announceTodoChanged,
  TODO_CHANGED_EVENT,
} from "@/components/todo/todo-shared"

export function AuxPanelTodoTab() {
  const t = useTranslations("Todo")
  const { setRoute } = useWorkbenchRoute()
  const [goals, setGoals] = useState<TodoGoalDetail[]>([])
  const [quick, setQuick] = useState<Record<string, string>>({})
  const reqGenRef = useRef(0)
  const refresh = useCallback(async () => {
    const generation = ++reqGenRef.current
    try {
      const list = await todoListGoals()
      if (generation === reqGenRef.current)
        setGoals(
          list.filter((g) => g.status === "active" || g.status === "planning")
        )
    } catch (error) {
      if (generation === reqGenRef.current) toast.error(String(error))
    }
  }, [])
  useEffect(() => {
    let cancelled = false
    const generation = ++reqGenRef.current
    void (async () => {
      try {
        const list = await todoListGoals()
        if (!cancelled && generation === reqGenRef.current)
          setGoals(
            list.filter((g) => g.status === "active" || g.status === "planning")
          )
      } catch (error) {
        if (!cancelled && generation === reqGenRef.current)
          toast.error(String(error))
      }
    })()
    window.addEventListener(TODO_CHANGED_EVENT, refresh)
    let unsubscribe: (() => void) | undefined
    void subscribe(TODO_CONVERSATION_SYNC_EVENT, () => void refresh())
      .then((stop) => {
        if (cancelled) stop()
        else unsubscribe = stop
      })
      .catch(() => {})
    const stopReconnect = onTransportReconnect(() => void refresh())
    return () => {
      cancelled = true
      window.removeEventListener(TODO_CHANGED_EVENT, refresh)
      unsubscribe?.()
      stopReconnect?.()
    }
  }, [refresh])
  const save = async (goal: TodoGoalDetail, md: string) => {
    try {
      await todoUpdateGoal(goal.id, { subgoalsMd: md })
      announceTodoChanged()
    } catch (error) {
      toast.error(String(error))
    }
  }
  return (
    <div className="h-full overflow-y-auto p-3">
      <button
        type="button"
        className="mb-3 w-full rounded border border-border p-2 text-sm text-primary hover:bg-muted"
        onClick={() => setRoute("todo")}
      >
        {t("openFull")}
      </button>
      {goals.length === 0 && (
        <p className="text-xs text-muted-foreground">{t("noGoals")}</p>
      )}
      {goals.map((goal) => {
        const blocks = parseSubgoalsMd(goal.subgoalsMd)
        const progress = countSubgoalProgress(goal.subgoalsMd)
        return (
          <section
            key={goal.id}
            className="mb-3 rounded-lg border border-border p-2"
          >
            <button
              type="button"
              className="mb-2 block w-full truncate text-left text-sm font-medium"
              onClick={() => setRoute("todo")}
            >
              {goal.title}
            </button>
            <div className="mb-2 h-1.5 rounded bg-muted">
              <div
                className="h-full rounded bg-primary"
                style={{ width: `${progress.pct}%` }}
              />
            </div>
            <p className="mb-2 text-xs text-muted-foreground">
              {progress.done}/{progress.total}
            </p>
            {blocks.map((block, idx) =>
              block.kind === "task" ? (
                <label
                  key={idx}
                  className="flex items-start gap-2 py-1 text-xs"
                  style={{ paddingLeft: block.level * 12 }}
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
            <div className="mt-2 flex gap-1">
              <input
                aria-label={t("addSubgoal")}
                className="min-w-0 flex-1 rounded border bg-background px-2 text-xs"
                placeholder={t("addSubgoal")}
                value={quick[goal.id] ?? ""}
                onChange={(e) =>
                  setQuick((q) => ({ ...q, [goal.id]: e.target.value }))
                }
                onKeyDown={(e) => {
                  if (e.key === "Enter" && quick[goal.id]?.trim()) {
                    void save(
                      goal,
                      serializeSubgoalsMd([
                        ...blocks,
                        {
                          kind: "task",
                          level: 0,
                          checked: false,
                          text: quick[goal.id].trim(),
                          description: "",
                        },
                      ])
                    )
                    setQuick((q) => ({ ...q, [goal.id]: "" }))
                  }
                }}
              />
              <button
                type="button"
                className="rounded border px-2 text-xs"
                onClick={() => {
                  if (quick[goal.id]?.trim()) {
                    void save(
                      goal,
                      serializeSubgoalsMd([
                        ...blocks,
                        {
                          kind: "task",
                          level: 0,
                          checked: false,
                          text: quick[goal.id].trim(),
                          description: "",
                        },
                      ])
                    )
                    setQuick((q) => ({ ...q, [goal.id]: "" }))
                  }
                }}
              >
                {t("add")}
              </button>
            </div>
          </section>
        )
      })}
    </div>
  )
}
