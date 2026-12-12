"use client"

import { useLayoutEffect, useRef, useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  groupChatCollect,
  groupChatPublishBlind,
  groupChatStopRound,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { GroupChatControlState } from "@/lib/types"
import { randomUUID } from "@/lib/utils"

type ControlAction = "collect" | "stop" | "publish"
const commands = {
  collect: groupChatCollect,
  stop: groupChatStopRound,
  publish: groupChatPublishBlind,
}

export function isGroupChatRunOpen(run: GroupChatControlState | null) {
  return (
    run?.state === "active" ||
    run?.state === "collecting" ||
    run?.state === "stopping"
  )
}

export function GroupChatRunControls({
  roomId,
  disabled,
  run,
  refresh,
}: {
  roomId: string
  disabled: boolean
  run: GroupChatControlState | null
  refresh: () => void
}) {
  const t = useTranslations("GroupChat")
  const format = useFormatter()
  const ids = useRef<Partial<Record<ControlAction, string>>>({})
  const inFlight = useRef(new Set<ControlAction>())
  const displayed = useRef(run)
  const [pending, setPending] = useState<ReadonlySet<ControlAction>>(new Set())
  const [error, setError] = useState<{ stateRev: string; message: string }>()
  useLayoutEffect(() => {
    displayed.current = run
  }, [run])

  async function submit(action: ControlAction) {
    if (
      !run ||
      displayed.current?.stateRev !== run.stateRev ||
      disabled ||
      inFlight.current.has(action) ||
      inFlight.current.has("stop")
    )
      return
    inFlight.current.add(action)
    setPending(new Set(inFlight.current))
    setError(undefined)
    try {
      await commands[action]({
        roomId,
        runId: run.runId,
        generation: run.generation,
        requestId: (ids.current[action] ??= randomUUID()),
      })
    } catch (cause) {
      if (
        displayed.current?.stateRev === run.stateRev &&
        !(action === "collect" && inFlight.current.has("stop"))
      ) {
        setError({
          stateRev: run.stateRev,
          message: toErrorMessage(cause) || t("roundControlFailed"),
        })
      }
    } finally {
      inFlight.current.delete(action)
      refresh()
      setPending(new Set(inFlight.current))
    }
  }

  const blind = run?.blindState === "private"
  const hasProgress = run?.state === "collecting" || run?.state === "stopping"
  return (
    <>
      {isGroupChatRunOpen(run) && (
        <>
          {!blind && (
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={
                disabled ||
                run?.state !== "active" ||
                pending.has("collect") ||
                pending.has("stop")
              }
              aria-busy={pending.has("collect") || undefined}
              onClick={() => void submit("collect")}
            >
              {t("convergeNow")}
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={
              disabled || run?.state === "stopping" || pending.has("stop")
            }
            aria-busy={pending.has("stop") || undefined}
            onClick={() => void submit("stop")}
          >
            {t("stopRound")}
          </Button>
        </>
      )}
      {blind && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md border px-2 py-1 text-xs">
          <div>
            <p role="status">
              {t("blindProgress", {
                count: run.blindCompleted,
                total: run.blindTotal,
              })}
            </p>
            <progress
              aria-label={t("blindMode")}
              max={Math.max(1, run.blindTotal)}
              value={run.blindCompleted}
              className="h-1.5 w-full"
            />
            {run.blindDeadlineAt && (
              <time
                dateTime={run.blindDeadlineAt}
                className="block text-muted-foreground"
              >
                {t("blindPublishTime", {
                  time: format.dateTime(new Date(run.blindDeadlineAt), {
                    hour: "numeric",
                    minute: "2-digit",
                    second: "2-digit",
                  }),
                })}
              </time>
            )}
          </div>
          <Button
            type="button"
            size="xs"
            disabled={disabled || pending.has("publish") || pending.has("stop")}
            aria-busy={pending.has("publish") || undefined}
            onClick={() => void submit("publish")}
          >
            {t("publishBlind")}
          </Button>
        </div>
      )}
      {!blind && hasProgress && (
        <span
          role="status"
          className="self-center text-xs text-muted-foreground"
        >
          {t(run.state === "collecting" ? "collectingRound" : "stoppingRound")}{" "}
          · {t("roundRemaining", { count: run.remainingCount })}
        </span>
      )}
      {run?.state === "stopped" && (
        <span
          role="status"
          className="self-center text-xs text-muted-foreground"
        >
          {t("stoppedRound")}
        </span>
      )}
      {error && error.stateRev === run?.stateRev && (
        <span role="alert" className="self-center text-xs text-destructive">
          {error.message}
        </span>
      )}
    </>
  )
}
