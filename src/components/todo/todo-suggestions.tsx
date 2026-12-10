"use client"

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { todoListSuggestions, todoResolveSuggestion } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import {
  TODO_SUGGESTION_CHANGED_EVENT,
  type TodoSuggestion,
  type TodoSuggestionChangedPayload,
  type TodoSuggestionQuery,
} from "@/lib/types"
import { announceTodoChanged } from "./todo-shared"

const EMPTY: readonly TodoSuggestion[] = []
const STATUS = {
  pending: "suggestionPending",
  adopted: "suggestionAdopted",
  dismissed: "suggestionDismissed",
} as const

export function useTodoSuggestions(
  enabled: boolean,
  { roomId, goalId }: TodoSuggestionQuery = {},
  lastPublicSeq?: string
) {
  const backend = useSyncExternalStore(
    onActiveTransportChange,
    getActiveTransportGeneration,
    getActiveTransportGeneration
  )
  const key = JSON.stringify([backend, roomId, goalId])
  const [result, setResult] = useState<{
    key: string
    items: TodoSuggestion[]
  } | null>(null)
  const refresh = useRef<(() => Promise<void>) | null>(null)
  const lastPublication = useRef({ key, lastPublicSeq })

  useEffect(() => {
    if (!enabled) return
    let disposed = false
    let revision = 0
    let unsubscribe: (() => void) | undefined
    const read = async () => {
      const current = ++revision
      try {
        const items = await todoListSuggestions({ roomId, goalId })
        if (!disposed && current === revision) setResult({ key, items })
      } catch {
        // The suggestion list is additive to the transcript.
      }
    }
    refresh.current = read
    void read()
    const reconnect = onTransportReconnect(read)
    void subscribe<TodoSuggestionChangedPayload>(
      TODO_SUGGESTION_CHANGED_EVENT,
      (event) => {
        if (
          !disposed &&
          (roomId == null || roomId === event.roomId) &&
          (goalId == null || event.goalId == null || goalId === event.goalId)
        )
          void read()
      }
    ).then(
      (stop) => {
        if (disposed) stop()
        else {
          unsubscribe = stop
          void read()
        }
      },
      () => {}
    )
    return () => {
      disposed = true
      refresh.current = null
      reconnect?.()
      unsubscribe?.()
    }
  }, [enabled, key, roomId, goalId])
  useEffect(() => {
    const previous = lastPublication.current
    lastPublication.current = { key, lastPublicSeq }
    if (
      previous.key === key &&
      previous.lastPublicSeq !== lastPublicSeq &&
      lastPublicSeq != null
    )
      void refresh.current?.()
  }, [key, lastPublicSeq])

  const onResolved = useCallback(
    (suggestion: TodoSuggestion) => {
      if (backend !== getActiveTransportGeneration()) return
      setResult((result) =>
        result?.key === key
          ? {
              key,
              items: result.items.map((item) =>
                item.id === suggestion.id ? suggestion : item
              ),
            }
          : result
      )
    },
    [backend, key]
  )
  return {
    items: enabled && result?.key === key ? result.items : EMPTY,
    onResolved,
  }
}

export function TodoSuggestionCard({
  suggestion,
  onResolved,
}: {
  suggestion: TodoSuggestion
  onResolved: (suggestion: TodoSuggestion) => void
}) {
  const t = useTranslations("Todo")
  const [busy, setBusy] = useState(false)
  const settling = useRef(false)
  const resolve = async (adopt: boolean) => {
    if (settling.current) return
    settling.current = true
    setBusy(true)
    const backend = getActiveTransportGeneration()
    try {
      const resolved = await todoResolveSuggestion(suggestion.id, adopt)
      if (backend !== getActiveTransportGeneration()) return
      onResolved(resolved)
      if (resolved.status === "adopted") announceTodoChanged()
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    } finally {
      settling.current = false
      setBusy(false)
    }
  }

  return (
    <div className="space-y-1 rounded-md border bg-muted/30 px-2 py-1.5 text-xs">
      <div className="flex flex-wrap items-center gap-1">
        <Badge variant="outline">{t(STATUS[suggestion.status])}</Badge>
        {suggestion.status === "pending" && (
          <div className="ms-auto flex gap-1">
            <Button
              size="xs"
              disabled={busy}
              onClick={() => void resolve(true)}
            >
              {t("suggestionAdopt")}
            </Button>
            <Button
              size="xs"
              variant="ghost"
              disabled={busy}
              onClick={() => void resolve(false)}
            >
              {t("suggestionDismiss")}
            </Button>
          </div>
        )}
      </div>
      <p className="whitespace-pre-wrap break-words">{suggestion.summary}</p>
    </div>
  )
}

export function TodoSuggestionList({
  goalId,
  className,
}: {
  goalId?: string
  className?: string
}) {
  const t = useTranslations("Todo")
  const { items, onResolved } = useTodoSuggestions(true, { goalId })
  if (items.length === 0) return null
  return (
    <section className={`space-y-2 ${className ?? ""}`}>
      <h3 className="text-sm font-semibold">{t("suggestions")}</h3>
      {items.map((suggestion) => (
        <TodoSuggestionCard
          key={suggestion.id}
          suggestion={suggestion}
          onResolved={onResolved}
        />
      ))}
    </section>
  )
}
