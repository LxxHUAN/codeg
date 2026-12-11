import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"
import type { TodoConversationTurnEventItem, TodoGoalDetail } from "@/lib/types"
import { buildGoalExportFilename } from "./todo-markdown"

export const TODO_CHANGED_EVENT = "todo://changed"
export const TODO_SELECT_GOAL_EVENT = "codeg:todo-select-goal"
const TODO_PENDING_GOAL_KEY = "codeg:pending-todo-goal"

export function requestSelectTodoGoal(goalId: string) {
  sessionStorage.setItem(TODO_PENDING_GOAL_KEY, goalId)
  window.dispatchEvent(
    new CustomEvent(TODO_SELECT_GOAL_EVENT, { detail: goalId })
  )
}

export function consumePendingTodoGoalId(): string | null {
  const id = sessionStorage.getItem(TODO_PENDING_GOAL_KEY)
  sessionStorage.removeItem(TODO_PENDING_GOAL_KEY)
  return id
}

export interface TodoChangedDetail {
  source?: string
  goal?: TodoGoalDetail
  deletedGoalId?: string
}

export function announceTodoChanged(detail?: TodoChangedDetail) {
  window.dispatchEvent(new CustomEvent(TODO_CHANGED_EVENT, { detail }))
}

export function originOf(goal: TodoGoalDetail) {
  return goal.origin === "system"
    ? "system"
    : ["agent", "agent_auto", "fallback"].includes(goal.origin ?? "")
      ? "agent"
      : "user"
}
export const origins = {
  user: "sessionOriginUser",
  agent: "sessionOriginAgent",
  system: "sessionOriginSystem",
} as const

export function normalizeTodoPriority(raw?: string): "p0" | "p1" | "p2" | "p3" {
  switch (raw) {
    case "high":
    case "p0":
      return "p0"
    case "medium":
    case "p1":
      return "p1"
    case "p3":
      return "p3"
    default:
      return "p2"
  }
}

export function todoPriorityRank(raw?: string) {
  return Number(normalizeTodoPriority(raw)[1])
}

const FOCUS_IDS = "codeg:todo:focus-ids"
const REVIEWED_EVENTS = "codeg:todo:reviewed-events"

function readStored(key: string): unknown {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "null")
  } catch {
    return null
  }
}

function writeStored(key: string, value: string[] | Record<string, string>) {
  try {
    localStorage.setItem(key, JSON.stringify(value))
  } catch {
    /* Storage can be unavailable in private browsing. */
  }
}

export function loadTodoFocusIds(): string[] {
  const ids = readStored(FOCUS_IDS)
  return Array.isArray(ids) ? ids.filter((id) => typeof id === "string") : []
}

export function saveTodoFocusIds(ids: string[]) {
  writeStored(FOCUS_IDS, ids)
}

export function loadReviewedTurnEvents(): Record<string, string> {
  const map = readStored(REVIEWED_EVENTS)
  if (!map || typeof map !== "object" || Array.isArray(map)) return {}
  return Object.fromEntries(
    Object.entries(map).filter(([, value]) => typeof value === "string")
  )
}

export function saveReviewedTurnEvents(map: Record<string, string>) {
  writeStored(REVIEWED_EVENTS, map)
}

export function forgetLegacyReviews(resolved: ReadonlyMap<string, string>) {
  if (!resolved.size) return
  const stored = loadReviewedTurnEvents()
  for (const [id, signature] of resolved)
    if (stored[id] === signature) delete stored[id]
  saveReviewedTurnEvents(stored)
}

export function turnEventReviewSignature(
  ev: Pick<TodoConversationTurnEventItem, "goalId" | "revertedAt">
) {
  return JSON.stringify([ev.goalId, ev.revertedAt])
}

export function canPickNativePaths() {
  return isDesktop() && !isRemoteDesktopMode()
}

export async function pickTodoSyncPath(title: string): Promise<string | null> {
  if (canPickNativePaths()) {
    const { open } = await import("@tauri-apps/plugin-dialog")
    const folder = await open({ directory: true, multiple: false })
    if (typeof folder !== "string") return null
    return `${folder.replace(/[\\/]$/, "")}${folder.includes("\\") ? "\\" : "/"}${buildGoalExportFilename(title)}`
  }
  // A browser directory handle does not expose a host path to the remote
  // backend. The caller keeps its editable absolute-path field available.
  return null
}

export async function pickTodoPaths(directory: boolean): Promise<string[]> {
  if (!canPickNativePaths()) return []
  const { open } = await import("@tauri-apps/plugin-dialog")
  const paths = await open({ directory, multiple: true })
  return Array.isArray(paths) ? paths : typeof paths === "string" ? [paths] : []
}

export async function filesToTodoUploads(
  files: FileList | File[],
  stripRootPrefix?: string | null
) {
  return Promise.all(
    Array.from(files).map(async (file) => {
      const bytes = new Uint8Array(await file.arrayBuffer())
      let binary = ""
      for (let offset = 0; offset < bytes.length; offset += 32 * 1024) {
        binary += String.fromCharCode(
          ...bytes.subarray(offset, offset + 32 * 1024)
        )
      }
      const path = file.webkitRelativePath || file.name
      const prefix = stripRootPrefix ? `${stripRootPrefix}/` : ""
      return {
        relativePath:
          prefix && path.startsWith(prefix) ? path.slice(prefix.length) : path,
        contentBase64: btoa(binary),
      }
    })
  )
}

const relationKeys = {
  create_goal: "sessionRelationCreate",
  fallback_create: "sessionRelationFallbackCreate",
  continue: "sessionRelationContinue",
  split: "sessionRelationSplit",
  split_subgoal: "sessionRelationSplitSubgoal",
  switch_goal: "sessionRelationSwitch",
  complete: "sessionRelationComplete",
  update_goal: "sessionRelationUpdateGoal",
  add_subgoals: "sessionRelationAddSubgoals",
  toggle_subgoal: "sessionRelationToggleSubgoal",
  rebind: "sessionRelationRebind",
  none: "sessionRelationNone",
} as const

export function todoRelationKey(relation: string) {
  return Object.prototype.hasOwnProperty.call(relationKeys, relation)
    ? relationKeys[relation as keyof typeof relationKeys]
    : undefined
}

export const todoStatuses = [
  "planning",
  "active",
  "paused",
  "done",
  "archived",
] as const
export const todoPriorities = ["p0", "p1", "p2", "p3"] as const
export const statusLabels = {
  planning: "notStarted",
  active: "inProgress",
  paused: "paused",
  done: "done",
  archived: "archived",
} as const
export function nextTodoValue(values: readonly string[], value: string) {
  return values[(values.indexOf(value) + 1) % values.length]
}
