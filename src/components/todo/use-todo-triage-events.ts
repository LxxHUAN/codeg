import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"
import { todoListTurnEvents } from "@/lib/api"
import { getActiveTransportGeneration } from "@/lib/transport"
import type { TodoConversationTurnEventItem as TurnEvent } from "@/lib/types"

const PAGE_SIZE = 50
const MAX_PAGE_SIZE = 200

type Cursor = Pick<TurnEvent, "createdAt" | "id">
type History = {
  events: TurnEvent[]
  pagination: { cursor?: Cursor; hasMore: boolean }
  version: number
}

const EMPTY_HISTORY: History = {
  events: [],
  pagination: { hasMore: false },
  version: 0,
}

function newestFirst(a: Cursor, b: Cursor) {
  // UTC timestamps end in Z. Remove it to sort whole and fractional seconds
  // together without rounding the sub-millisecond precision of the cursor.
  const left = a.createdAt.slice(0, -1)
  const right = b.createdAt.slice(0, -1)
  if (left !== right) return left > right ? -1 : 1
  if (a.id === b.id) return 0
  return a.id > b.id ? -1 : 1
}

function readPage(limit: number, cursor?: Cursor) {
  return todoListTurnEvents({
    limit,
    ...(cursor && { beforeCreatedAt: cursor.createdAt, beforeId: cursor.id }),
  })
}

export function useTodoTriageEvents() {
  const [history, setHistory] = useState(EMPTY_HISTORY)
  const [loadingEvents, setLoadingEvents] = useState(false)
  const current = useRef(EMPTY_HISTORY)
  const refreshRequest = useRef<{
    full: boolean
    pendingEvents: Set<string>
  } | null>(null)
  const moreRequest = useRef<symbol | null>(null)

  const publish = useCallback((next: History) => {
    current.current = next
    setHistory(next)
  }, [])
  const invalidate = useCallback(() => {
    refreshRequest.current = null
    moreRequest.current = null
  }, [])
  useEffect(() => invalidate, [invalidate])

  const resetEvents = useCallback(() => {
    invalidate()
    publish(EMPTY_HISTORY)
    setLoadingEvents(false)
  }, [invalidate, publish])

  const finishMore = useCallback(() => {
    moreRequest.current = null
    setLoadingEvents(false)
  }, [])

  const readMoreEvents = useCallback(async () => {
    const request = moreRequest.current
    const { cursor, hasMore } = current.current.pagination
    if (!cursor || !hasMore) {
      finishMore()
      return
    }
    const backend = getActiveTransportGeneration()
    const live = () =>
      moreRequest.current === request &&
      backend === getActiveTransportGeneration()
    try {
      const page = await readPage(PAGE_SIZE, cursor)
      if (!live()) return
      const latest = current.current
      publish({
        ...latest,
        events: [...latest.events, ...page],
        pagination: {
          cursor: page[page.length - 1] ?? cursor,
          hasMore: page.length === PAGE_SIZE,
        },
      })
    } catch (error) {
      if (live()) toast.error(String(error))
    } finally {
      if (live()) finishMore()
    }
  }, [finishMore, publish])

  const refreshEvents = useCallback(
    async (eventId?: string) => {
      const start = current.current
      const head = start.events[0]
      const tail = start.pagination.cursor
      // A notification can also report an undo or rebind of an older turn.
      // Carry unresolved notifications and full reads into the next request.
      const previous = refreshRequest.current
      const pendingEvents = new Set(previous?.pendingEvents)
      if (eventId) pendingEvents.add(eventId)
      const request = {
        full: !eventId || !head || !!previous?.full,
        pendingEvents,
      }
      refreshRequest.current = request
      // Keep the click queued but invalidate any in-flight page immediately.
      // A refresh only covers the loaded window, so the old page may contain
      // pre-refresh versions of turns outside that window.
      if (moreRequest.current) moreRequest.current = Symbol()
      const backend = getActiveTransportGeneration()
      const live = () =>
        refreshRequest.current === request &&
        backend === getActiveTransportGeneration()

      const fetched: TurnEvent[] = []
      let cursor: Cursor | undefined
      let last: TurnEvent | undefined
      let exhausted: boolean
      try {
        while (true) {
          const limit = request.full
            ? Math.min(
                MAX_PAGE_SIZE,
                Math.max(PAGE_SIZE, start.events.length - fetched.length)
              )
            : PAGE_SIZE
          const page = await readPage(limit, cursor)
          if (!live()) return
          last = page[page.length - 1]
          exhausted = page.length < limit
          if (cursor && last && newestFirst(last, cursor) <= 0)
            throw new Error("TODO turn event cursor did not advance")
          fetched.push(...page)

          if (!request.full) {
            for (const event of page) pendingEvents.delete(event.id)
            if (exhausted || (last && newestFirst(last, head) >= 0)) {
              if (!pendingEvents.size) break
              request.full = true
            }
          }
          if (
            request.full &&
            (!tail || exhausted || (last && newestFirst(last, tail) >= 0))
          )
            break
          cursor = last
        }

        const inWindow = fetched.filter(
          (event) => !tail || newestFirst(event, tail) <= 0
        )
        if (!request.full) {
          const merged = new Map(start.events.map((event) => [event.id, event]))
          for (const event of inWindow) merged.set(event.id, event)
          publish({
            ...start,
            events: [...merged.values()].sort(newestFirst),
            version: start.version + 1,
          })
          return
        }

        const foundOlder = !!tail && !!last && newestFirst(last, tail) > 0
        publish({
          events: inWindow,
          pagination: {
            cursor: tail ?? last,
            hasMore:
              foundOlder || (!exhausted && (!tail || start.pagination.hasMore)),
          },
          version: start.version + 1,
        })
      } catch (error) {
        if (live()) {
          toast.error(String(error))
          if (moreRequest.current) finishMore()
        }
      } finally {
        if (live()) {
          refreshRequest.current = null
          if (moreRequest.current) void readMoreEvents()
        }
      }
    },
    [finishMore, publish, readMoreEvents]
  )

  const loadMoreEvents = useCallback(async () => {
    if (!current.current.pagination.hasMore || moreRequest.current) return
    moreRequest.current = Symbol()
    setLoadingEvents(true)
    if (!refreshRequest.current) await readMoreEvents()
  }, [readMoreEvents])

  return {
    events: history.events,
    hasMoreEvents: history.pagination.hasMore,
    eventsVersion: history.version,
    loadingEvents,
    refreshEvents,
    loadMoreEvents,
    resetEvents,
  }
}
