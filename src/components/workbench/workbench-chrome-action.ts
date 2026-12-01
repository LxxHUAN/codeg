import { create } from "zustand"

const useChromeActionHandlers = create<Partial<Record<string, () => void>>>(
  () => ({})
)

export function useWorkbenchChromeActionReady(event: string): boolean {
  return useChromeActionHandlers((handlers) => handlers[event] != null)
}

/** Publish readiness once the lazy page can handle its chrome action. */
export function listenForWorkbenchChromeAction(
  event: string,
  handler: () => void
): () => void {
  window.addEventListener(event, handler)
  useChromeActionHandlers.setState({ [event]: handler })
  return () => {
    window.removeEventListener(event, handler)
    useChromeActionHandlers.setState((handlers) =>
      handlers[event] === handler ? { [event]: undefined } : handlers
    )
  }
}
