"use client"

import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react"
import { groupChatGetDeliveryReceipts, groupChatListMessages } from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { onTransportReady, subscribe } from "@/lib/platform"
import type {
  GroupChatDeliveryReceipt,
  GroupChatMessage,
  GroupChatMessagePage,
} from "@/lib/types"

const REFRESH_INTERVAL_MS = 2_000
const ROOM_LIST_RETRY_DELAY_MS = 500
const MAX_ROOM_LIST_RETRIES = 2

type TimelineView = {
  cacheEpoch: number
  items: readonly GroupChatMessage[]
  snapshot: GroupChatMessagePage | null
  mentionReceipts: ReadonlyMap<string, GroupChatDeliveryReceipt>
  error: string | null
  unavailable: boolean
}

const EMPTY_VIEW: TimelineView = {
  cacheEpoch: 0,
  items: [],
  snapshot: null,
  mentionReceipts: new Map(),
  error: null,
  unavailable: false,
}

export function useGroupChatTimeline(
  roomId: string,
  bindingRev: string,
  refreshRoomList: (bindingRev?: string) => void
) {
  const [view, setView] = useState(EMPTY_VIEW)
  const refreshRef = useRef<(() => void) | null>(null)
  const sharedDirectoryRef = useRef(false)
  const refresh = useCallback(() => refreshRef.current?.(), [])
  const refreshRooms = useEffectEvent(refreshRoomList)

  // Each room binding owns its cursor and the in-flight reads that use it.
  useEffect(() => {
    let disposed = false
    let reading = false
    let readAgain = false
    let awaitingRoomList = false
    let roomListRetries = 0
    let timer: ReturnType<typeof setTimeout> | undefined
    let current = EMPTY_VIEW
    const seenIds = new Set<string>()
    const retiredRuns = new Set<string>()
    const unsubscribers: (() => void)[] = []

    function clearTimer() {
      clearTimeout(timer)
      timer = undefined
    }

    function invalidate() {
      current = { ...EMPTY_VIEW, cacheEpoch: current.cacheEpoch + 1 }
      seenIds.clear()
      retiredRuns.clear()
    }

    async function read() {
      if (disposed || document.hidden) return
      if (reading) {
        readAgain = true
        return
      }
      clearTimer()
      reading = true
      try {
        let hasMore: boolean
        do {
          const previous = current.snapshot
          const next = await groupChatListMessages({
            roomId,
            ...(previous && {
              afterSeq: previous.nextAfterSeq,
              knownStateRev: previous.stateRev,
            }),
          })
          if (disposed) return
          sharedDirectoryRef.current = next.sharedDirectory === true
          const bindingChanged = next.bindingRev !== bindingRev
          if (next.resetRequired || bindingChanged) {
            if (!awaitingRoomList) invalidate()
            awaitingRoomList = true
            setView(current)
            refreshRooms(next.bindingRev)
            if (bindingChanged || !previous) return
            hasMore = true
            continue
          }
          if (previous && BigInt(next.stateRev) < BigInt(previous.stateRev))
            return
          awaitingRoomList = false
          roomListRetries = 0
          const incoming = next.items.filter((message) => {
            if (
              message.roomId !== roomId ||
              message.visibility !== "public" ||
              seenIds.has(message.messageId)
            )
              return false
            seenIds.add(message.messageId)
            return true
          })
          let changes: Map<string, GroupChatDeliveryReceipt> | undefined
          const oldRun = previous?.controlState
          if (
            oldRun &&
            oldRun.runId !== next.controlState?.runId &&
            oldRun.deliveries?.some(
              (receipt) =>
                receipt.mentionSourceMessageId &&
                [
                  "queued",
                  "reserved",
                  "sending",
                  "running",
                  "delivery_unknown",
                ].includes(receipt.status)
            )
          )
            retiredRuns.add(oldRun.runId)
          const updates = [...(next.controlState?.deliveries ?? [])]
          // A different runtime can close a run and open its successor between
          // two reads. Reconcile that run once so its old source bubbles settle.
          for (const runId of retiredRuns) {
            if (document.hidden) break
            try {
              updates.push(
                ...(await groupChatGetDeliveryReceipts(roomId, runId))
              )
              retiredRuns.delete(runId)
            } catch {
              // Retry on the next existing refresh.
            }
            if (disposed) return
          }
          for (const receipt of updates) {
            if (!receipt.mentionSourceMessageId) continue
            const prior = current.mentionReceipts.get(receipt.receiptId)
            if (
              prior?.status === receipt.status &&
              prior.reasonCode === receipt.reasonCode
            )
              continue
            changes ??= new Map(current.mentionReceipts)
            changes.set(receipt.receiptId, receipt)
          }
          current = {
            cacheEpoch: current.cacheEpoch,
            items: incoming.length
              ? [...current.items, ...incoming]
              : current.items,
            snapshot: next,
            mentionReceipts: changes ?? current.mentionReceipts,
            error: null,
            unavailable: false,
          }
          setView(current)
          hasMore =
            next.hasMore &&
            BigInt(next.nextAfterSeq) > BigInt(previous?.nextAfterSeq ?? "0")
        } while (hasMore && !document.hidden)
      } catch (cause) {
        if (!disposed) {
          // A revoked/deleted room must stop rendering previously loaded data.
          const code = extractAppCommandError(cause)?.code
          if (code === "not_found" || code === "permission_denied") {
            if (!current.unavailable) {
              invalidate()
              refreshRooms()
            }
            current = { ...current, unavailable: true }
          }
          current = { ...current, error: toErrorMessage(cause) }
          setView(current)
        }
      } finally {
        reading = false
        if (readAgain) {
          readAgain = false
          void read()
        } else if (!disposed && !document.hidden) {
          if (sharedDirectoryRef.current && !current.unavailable) {
            timer = setTimeout(read, REFRESH_INTERVAL_MS)
          } else if (
            awaitingRoomList &&
            roomListRetries < MAX_ROOM_LIST_RETRIES
          ) {
            timer = setTimeout(() => {
              roomListRetries += 1
              void read()
            }, ROOM_LIST_RETRY_DELAY_MS)
          }
        }
      }
    }

    const handleChange = (event: { roomId: string }) => {
      if (event.roomId === roomId) void read()
    }
    const ready = onTransportReady(read)
    const listening = [
      subscribe("group-chat://timeline", handleChange),
      subscribe("group-chat://run-changed", handleChange),
      subscribe("group-chat://peer", read),
    ].map((pending) =>
      pending.then((unsubscribe) => {
        if (disposed) unsubscribe()
        else unsubscribers.push(unsubscribe)
      })
    )
    // Cover the interval from the first read to listener attachment.
    void Promise.allSettled(listening).then(() => {
      if (!disposed) void read()
    })
    function visibilityChanged() {
      if (document.hidden) clearTimer()
      else void read()
    }
    document.addEventListener("visibilitychange", visibilityChanged)
    window.addEventListener("focus", visibilityChanged)
    refreshRef.current = read
    void read()
    return () => {
      disposed = true
      clearTimer()
      refreshRef.current = null
      ready?.()
      for (const unsubscribe of unsubscribers) unsubscribe()
      document.removeEventListener("visibilitychange", visibilityChanged)
      window.removeEventListener("focus", visibilityChanged)
    }
  }, [bindingRev, roomId])

  const visible =
    view.snapshot && view.snapshot.bindingRev !== bindingRev
      ? { ...EMPTY_VIEW, cacheEpoch: view.cacheEpoch }
      : view
  return { ...visible, refresh }
}
