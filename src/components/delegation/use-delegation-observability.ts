"use client"

import { useEffect, useRef, useState, useSyncExternalStore } from "react"
import { useAcpEvent } from "@/contexts/acp-connections-context"
import { delegationListObservability } from "@/lib/api"
import {
  getActiveTransportGeneration,
  getTransport,
  onActiveTransportChange,
} from "@/lib/transport"
import {
  CONVERSATION_CHANGED_EVENT,
  DELEGATION_SETTINGS_CHANGED_EVENT,
  PERSONAL_AGENT_CHANGED_EVENT,
  TODO_DISPATCH_CHANGED_EVENT,
  type DelegationObservabilityPage,
  type DelegationObservabilityStatus,
} from "@/lib/types"

export const DELEGATION_PAGE_SIZE = 25
const REFRESH_DELAY_MS = 500
const EVENTS = [
  CONVERSATION_CHANGED_EVENT,
  DELEGATION_SETTINGS_CHANGED_EVENT,
  TODO_DISPATCH_CHANGED_EVENT,
  PERSONAL_AGENT_CHANGED_EVENT,
  "task://changed",
  "activity://asks",
  "group-chat://timeline",
  "group-chat://rooms-changed",
]

export function useDelegationObservability(
  open: boolean,
  status: DelegationObservabilityStatus | undefined,
  offset: number
) {
  const generation = useSyncExternalStore(
    onActiveTransportChange,
    getActiveTransportGeneration,
    getActiveTransportGeneration
  )
  const key = `${generation}:${open}:${status ?? ""}:${offset}`
  const [data, setData] = useState<{
    generation: number
    key: string
    page: DelegationObservabilityPage
  }>()
  const [errorKey, setErrorKey] = useState<string>()
  const refresh = useRef<(immediate?: boolean) => void>(() => {})
  useAcpEvent(({ type }) => {
    switch (type) {
      case "delegation_child_running":
      case "delegation_started":
      case "delegation_completed":
        refresh.current()
    }
  })

  useEffect(() => {
    let active = true
    let running = false
    let dirty = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const transport = getTransport()
    const disposers: Array<() => void> = []
    const live = () => active && generation === getActiveTransportGeneration()

    function schedule(immediate = false) {
      if (!live()) return
      if (running) {
        dirty = true
        return
      }
      if (immediate) {
        clearTimeout(timer)
        timer = undefined
        void read()
      } else if (timer === undefined) {
        timer = setTimeout(() => {
          timer = undefined
          void read()
        }, REFRESH_DELAY_MS)
      }
    }

    async function read() {
      running = true
      try {
        const page = await delegationListObservability(
          open ? { limit: DELEGATION_PAGE_SIZE, offset, status } : { limit: 1 }
        )
        if (live()) {
          setData({ generation, key, page })
          setErrorKey(undefined)
        }
      } catch {
        if (live()) setErrorKey(key)
      } finally {
        running = false
        if (dirty) {
          dirty = false
          schedule()
        }
      }
    }

    for (const event of EVENTS) {
      void transport
        .subscribe(event, () => schedule())
        .then(
          (stop) => {
            if (live()) disposers.push(stop)
            else stop()
          },
          () => {}
        )
    }
    const reconnect = transport.onReconnect?.(() => schedule(true))
    refresh.current = schedule
    schedule(true)
    return () => {
      active = false
      clearTimeout(timer)
      reconnect?.()
      for (const stop of disposers) stop()
    }
  }, [generation, key, offset, open, status])

  return {
    page: data?.key === key ? data.page : undefined,
    summary: data?.generation === generation ? data.page.summary : undefined,
    failed: errorKey === key,
    retry: () => refresh.current(true),
  }
}
