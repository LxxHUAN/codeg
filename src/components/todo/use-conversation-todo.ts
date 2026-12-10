import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  todoGetConversationContext,
  todoLinkConversationGoal,
  todoRebindConversationTurnEvent,
  todoUndoConversationTurnEvent,
  todoUnlinkConversationGoal,
  todoUpdateConversationState,
} from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import { todoUndoConflictKey, toErrorMessage } from "@/lib/app-error"
import {
  TODO_CONVERSATION_SYNC_EVENT,
  TODO_POLICY_CHANGED_EVENT,
  type TodoConversationContext,
  type TodoConversationSyncEventPayload,
} from "@/lib/types"
import { announceTodoChanged, TODO_CHANGED_EVENT } from "./todo-shared"

// The saved canvas card mounts a new hook instance after the draft binds.
const pendingDraftOptOuts = new Set<number>()
onActiveTransportChange(() => pendingDraftOptOuts.clear())

export function useConversationTodo({
  conversationId,
  enabled,
}: {
  conversationId: number | null
  enabled: boolean
}) {
  const t = useTranslations("Todo")
  const [backend, setBackend] = useState(getActiveTransportGeneration)
  const [draftTracking, setDraftTracking] = useState({
    conversationId,
    enabled: conversationId == null || !pendingDraftOptOuts.has(conversationId),
  })
  const draftTrackingEnabled =
    draftTracking.conversationId === conversationId
      ? draftTracking.enabled
      : true
  const [context, setContext] = useState<TodoConversationContext | null>(null)
  const [loadFailure, setLoadFailure] = useState<number | null>(null)
  const [mutating, setMutating] = useState(false)
  const mutatingRef = useRef(false)
  const pendingRefreshRef = useRef(false)
  const reqGenRef = useRef(0)
  const suppressSelfEventRef = useRef(false)
  useEffect(
    () =>
      onActiveTransportChange(() => {
        ++reqGenRef.current
        mutatingRef.current = false
        pendingRefreshRef.current = false
        setMutating(false)
        setContext(null)
        setDraftTracking({ conversationId: null, enabled: true })
        setLoadFailure(null)
        setBackend(getActiveTransportGeneration())
      }),
    []
  )
  const announceOwnChange = useCallback((source?: string) => {
    suppressSelfEventRef.current = true
    try {
      announceTodoChanged(source ? { source } : undefined)
    } finally {
      suppressSelfEventRef.current = false
    }
  }, [])
  const current = context?.conversationId === conversationId ? context : null
  const currentRef = useRef(current)
  useEffect(() => {
    currentRef.current = current
  }, [current])
  const loadFailed = conversationId != null && loadFailure === conversationId
  const initialLoading =
    conversationId != null && current == null && !loadFailed

  const refresh = useCallback(async () => {
    if (conversationId == null || backend !== getActiveTransportGeneration())
      return
    pendingRefreshRef.current = false
    const generation = ++reqGenRef.current
    if (currentRef.current == null) setLoadFailure(null)
    try {
      const result = await todoGetConversationContext(conversationId)
      if (generation === reqGenRef.current) {
        if (pendingDraftOptOuts.has(conversationId) && result.trackingEnabled) {
          const effective = { ...result, trackingEnabled: false }
          setContext(effective)
          setDraftTracking({ conversationId, enabled: false })
        } else {
          setContext(result)
          setDraftTracking({ conversationId, enabled: result.trackingEnabled })
        }
        setLoadFailure(null)
      }
    } catch (error) {
      if (generation === reqGenRef.current) {
        setLoadFailure(conversationId)
        toast.error(toErrorMessage(error))
      }
    }
  }, [conversationId, backend])

  useEffect(() => {
    pendingRefreshRef.current = false
  }, [conversationId])

  useEffect(() => {
    let alive = true
    if (conversationId != null)
      queueMicrotask(() => {
        if (alive) void refresh()
      })
    const requestGeneration = reqGenRef
    return () => {
      alive = false
      ++requestGeneration.current
    }
  }, [conversationId, refresh])

  useEffect(() => {
    if (conversationId == null) return
    let alive = true
    let unsubscribe: (() => void) | undefined
    let stopPolicy: (() => void) | undefined
    const handleLocalChange = () => {
      if (suppressSelfEventRef.current) return
      if (mutatingRef.current) pendingRefreshRef.current = true
      else void refresh()
    }
    window.addEventListener(TODO_CHANGED_EVENT, handleLocalChange)
    void subscribe(TODO_POLICY_CHANGED_EVENT, handleLocalChange).then(
      (stop) => {
        if (alive) stopPolicy = stop
        else stop()
      },
      () => {}
    )
    void subscribe<TodoConversationSyncEventPayload>(
      TODO_CONVERSATION_SYNC_EVENT,
      (payload) => {
        if (
          !alive ||
          backend !== getActiveTransportGeneration() ||
          payload.conversationId !== conversationId
        )
          return
        if (
          payload.reason === "turn_sync_timeout" ||
          payload.reason === "turn_sync_failed"
        ) {
          toast.warning(
            t(
              payload.reason === "turn_sync_timeout"
                ? "turnSyncTimeout"
                : "turnSyncFailed"
            ),
            {
              id: `todo-${conversationId}-${payload.reason}`,
            }
          )
          return
        }
        if (mutatingRef.current) pendingRefreshRef.current = true
        else void refresh()
        announceOwnChange("conversation-sync")
      }
    )
      .then((stop) => {
        if (alive) unsubscribe = stop
        else stop()
      })
      .catch((error) => console.warn("TODO sync subscription failed", error))
    const stopReconnect = onTransportReconnect(() => {
      if (mutatingRef.current) pendingRefreshRef.current = true
      else void refresh()
    })
    return () => {
      alive = false
      unsubscribe?.()
      stopPolicy?.()
      stopReconnect?.()
      window.removeEventListener(TODO_CHANGED_EVENT, handleLocalChange)
    }
  }, [conversationId, refresh, announceOwnChange, backend, t])

  const mutate = useCallback(
    async (action: () => Promise<TodoConversationContext | void>) => {
      if (mutatingRef.current || backend !== getActiveTransportGeneration())
        return
      mutatingRef.current = true
      setMutating(true)
      const generation = ++reqGenRef.current
      try {
        const result = await action()
        if (
          generation === reqGenRef.current &&
          backend === getActiveTransportGeneration()
        ) {
          if (result) setContext(result)
          else pendingRefreshRef.current = true
          setLoadFailure(null)
          announceOwnChange()
        }
      } catch (error) {
        if (backend === getActiveTransportGeneration()) {
          const key = todoUndoConflictKey(error)
          toast.error(key ? t(key) : toErrorMessage(error))
        }
      } finally {
        if (backend === getActiveTransportGeneration()) {
          mutatingRef.current = false
          setMutating(false)
          if (pendingRefreshRef.current) {
            pendingRefreshRef.current = false
            void refresh()
          }
        }
      }
    },
    [announceOwnChange, refresh, backend, t]
  )

  const bindDraftConversation = useCallback(
    (newConversationId: number, enabled: boolean, optOutPersisted: boolean) => {
      if (backend !== getActiveTransportGeneration()) return
      setDraftTracking({ conversationId: newConversationId, enabled })
      if (!enabled && !optOutPersisted) {
        pendingDraftOptOuts.add(newConversationId)
      } else {
        pendingDraftOptOuts.delete(newConversationId)
      }
    },
    [backend]
  )
  const finalizeDraftOptOut = useCallback(
    (newConversationId: number) => {
      if (backend !== getActiveTransportGeneration()) return
      if (pendingDraftOptOuts.delete(newConversationId)) announceTodoChanged()
    },
    [backend]
  )
  const getTrackingRequest = useCallback(
    (id: number | null) => {
      if (backend !== getActiveTransportGeneration()) return undefined
      // Only a draft opt-out can still need persistence at send time. A
      // persisted conversation follows its server policy, including after fork.
      if (id != null) return pendingDraftOptOuts.has(id) ? false : undefined
      return enabled && !draftTrackingEnabled ? false : undefined
    },
    [backend, enabled, draftTrackingEnabled]
  )
  const toggleTracking = useCallback(
    (next: boolean) => {
      if (backend !== getActiveTransportGeneration()) return
      if (conversationId == null) {
        setDraftTracking({ conversationId, enabled: next })
        return
      }
      pendingDraftOptOuts.delete(conversationId)
      void mutate(() =>
        todoUpdateConversationState({ conversationId, trackingEnabled: next })
      )
    },
    [backend, conversationId, mutate]
  )

  const setActiveGoal = (activeGoalId: string | null) => {
    if (conversationId != null)
      void mutate(() =>
        todoUpdateConversationState({ conversationId, activeGoalId })
      )
  }
  const linkGoal = (goalId: string) => {
    if (conversationId != null)
      void mutate(() =>
        todoLinkConversationGoal({ conversationId, goalId, setActive: true })
      )
  }
  const unlinkGoal = (goalId: string) => {
    if (conversationId != null)
      void mutate(() => todoUnlinkConversationGoal({ conversationId, goalId }))
  }
  const undoEvent = (eventId: string) =>
    void mutate(async () => {
      // An idempotent replay returns the saved snapshot. Refresh the live view.
      await todoUndoConversationTurnEvent({ eventId })
    })
  const rebindEvent = (eventId: string, targetGoalId: string) =>
    void mutate(() =>
      todoRebindConversationTurnEvent({ eventId, targetGoalId })
    )

  return {
    context: current,
    eligible:
      conversationId == null
        ? enabled
        : (current?.policy?.canTrack ?? current?.eligible ?? false),
    canAddMessage: current?.policy?.canAddMessage === true,
    trackingEnabled: current?.trackingEnabled ?? draftTrackingEnabled,
    loading: initialLoading,
    loadFailed,
    mutating,
    toggleTracking,
    bindDraftConversation,
    finalizeDraftOptOut,
    getTrackingRequest,
    setActiveGoal,
    linkGoal,
    unlinkGoal,
    undoEvent,
    rebindEvent,
    refresh,
  }
}
