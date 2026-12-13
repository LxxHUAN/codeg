/**
 * Hand-offs between workbench surfaces, including deep links to conversation
 * and room turns. A turn request also notifies the already-mounted view.
 *
 * The route pages are not kept mounted (WorkbenchRoutePage renders only the
 * active route), so the request is parked here for the page to pick up as it
 * mounts, then the caller switches routes. The page READS it in its state
 * initializers — so its first paint is already focused, with no frame of the
 * unfocused page — and CLEARS it from an effect: under StrictMode an initializer
 * runs twice, and consuming there would hand the second run nothing.
 *
 * A Tasks page already on screen also hears a request as it is parked
 * ({@link subscribeTasksFocus}) and applies it then.
 */

export interface AutomationsFocus {
  /** Project folder to filter the list by. */
  folderId: number | null
  /** Automation to select (and, with `intent: "edit"`, to open the editor on). */
  automationId?: number | null
  /** `create` opens the template gallery, its drafts defaulting to `folderId`. */
  intent?: "edit" | "create"
}

export interface TasksFocus {
  /** Project folder to filter the board by. */
  folderId: number | null
  /** A task to open the detail of once the board has it. */
  taskId?: number | null
}

export interface GroupChatFocus {
  roomId: string
  source?: SourceTurnFocus
  generation?: number
}

export interface SourceTurnFocus {
  conversationId: number
  turnKey: string
}

interface ConversationTurnFocus extends SourceTurnFocus {
  createdAt?: string
  generation: number
}

let automationsFocus: AutomationsFocus | null = null
let tasksFocus: TasksFocus | null = null
const tasksFocusListeners = new Set<() => void>()
let groupChatFocus: GroupChatFocus | null = null
let conversationTurnFocus: ConversationTurnFocus | null = null
const turnFocusListeners = new Set<() => void>()

export function subscribeTurnFocus(listener: () => void): () => void {
  turnFocusListeners.add(listener)
  return () => {
    turnFocusListeners.delete(listener)
  }
}

function notifyTurnFocus() {
  for (const listener of turnFocusListeners) listener()
}

/** Park a focus for the Automations page (the caller then switches routes). */
export function requestAutomationsFocus(focus: AutomationsFocus): void {
  automationsFocus = focus
}

/** The parked focus, left in place — see the module comment. */
export function peekAutomationsFocus(): AutomationsFocus | null {
  return automationsFocus
}

/** Drop the focus a page has applied — only that one, so a newer request
 *  parked meanwhile survives for the page that is about to mount. */
export function clearAutomationsFocus(focus: AutomationsFocus | null): void {
  if (focus != null && automationsFocus === focus) automationsFocus = null
}

/** Park a focus for the Tasks page (the caller then switches routes). */
export function requestTasksFocus(focus: TasksFocus): void {
  tasksFocus = focus
  for (const listener of [...tasksFocusListeners]) listener()
}

/** Hear every request parked for the Tasks page: for the page while it is
 *  mounted (a request made then would otherwise wait for the next visit). */
export function subscribeTasksFocus(listener: () => void): () => void {
  tasksFocusListeners.add(listener)
  return () => {
    tasksFocusListeners.delete(listener)
  }
}

export function peekTasksFocus(): TasksFocus | null {
  return tasksFocus
}

export function clearTasksFocus(focus: TasksFocus | null): void {
  if (focus != null && tasksFocus === focus) tasksFocus = null
}

export function requestGroupChatFocus(focus: GroupChatFocus): void {
  groupChatFocus = focus
  notifyTurnFocus()
}

export function peekGroupChatFocus(): GroupChatFocus | null {
  return groupChatFocus
}

export function clearGroupChatFocus(focus: GroupChatFocus | null): void {
  if (focus == null || groupChatFocus !== focus) return
  groupChatFocus = null
  notifyTurnFocus()
}

export function requestConversationTurnFocus(focus: ConversationTurnFocus) {
  conversationTurnFocus = focus
  notifyTurnFocus()
}

export function peekConversationTurnFocus(): ConversationTurnFocus | null {
  return conversationTurnFocus
}

export function clearConversationTurnFocus(
  focus: ConversationTurnFocus | null
): void {
  if (focus == null || conversationTurnFocus !== focus) return
  conversationTurnFocus = null
  notifyTurnFocus()
}
