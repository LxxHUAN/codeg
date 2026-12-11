import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"
import { todoListTurnEvents, todoReviewTurnEvents } from "@/lib/api"
import { getActiveTransportGeneration } from "@/lib/transport"
import type {
  TodoConversationTurnEventItem as TurnEvent,
  TodoReviewTurnEventsRequest,
  TodoReviewTurnEventsResult,
} from "@/lib/types"
import {
  forgetLegacyReviews,
  loadReviewedTurnEvents,
  turnEventReviewSignature,
} from "./todo-shared"

const PAGE_SIZE = 50
const MAX_PAGE_SIZE = 200
const REVIEW_BATCH_SIZE = 200
const REFRESH_DELAY_MS = 150

type Cursor = Pick<TurnEvent, "createdAt" | "id">
type History = {
  events: TurnEvent[]
  pagination: { cursor?: Cursor; hasMore: boolean }
  version: number
}
type ScheduledRefresh = {
  eventId?: string
  timer?: ReturnType<typeof setTimeout>
  wake: () => void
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
  const legacyRequest = useRef<symbol | null>(null)
  const scheduledRefresh = useRef<ScheduledRefresh | null>(null)
  const reviewWrites = useRef(0)
  const context = useRef(Symbol())

  const publish = useCallback((next: History) => {
    current.current = next
    setHistory(next)
  }, [])
  const takeScheduledRefresh = useCallback(() => {
    const scheduled = scheduledRefresh.current
    scheduledRefresh.current = null
    clearTimeout(scheduled?.timer)
    return scheduled
  }, [])
  const invalidate = useCallback(() => {
    takeScheduledRefresh()
    reviewWrites.current = 0
    refreshRequest.current = null
    moreRequest.current = null
    legacyRequest.current = null
    context.current = Symbol()
  }, [takeScheduledRefresh])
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
      const scheduled = takeScheduledRefresh()
      const requestedId =
        scheduled && scheduled.eventId !== eventId ? undefined : eventId
      const start = current.current
      const head = start.events[0]
      const tail = start.pagination.cursor
      // A notification can also report an undo or rebind of an older turn.
      // Carry unresolved notifications and full reads into the next request.
      const previous = refreshRequest.current
      const pendingEvents = new Set(previous?.pendingEvents)
      if (requestedId) pendingEvents.add(requestedId)
      const request = {
        full: !requestedId || !head || !!previous?.full,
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
          scheduledRefresh.current?.wake()
        }
      }
    },
    [finishMore, publish, readMoreEvents, takeScheduledRefresh]
  )

  const scheduleRefresh = useCallback(
    (eventId?: string) => {
      const existing = scheduledRefresh.current
      if (existing) {
        if (existing.eventId !== eventId) existing.eventId = undefined
        existing.wake()
        return
      }

      const generation = getActiveTransportGeneration()
      const busy = () =>
        refreshRequest.current != null || reviewWrites.current > 0
      const batch: ScheduledRefresh = {
        eventId,
        wake: () => {
          if (batch.timer !== undefined || busy()) return
          batch.timer = setTimeout(() => {
            batch.timer = undefined
            if (scheduledRefresh.current !== batch) return
            if (generation !== getActiveTransportGeneration()) {
              scheduledRefresh.current = null
              return
            }
            if (!busy()) void refreshEvents(batch.eventId)
          }, REFRESH_DELAY_MS)
        },
      }
      scheduledRefresh.current = batch
      batch.wake()
    },
    [refreshEvents]
  )

  const loadMoreEvents = useCallback(async () => {
    if (!current.current.pagination.hasMore || moreRequest.current) return
    moreRequest.current = Symbol()
    setLoadingEvents(true)
    if (!refreshRequest.current) await readMoreEvents()
  }, [readMoreEvents])

  const reviewEvents = useCallback(
    async (items: TodoReviewTurnEventsRequest["items"]) => {
      const backend = getActiveTransportGeneration()
      const started = context.current
      const live = () =>
        context.current === started &&
        backend === getActiveTransportGeneration()
      const result: TodoReviewTurnEventsResult = { updated: [], skipped: [] }
      if (!items.length) return result
      reviewWrites.current++
      try {
        for (
          let offset = 0;
          offset < items.length;
          offset += REVIEW_BATCH_SIZE
        ) {
          if (!live()) return null
          const batch = await todoReviewTurnEvents({
            items: items.slice(offset, offset + REVIEW_BATCH_SIZE),
          })
          result.updated.push(...batch.updated)
          result.skipped.push(...batch.skipped)
        }
      } finally {
        if (context.current === started) reviewWrites.current--
        if (live())
          scheduleRefresh(items.length === 1 ? items[0].eventId : undefined)
      }
      return live() ? result : null
    },
    [scheduleRefresh]
  )

  useEffect(() => {
    if (!history.events.length || legacyRequest.current) return
    const stored = loadReviewedTurnEvents()
    if (!Object.keys(stored).length) return
    const matching = new Map<string, string>()
    const resolved = new Map<string, string>()
    const items: TodoReviewTurnEventsRequest["items"] = []
    for (const event of history.events) {
      const saved = stored[event.id]
      if (typeof saved !== "string" || !event.signature || !event.reviewState)
        continue
      if (
        saved !== turnEventReviewSignature(event) ||
        event.reviewState !== "pending"
      ) {
        resolved.set(event.id, saved)
      } else if (items.length < REVIEW_BATCH_SIZE) {
        matching.set(event.id, saved)
        items.push({
          eventId: event.id,
          signature: event.signature,
          state: "reviewed",
        })
      }
    }
    forgetLegacyReviews(resolved)
    if (!items.length) return
    const request = Symbol()
    const backend = getActiveTransportGeneration()
    legacyRequest.current = request
    const live = () =>
      legacyRequest.current === request &&
      backend === getActiveTransportGeneration()
    void todoReviewTurnEvents({ items, pendingOnly: true })
      .then(({ updated, skipped }) => {
        if (!live()) return
        const resolved = new Map<string, string>()
        for (const id of [
          ...updated,
          ...skipped.map(({ eventId }) => eventId),
        ]) {
          const saved = matching.get(id)
          if (saved !== undefined) resolved.set(id, saved)
        }
        forgetLegacyReviews(resolved)
        legacyRequest.current = null
        if (resolved.size) scheduleRefresh()
      })
      .catch(() => {
        // A failed import leaves the local entries available for the next read.
      })
      .finally(() => {
        if (live()) legacyRequest.current = null
      })
  }, [history.events, scheduleRefresh])

  return {
    events: history.events,
    hasMoreEvents: history.pagination.hasMore,
    eventsVersion: history.version,
    loadingEvents,
    refreshEvents,
    scheduleRefresh,
    loadMoreEvents,
    resetEvents,
    reviewEvents,
  }
}
