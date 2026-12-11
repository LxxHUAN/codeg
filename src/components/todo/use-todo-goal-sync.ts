import { useCallback, useEffect, useRef } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { todoGetGoal, todoListGoals } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import { TODO_CONVERSATION_SYNC_EVENT } from "@/lib/types"
import type {
  TodoConversationSyncEventPayload,
  TodoGoalDetail,
} from "@/lib/types"
import { TODO_CHANGED_EVENT, type TodoChangedDetail } from "./todo-shared"

function newBackend() {
  return {
    generation: getActiveTransportGeneration(),
    rows: new Map<
      string,
      { goal: TodoGoalDetail; observed: number; firstObserved: number }
    >(),
    deleted: new Set<string>(),
    clock: 0,
    listTicket: 0,
    lastListStarted: 0,
  }
}

function mergeGoal(
  previous: TodoGoalDetail,
  incoming: TodoGoalDetail,
  useLegacyRev: boolean
) {
  if (
    previous.writeVersion !== undefined ||
    incoming.writeVersion !== undefined
  ) {
    const version =
      (incoming.writeVersion ?? -1) - (previous.writeVersion ?? -1)
    if (version < 0) return previous
    if (version > 0) return incoming
  } else if (useLegacyRev && (incoming.rev ?? 0) < (previous.rev ?? 0)) {
    return previous
  }
  // A successful automatic publish only updates this timestamp. An older
  // read of the same content version must not undo it.
  if (
    previous.mdLastSyncedAt &&
    (!incoming.mdLastSyncedAt ||
      Date.parse(incoming.mdLastSyncedAt) < Date.parse(previous.mdLastSyncedAt))
  ) {
    return { ...incoming, mdLastSyncedAt: previous.mdLastSyncedAt }
  }
  return incoming
}

