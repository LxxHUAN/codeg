import { useCallback, useEffect, useRef } from "react"
import { toast } from "sonner"
import { todoGetGoal, todoListGoals } from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { TODO_CONVERSATION_SYNC_EVENT } from "@/lib/types"
import type {
  TodoConversationSyncEventPayload,
  TodoGoalDetail,
} from "@/lib/types"
import { TODO_CHANGED_EVENT, type TodoChangedDetail } from "./todo-shared"

export function useTodoGoalSync(
  source: string,
  onList: (goals: TodoGoalDetail[]) => void,
  onGoal: (goal: TodoGoalDetail) => void,
  refreshEvents?: () => Promise<void>
) {
  // Only changes made after a list read started supersede rows in that read.
  const listChanges = useRef<Map<string, TodoGoalDetail> | null>(null)
  const generation = useRef(0)
  const revs = useRef(new Map<string, number>())
  const readGen = useRef(new Map<string, number>())
  const changed = useCallback(
    (goal: TodoGoalDetail) => {
      if ((revs.current.get(goal.id) ?? 0) > (goal.rev ?? 0)) return
      if (goal.rev !== undefined) revs.current.set(goal.id, goal.rev)
      listChanges.current?.set(goal.id, goal)
      onGoal(goal)
    },
    [onGoal]
  )

  const refreshGoals = useCallback(async () => {
    const changes = new Map<string, TodoGoalDetail>()
    listChanges.current = changes
    revs.current.clear()
    readGen.current.clear()
    try {
      const list = await todoListGoals()
      if (listChanges.current !== changes) return
      const merged = list.map((goal) => {
        const latest = changes.get(goal.id)
        changes.delete(goal.id)
        return latest ?? goal
      })
      onList(merged.concat([...changes.values()]))
    } catch (error) {
      if (listChanges.current === changes) toast.error(String(error))
    } finally {
      if (listChanges.current === changes) listChanges.current = null
    }
  }, [onList])

  const refresh = useCallback(async () => {
    await Promise.all([refreshGoals(), refreshEvents?.()])
  }, [refreshGoals, refreshEvents])

  useEffect(() => {
    let cancelled = false
    const timers = new Map<string, ReturnType<typeof setTimeout>>()
    void refresh()
    const onChanged = (event: Event) => {
      const detail = (event as CustomEvent<TodoChangedDetail>).detail
      if (detail?.source === source || detail?.source === "conversation-sync")
        return
      if (detail?.goal) changed(detail.goal)
      else void refresh()
    }
    window.addEventListener(TODO_CHANGED_EVENT, onChanged)
    const stop = subscribe<TodoConversationSyncEventPayload>(
      TODO_CONVERSATION_SYNC_EVENT,
      ({ reason, activeGoalId: id }) => {
        if (cancelled) return
        if (reason !== "manual_goal_change" || !id) {
          void refresh()
          return
        }
        const ticket = ++generation.current
        readGen.current.set(id, ticket)
        clearTimeout(timers.get(id))
        const timer = setTimeout(async () => {
          timers.delete(id)
          if (cancelled || readGen.current.get(id) !== ticket) return
          try {
            const goal = await todoGetGoal(id)
            if (!cancelled && readGen.current.get(id) === ticket) changed(goal)
          } catch {
            if (!cancelled && readGen.current.get(id) === ticket)
              void refreshGoals()
          }
        }, 50)
        timers.set(id, timer)
      }
    ).catch(() => undefined)
    const reconnect = onTransportReconnect(() => void refresh())
    return () => {
      cancelled = true
      for (const timer of timers.values()) clearTimeout(timer)
      timers.clear()
      listChanges.current = null
      revs.current.clear()
      readGen.current.clear()
      window.removeEventListener(TODO_CHANGED_EVENT, onChanged)
      void stop.then((unsubscribe) => unsubscribe?.())
      reconnect?.()
    }
  }, [source, changed, refresh, refreshGoals])
  return { refresh, changed }
}
