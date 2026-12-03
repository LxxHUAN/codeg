import type {
  ConnectionState,
  ConnectionStoreApi,
} from "@/contexts/acp-connections-context"
import type { AgentType } from "@/lib/types"
import { isConnectionReady } from "@/lib/queue-flush"

export function isGroupChatConnectionReady(
  conn: ConnectionState | undefined,
  cwd: string,
  agentType: AgentType
): conn is ConnectionState & { status: "connected"; selectorsReady: true } {
  return (
    !!conn?.selectorsReady &&
    !conn.error &&
    !conn.loadError &&
    isConnectionReady(
      conn.status,
      conn.workingDir,
      cwd,
      conn.agentType,
      agentType
    )
  )
}

export const GROUP_CHAT_CONNECTION_TIMEOUT_MS = 60_000

export function raceWithAbort<T>(promise: Promise<T>, signal: AbortSignal) {
  return new Promise<T>((resolve, reject) => {
    const abort = () => reject(signal.reason)
    if (signal.aborted) abort()
    else signal.addEventListener("abort", abort, { once: true })
    void promise
      .then(resolve, reject)
      .finally(() => signal.removeEventListener("abort", abort))
  })
}

/** A connection request can finish before its status and selector events land. */
export function waitForGroupChatConnection(
  store: ConnectionStoreApi,
  key: string,
  cwd: string,
  agentType: AgentType,
  messages: { failed: string; timeout?: string },
  connect?: () => Promise<unknown>,
  signal?: AbortSignal
): Promise<ConnectionState> {
  if (signal?.aborted) return Promise.reject(signal.reason)
  const previous = store.getConnection(key)
  const joining = !connect && Boolean(store.getConnectPending(key))
  return new Promise((resolve, reject) => {
    let finished = !connect
    let seen = false
    let settled = false
    let sawTargetPending = false
    let pendingHandoffTimer: ReturnType<typeof setTimeout> | null = null
    const timeout = messages.timeout
    const timer = timeout
      ? setTimeout(
          () => rejectWith(new Error(timeout)),
          GROUP_CHAT_CONNECTION_TIMEOUT_MS
        )
      : null
    const unsubscribe = store.subscribeKey(key, inspect)

    function cleanup() {
      settled = true
      if (timer !== null) clearTimeout(timer)
      if (pendingHandoffTimer !== null) clearTimeout(pendingHandoffTimer)
      unsubscribe()
      signal?.removeEventListener("abort", abort)
    }

    function resolveWith(conn: ConnectionState) {
      if (settled) return
      cleanup()
      resolve(conn)
    }

    function rejectWith(reason: unknown) {
      if (settled) return
      cleanup()
      reject(reason)
    }

    function abort() {
      rejectWith(
        signal
          ? signal.reason
          : new DOMException("Connection wait cancelled", "AbortError")
      )
    }

    function inspect() {
      if (settled) return
      const current = store.getConnection(key)
      const conn =
        current?.workingDir === cwd && current.agentType === agentType
          ? current
          : undefined
      const pending = store.getConnectPending(key)
      if (pending?.workingDir === cwd && pending.agentType === agentType)
        sawTargetPending = true
      // A reconnect first tears down the old connection. Its stale error
      // and that initial removal belong to the previous attempt.
      const previousConnection = conn?.connectionId === previous?.connectionId
      const started =
        conn?.status === "connecting" ||
        (joining &&
          conn?.status === "connected" &&
          previous?.status !== "connected")
      if (
        !seen &&
        (!finished || (joining && pending)) &&
        (!conn || (previousConnection && !started))
      )
        return
      if (!conn) {
        if (!seen && finished && !pending && sawTargetPending) {
          // The provider can clear the pending marker immediately before it
          // starts a queued replacement. Wait for that handoff to run.
          sawTargetPending = false
          if (pendingHandoffTimer === null)
            pendingHandoffTimer = setTimeout(() => {
              pendingHandoffTimer = null
              inspect()
            }, 0)
          return
        }
        if (pendingHandoffTimer !== null) return
        if (seen || (finished && !pending)) {
          const failure = store.getConnectError(key)
          rejectWith(
            new Error(failure?.detail || failure?.title || messages.failed)
          )
        }
        return
      }
      seen = true
      if (
        conn.loadError ||
        conn.error ||
        conn.status === "error" ||
        conn.status === "disconnected" ||
        conn.status === "prompting"
      ) {
        rejectWith(new Error(conn.loadError || conn.error || messages.failed))
      } else if (finished && isGroupChatConnectionReady(conn, cwd, agentType)) {
        resolveWith(conn)
      }
    }

    signal?.addEventListener("abort", abort, { once: true })
    if (connect) {
      void Promise.resolve()
        .then(() => {
          if (!settled) return connect()
        })
        .then(
          () => {
            finished = true
            inspect()
          },
          (error: unknown) =>
            rejectWith(
              error instanceof Error ? error : new Error(String(error))
            )
        )
    } else {
      inspect()
    }
  })
}
