import { useEffect, useState, useSyncExternalStore } from "react"
import { todoGetPolicyV2 } from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  onActiveTransportChange,
} from "@/lib/transport"
import { TODO_POLICY_CHANGED_EVENT, type TodoPolicyRelease } from "@/lib/types"

export function useTodoPolicyRelease() {
  const backend = useSyncExternalStore(
    onActiveTransportChange,
    getActiveTransportGeneration,
    getActiveTransportGeneration
  )
  const [release, setRelease] = useState<{
    backend: number
    policy: TodoPolicyRelease
  } | null>(null)
  useEffect(() => {
    let disposed = false
    let version = 0
    let unsubscribe: (() => void) | undefined
    const read = async () => {
      const current = ++version
      try {
        const policy = await todoGetPolicyV2()
        if (!disposed && current === version) setRelease({ backend, policy })
      } catch {
        // Older backends have no release control.
      }
    }
    void read()
    const reconnect = onTransportReconnect(read)
    void subscribe<TodoPolicyRelease>(TODO_POLICY_CHANGED_EVENT, (policy) => {
      if (!disposed) {
        version++
        setRelease({ backend, policy })
      }
    }).then(
      (stop) => {
        if (disposed) stop()
        else unsubscribe = stop
      },
      () => {}
    )
    return () => {
      disposed = true
      reconnect?.()
      unsubscribe?.()
    }
  }, [backend])
  return {
    release: release?.backend === backend ? release.policy : null,
    setRelease: (policy: TodoPolicyRelease) => {
      if (backend === getActiveTransportGeneration())
        setRelease({ backend, policy })
    },
  }
}
