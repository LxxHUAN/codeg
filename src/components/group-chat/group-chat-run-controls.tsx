"use client"

import {
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
  type Ref,
} from "react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  groupChatCollect,
  groupChatGetRoomRun,
  groupChatStopRound,
} from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { onTransportReady, subscribe } from "@/lib/platform"
import type { GroupChatRunSnapshot } from "@/lib/types"
import { randomUUID } from "@/lib/utils"

type RoundAction = "collect" | "stop"
type PendingActions = Partial<Record<RoundAction, boolean>>

interface RunView {
  run: GroupChatRunSnapshot | null
  pending: PendingActions
  error: string | null
}

const EMPTY_VIEW: RunView = { run: null, pending: {}, error: null }
const RUN_REFRESH_INTERVAL_MS = 4000

function isOpen(run: GroupChatRunSnapshot | null) {
  return (
    run?.state === "active" ||
    run?.state === "collecting" ||
    run?.state === "stopping"
  )
}

function sameRun(
  left: GroupChatRunSnapshot | null,
  right: GroupChatRunSnapshot | null
) {
  return left?.runId === right?.runId && left?.generation === right?.generation
}

function canControl(action: RoundAction, { run, pending }: RunView) {
  return (
    !pending.stop &&
    !pending[action] &&
    (run?.state === "active" ||
      (action === "stop" && run?.state === "collecting"))
  )
}

export function GroupChatRunControls({
  roomId,
  disabled,
  refreshRef,
}: {
  roomId: string
  disabled: boolean
  refreshRef: Ref<() => void>
}) {
  const t = useTranslations("GroupChat")
  const [view, setView] = useState(EMPTY_VIEW)
  const controller = useRef<{
    refresh: () => void
    submit: (action: RoundAction, displayed: GroupChatRunSnapshot) => void
  } | null>(null)

  useImperativeHandle(refreshRef, () => () => controller.current?.refresh(), [])

  useEffect(() => {
    let disposed = false
    let reading = false
    let needsRead = false
    let fallbackTimer: ReturnType<typeof setTimeout> | undefined
    let current = EMPTY_VIEW
    let requestIds: Partial<Record<RoundAction, string>> = {}

    function publish(next: RunView) {
      current = next
      setView(next)
    }

    function updateRun(next: GroupChatRunSnapshot | null, fromRead = false) {
      const previous = current.run
      if (next === previous) return
      const same = sameRun(previous, next)
      if (previous && next) {
        if (same) {
          const revisionChange =
            BigInt(next.stateRev) - BigInt(previous.stateRev)
          // Counts come from the task ledger. A read may see an updated count
          // before the corresponding run revision lands. A replayed command
          // receipt can still carry its original count at that same revision.
          const countChanged =
            fromRead &&
            next.state === previous.state &&
            next.remainingCount !== previous.remainingCount
          if (revisionChange < 0n || (revisionChange === 0n && !countChanged))
            return
        } else if (BigInt(next.generation) <= BigInt(previous.generation)) {
          return
        }
      }
      if (!same) requestIds = {}
      publish({ run: next, pending: same ? current.pending : {}, error: null })
    }

    function clearFallback() {
      clearTimeout(fallbackTimer)
      fallbackTimer = undefined
    }

    async function refresh() {
      if (disposed || document.hidden) return
      if (reading) {
        needsRead = true
        return
      }
      clearFallback()
      reading = true
      const previous = current.run
      try {
        const next = await groupChatGetRoomRun(roomId)
        // An older empty read cannot clear a snapshot learned during the request.
        if (!disposed && (next || current.run === previous))
          updateRun(next, true)
      } catch (cause) {
        const code = extractAppCommandError(cause)?.code
        if (
          !disposed &&
          current.run === previous &&
          (code === "room_deleting" || code === "not_found")
        ) {
          updateRun(null)
        }
      } finally {
        reading = false
        if (needsRead) {
          needsRead = false
          void refresh()
        } else if (!disposed && !document.hidden && isOpen(current.run)) {
          // Desktop and server runtimes can observe the same database without
          // sharing an event broadcaster.
          fallbackTimer = setTimeout(refresh, RUN_REFRESH_INTERVAL_MS)
        }
      }
    }

    async function submit(
      action: RoundAction,
      displayed: GroupChatRunSnapshot
    ) {
      const run = current.run
      if (
        disposed ||
        !run ||
        !sameRun(run, displayed) ||
        !canControl(action, current)
      )
        return
      // A retry after an unknown outcome is the same operation on this run.
      const requestId = (requestIds[action] ??= randomUUID())
      const request = {
        roomId,
        runId: run.runId,
        generation: run.generation,
        requestId,
      }
      publish({
        ...current,
        pending: { ...current.pending, [action]: true },
        error: null,
      })
      try {
        const command =
          action === "collect" ? groupChatCollect : groupChatStopRound
        const next = await command(request)
        if (!disposed && sameRun(current.run, run) && sameRun(next, run)) {
          updateRun(next)
        }
      } catch (cause) {
        if (
          !disposed &&
          sameRun(current.run, run) &&
          current.run?.stateRev === run.stateRev &&
          !(action === "collect" && current.pending.stop)
        ) {
          publish({ ...current, error: toErrorMessage(cause) })
        }
      } finally {
        if (!disposed && sameRun(current.run, run)) {
          publish({
            ...current,
            pending: { ...current.pending, [action]: false },
          })
          void refresh()
        }
      }
    }

    controller.current = { refresh, submit }
    const stopReady = onTransportReady(refresh)
    let unsubscribe: (() => void) | undefined
    void subscribe<{ roomId: string }>("group-chat://run-changed", (event) => {
      if (event.roomId === roomId) void refresh()
    })
      .then((stop) => {
        if (disposed) stop()
        else {
          unsubscribe = stop
          // Cover events emitted between the first read and listener attachment.
          void refresh()
        }
      })
      .catch(() => {})
    function onVisibilityChange() {
      if (document.hidden) clearFallback()
      else void refresh()
    }
    document.addEventListener("visibilitychange", onVisibilityChange)
    void refresh()
    return () => {
      disposed = true
      clearFallback()
      controller.current = null
      unsubscribe?.()
      stopReady?.()
      document.removeEventListener("visibilitychange", onVisibilityChange)
    }
  }, [roomId])

  const { run, pending, error } = view
  const state = run?.state
  const inProgress = state === "collecting" || state === "stopping"
  return (
    <>
      {run && isOpen(run) && (
        <>
          <Button
            type="button"
            variant="secondary"
            size="sm"
            disabled={disabled || !canControl("collect", view)}
            aria-busy={pending.collect || undefined}
            onClick={() => controller.current?.submit("collect", run)}
          >
            {t("convergeNow")}
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={disabled || !canControl("stop", view)}
            aria-busy={pending.stop || undefined}
            onClick={() => controller.current?.submit("stop", run)}
          >
            {t("stopRound")}
          </Button>
        </>
      )}
      {run && inProgress && (
        <span
          role="status"
          className="self-center text-xs text-muted-foreground"
        >
          {t(state === "collecting" ? "collectingRound" : "stoppingRound")} ·{" "}
          {t("roundRemaining", { count: run.remainingCount })}
        </span>
      )}
      {state === "stopped" && (
        <span
          role="status"
          className="self-center text-xs text-muted-foreground"
        >
          {t("stoppedRound")}
        </span>
      )}
      {error !== null && (
        <span role="alert" className="self-center text-xs text-destructive">
          {error || t("roundControlFailed")}
        </span>
      )}
    </>
  )
}
