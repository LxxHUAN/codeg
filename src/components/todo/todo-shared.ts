import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"
import { buildGoalExportFilename } from "./todo-markdown"

export const TODO_CHANGED_EVENT = "todo://changed"
export const TODO_NEW_EVENT = "todo://new"
export const TODO_IMPORT_EVENT = "todo://import"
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

export function announceTodoChanged() {
  window.dispatchEvent(new Event(TODO_CHANGED_EVENT))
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
