export const TODO_MARKDOWN_ACCEPT = ".md,.markdown,text/markdown"

export type TodoChromeAction = { type: "new" } | { type: "import"; file: File }

let pending: TodoChromeAction[] = []
let listener: ((action: TodoChromeAction) => void) | undefined

export function requestTodoChromeAction(action: TodoChromeAction) {
  if (listener) listener(action)
  else pending.push(action)
}

export function clearPendingTodoChromeActions() {
  pending = []
}

export function listenForTodoChromeActions(
  handler: (action: TodoChromeAction) => void
) {
  listener = handler
  const queued = pending
  clearPendingTodoChromeActions()
  queued.forEach(handler)
  return () => {
    if (listener === handler) listener = undefined
  }
}
