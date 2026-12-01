"use client"

import { useCallback, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { todoGetGoal, todoUpdateGoal } from "@/lib/api"
import { isTodoVersionConflict, toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import type { TodoGoalDetail } from "@/lib/types"
import { useTodoGoalSync } from "@/components/todo/use-todo-goal-sync"
import {
  TodoPriorityIcon,
  TodoProgressRing,
  TodoStatusIcon,
} from "@/components/todo/todo-icons"
import {
  computeSubgoalBlockKeys,
  countSubgoalBlocksProgress,
  parseSubgoalsMd,
  serializeSubgoalsMd,
  type SubgoalBlock,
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

type ChecklistIntent =
  | { kind: "append"; text: string }
  | {
      kind: "toggle"
      text: string
      checked: boolean
      index: number
      fingerprint: string
      scope: string
      observedMarkdown: string
      unique: boolean
    }

function taskFingerprint(block: SubgoalBlock) {
  return block.kind === "task"
    ? JSON.stringify([block.level, block.text, block.description])
    : null
}

function applyIntent(
  blocks: SubgoalBlock[],
  intent: ChecklistIntent,
  replay = false
): SubgoalBlock[] | null {
  if (intent.kind === "append") {
    return [
      ...blocks,
      {
        kind: "task",
        level: 0,
        checked: false,
        text: intent.text,
        description: "",
      },
    ]
  }
  const matches = blocks.flatMap((block, index) =>
    taskFingerprint(block) === intent.fingerprint ? [index] : []
  )
  const index =
    !replay && serializeSubgoalsMd(blocks) === intent.observedMarkdown
      ? intent.index
      : intent.unique &&
          matches.length === 1 &&
          subgoalScope(computeSubgoalBlockKeys(blocks)[matches[0]]) ===
            intent.scope
        ? matches[0]
        : -1
  const target = blocks[index]
  if (target?.kind !== "task") return null
  if (target.checked === intent.checked) return blocks
  return blocks.map((block, i) =>
    i === index ? { ...target, checked: intent.checked } : block
  )
}

function subgoalScope(key: string) {
  return key.replace(/:\d+$/, "")
}

export function AuxPanelTodoTab() {
  const t = useTranslations("Todo")
  const backend = getActiveTransportGeneration()
  const { setRoute } = useWorkbenchRoute()
  const [goals, setGoals] = useState<TodoGoalDetail[]>([])
  const [quick, setQuick] = useState<Record<string, string>>({})
  const [pending, setPending] = useState<Record<string, ChecklistIntent[]>>({})
  const [unresolved, setUnresolved] = useState<
    Record<string, ChecklistIntent[]>
  >({})
  const queues = useRef(new Map<string, Promise<void>>())
  const cards = useMemo(
    () =>
      [...goals]
        .sort(
          (a, b) =>
            Number(b.pinned) - Number(a.pinned) ||
            todoPriorityRank(a.priority) - todoPriorityRank(b.priority)
        )
        .map((goal) => {
          const blocks = (pending[goal.id] ?? []).reduce(
            (blocks, intent) => applyIntent(blocks, intent) ?? blocks,
            parseSubgoalsMd(goal.subgoalsMd)
          )
          return { goal, blocks, progress: countSubgoalBlocksProgress(blocks) }
        }),
    [goals, pending]
  )
  const onList = useCallback(
    (list: TodoGoalDetail[], backendChanged?: boolean) => {
      if (backendChanged) {
        queues.current.clear()
        setPending({})
        setUnresolved({})
        setQuick({})
      }
      setGoals(list.filter(isOpenGoal))
    },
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
  const { changed, getConfirmedGoal } = useTodoGoalSync(
    "aux-panel",
    onList,
    onGoal
  )
  const enqueue = (id: string, intent: ChecklistIntent) => {
    const live = () => backend === getActiveTransportGeneration()
    if (!live()) return
    setPending((current) => ({
      ...current,
      [id]: [...(current[id] ?? []), intent],
    }))
    const save = async (replay: boolean) => {
      if (!live()) return
      const confirmed = getConfirmedGoal(id)
      const blocks = parseSubgoalsMd(confirmed?.subgoalsMd ?? "")
      const next = applyIntent(blocks, intent, replay)
      if (!confirmed || !next) throw new Error(t("goalWriteConflict"))
      if (next === blocks) return
      const updated = await todoUpdateGoal(id, {
        subgoalsMd: serializeSubgoalsMd(next),
        ...(confirmed.writeVersion !== undefined && {
          expectedVersion: confirmed.writeVersion,
        }),
      })
      if (live() && changed(updated)) {
        announceTodoChanged({ source: "aux-panel", goal: updated })
      }
    }
    const run = async () => {
      try {
        try {
          await save(false)
        } catch (error) {
          if (
            !live() ||
            !isTodoVersionConflict(error) ||
            (intent.kind === "toggle" && !intent.unique)
          )
            throw error
          const fresh = await todoGetGoal(id)
          if (!live()) return
          changed(fresh)
          await save(true)
        }
        if (live())
          setUnresolved((current) => {
            const drafts = current[id] ?? []
            const resolved = drafts.findIndex((draft) => {
              if (draft.kind === "append")
                return intent.kind === "append" && draft.text === intent.text
              return (
                intent.kind === "toggle" &&
                draft.fingerprint === intent.fingerprint &&
                draft.scope === intent.scope &&
                ((draft.unique && intent.unique) ||
                  (draft.index === intent.index &&
                    draft.observedMarkdown === intent.observedMarkdown))
              )
            })
            return resolved < 0
              ? current
              : {
                  ...current,
                  [id]: drafts.filter((_, index) => index !== resolved),
                }
          })
      } catch (error) {
        if (!live()) return
        setUnresolved((current) => ({
          ...current,
          [id]: [...(current[id] ?? []), intent],
        }))
        if (intent.kind === "append")
          setQuick((current) => ({
            ...current,
            [id]: current[id] || intent.text,
          }))
        toast.error(
          isTodoVersionConflict(error)
            ? t("goalWriteConflict")
            : toErrorMessage(error)
        )
      } finally {
        if (live())
          setPending((current) => ({
            ...current,
            [id]: (current[id] ?? []).filter((item) => item !== intent),
          }))
      }
    }
    const queued = (queues.current.get(id) ?? Promise.resolve()).then(run)
    queues.current.set(id, queued)
    void queued.then(() => {
      if (queues.current.get(id) === queued) queues.current.delete(id)
    })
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
                    onChange={(e) => {
                      const fingerprint = taskFingerprint(block)!
                      enqueue(goal.id, {
                        kind: "toggle",
                        text: block.text,
                        checked: e.target.checked,
                        index: idx,
                        fingerprint,
                        scope: subgoalScope(
                          computeSubgoalBlockKeys(blocks)[idx]
                        ),
                        observedMarkdown: serializeSubgoalsMd(blocks),
                        unique:
                          blocks.filter(
                            (row) => taskFingerprint(row) === fingerprint
                          ).length === 1,
                      })
                    }}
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
                enqueue(goal.id, { kind: "append", text })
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
            {!!unresolved[goal.id]?.length && (
              <p
                role="status"
                className="mt-1 break-words text-xs text-destructive"
              >
                {t("unsavedChecklist")}{" "}
                {unresolved[goal.id]
                  .map((intent) =>
                    intent.kind === "append"
                      ? intent.text
                      : `${intent.checked ? "☑" : "☐"} ${intent.text}`
                  )
                  .join(", ")}
              </p>
            )}
          </section>
        )
      })}
    </div>
  )
}