export function useTodoGoalSync(
  source: string,
  onList: (goals: TodoGoalDetail[], backendChanged?: boolean) => void,
  onGoal: (goal: TodoGoalDetail) => void,
  refreshEvents?: () => Promise<void>,
  scheduleEventsRefresh?: (eventId?: string) => void
) {
  const t = useTranslations("Todo")
  const backend = useRef(newBackend())
  const isCurrent = (
    current: ReturnType<typeof newBackend>,
    live: typeof backend
  ) =>
    current === live.current &&
    current.generation === getActiveTransportGeneration()
  const changed = useCallback(
    (incoming: TodoGoalDetail) => {
      const current = backend.current
      if (
        current.generation !== getActiveTransportGeneration() ||
        current.deleted.has(incoming.id)
      )
        return false
      const previous = current.rows.get(incoming.id)
      const goal = previous
        ? mergeGoal(previous.goal, incoming, true)
        : incoming
      if (goal === previous?.goal) return false
      const observed = ++current.clock
      current.rows.set(goal.id, {
        goal,
        observed,
        firstObserved: previous?.firstObserved ?? observed,
      })
      onGoal(goal)
      return true
    },
    [onGoal]
  )
  const getConfirmedGoal = useCallback(
    (id: string) => backend.current.rows.get(id)?.goal,
    []
  )
  const removed = useCallback(
    (id: string) => {
      const current = backend.current
      if (current.generation !== getActiveTransportGeneration()) return
      current.deleted.add(id)
      if (current.rows.delete(id))
        onList([...current.rows.values()].map(({ goal }) => goal))
    },
    [onList]
  )

  const refreshGoals = useCallback(async () => {
    const current = backend.current
    const started = ++current.clock
    const ticket = ++current.listTicket
    try {
      const list = await todoListGoals()
      if (!isCurrent(current, backend) || current.listTicket !== ticket) return
      const next = new Map<
        string,
        { goal: TodoGoalDetail; observed: number; firstObserved: number }
      >()
      for (const goal of list) {
        if (current.deleted.has(goal.id)) continue
        const previous = current.rows.get(goal.id)
        const merged = previous
          ? mergeGoal(previous.goal, goal, previous.observed > started)
          : goal
        next.set(goal.id, {
          goal: merged,
          observed: Math.max(started, previous?.observed ?? 0),
          firstObserved: previous?.firstObserved ?? started,
        })
      }
      for (const [id, row] of current.rows) {
        if (next.has(id)) continue
        if (row.firstObserved > started) next.set(id, row)
        else current.deleted.add(id)
      }
      current.lastListStarted = started
      current.rows = next
      onList([...next.values()].map(({ goal }) => goal))
    } catch (error) {
      if (isCurrent(current, backend) && current.listTicket === ticket)
        toast.error(toErrorMessage(error))
    }
  }, [onList])

  const refresh = useCallback(async () => {
    await Promise.all([refreshGoals(), refreshEvents?.()])
  }, [refreshGoals, refreshEvents])

  useEffect(() => {
    let stopBackend: (() => void) | undefined
    const bind = () => {
      const current = backend.current
      let cancelled = false
      const timers = new Map<string, ReturnType<typeof setTimeout>>()
      const readTickets = new Map<string, number>()
      const onChanged = (event: Event) => {
        const detail = (event as CustomEvent<TodoChangedDetail>).detail
        if (detail?.source === source || detail?.source === "conversation-sync")
          return
        if (detail?.deletedGoalId) removed(detail.deletedGoalId)
        else if (detail?.goal) changed(detail.goal)
        else void refresh()
      }
      window.addEventListener(TODO_CHANGED_EVENT, onChanged)
      const subscription = subscribe<TodoConversationSyncEventPayload>(
        TODO_CONVERSATION_SYNC_EVENT,
        ({ reason, activeGoalId: id, eventId }) => {
          if (cancelled || !isCurrent(current, backend)) return
          if (
            reason === "review_updated" ||
            reason === "review_state_changed"
          ) {
            scheduleEventsRefresh?.(eventId ?? undefined)
            return
          }
          if (reason === "turn_sync_failed" || reason === "turn_sync_timeout")
            return
          if (
            (reason === "manual_goal_delete" || reason === "goal_deleted") &&
            id
          ) {
            removed(id)
            scheduleEventsRefresh?.()
            return
          }
          if (reason === "markdown_sync_failed") {
            toast.error(t("markdownSyncFailed"), { id: `todo-markdown-${id}` })
            return
          }
          if (
            (reason !== "manual_goal_change" &&
              reason !== "markdown_synced" &&
              reason !== "manual_attachment_change") ||
            !id
          ) {
            void refreshGoals()
            scheduleEventsRefresh?.(eventId ?? undefined)
            return
          }
          const ticket = ++current.clock
          readTickets.set(id, ticket)
          clearTimeout(timers.get(id))
          const live = () =>
            !cancelled &&
            isCurrent(current, backend) &&
            readTickets.get(id) === ticket
          const timer = setTimeout(async () => {
            timers.delete(id)
            if (!live()) return
            try {
              const goal = await todoGetGoal(id)
              if (
                live() &&
                (current.lastListStarted < ticket || current.rows.has(id))
              )
                changed(goal)
            } catch {
              if (live()) void refreshGoals()
            } finally {
              if (live()) readTickets.delete(id)
            }
          }, 50)
          timers.set(id, timer)
        }
      ).catch(() => undefined)
      const reconnect = onTransportReconnect(() => {
        if (isCurrent(current, backend)) void refresh()
      })
      stopBackend = () => {
        cancelled = true
        for (const timer of timers.values()) clearTimeout(timer)
        window.removeEventListener(TODO_CHANGED_EVENT, onChanged)
        void subscription.then((stop) => stop?.())
        reconnect?.()
      }
      void refresh()
    }

    bind()
    const stopChange = onActiveTransportChange(() => {
      stopBackend?.()
      backend.current = newBackend()
      onList([], true)
      bind()
    })
    return () => {
      stopChange()
      stopBackend?.()
      ++backend.current.listTicket
    }
  }, [
    changed,
    onList,
    refresh,
    refreshGoals,
    removed,
    scheduleEventsRefresh,
    source,
    t,
  ])
  return { refresh, changed, removed, getConfirmedGoal }
}
