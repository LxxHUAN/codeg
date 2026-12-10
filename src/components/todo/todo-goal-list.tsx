"use client"

import { useEffect, useMemo, useState } from "react"
import {
  ArrowLeft,
  ArrowRight,
  Crosshair,
  LockKeyhole,
  Paperclip,
  Plus,
  SlidersHorizontal,
  Star,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import type {
  FolderDetail,
  TodoGoalDetail,
  UpdateTodoGoalRequest,
} from "@/lib/types"
import {
  originOf,
  origins,
  nextTodoValue,
  normalizeTodoPriority,
  statusLabels,
  todoPriorities,
  todoStatuses,
} from "./todo-shared"
import { countSubgoalProgress } from "./todo-markdown"
import {
  TodoStatusIcon,
  TodoPriorityIcon,
  TodoProgressRing,
} from "./todo-icons"

const UNASSIGNED_REMINDER_MS = 24 * 60 * 60 * 1000

const groups = ["status", "priority", "folder", "origin", "none"] as const
type Group = (typeof groups)[number]
const defaults = {
  priority: true,
  origin: true,
  progress: true,
  folder: true,
  dueDate: true,
  sync: true,
  locks: true,
  compact: true,
}
type Display = typeof defaults
const displayKeys = Object.keys(defaults) as (keyof Display)[]
const displayKey = "codeg:todo:display"
function readDisplay() {
  const display = { ...defaults }
  try {
    const saved = JSON.parse(localStorage.getItem(displayKey) ?? "{}")
    for (const key of displayKeys)
      if (typeof saved?.[key] === "boolean") display[key] = saved[key]
  } catch {
    /* Use defaults when storage is unavailable. */
  }
  return display
}

function GoalProgress({ markdown }: { markdown: string }) {
  const progress = useMemo(() => countSubgoalProgress(markdown), [markdown])
  return (
    <span className="inline-flex items-center gap-1">
      <TodoProgressRing {...progress} />
      {progress.done}/{progress.total}
    </span>
  )
}

export function TodoGoalList({
  goals,
  selectedId,
  focusedId,
  folders,
  board,
  focusIds,
  pending,
  onSelect,
  onFocus,
  onNew,
  onUpdate,
  onAssign,
}: {
  goals: TodoGoalDetail[]
  selectedId: string | null
  focusedId: string | null
  folders: Pick<FolderDetail, "id" | "name">[]
  board: boolean
  focusIds: string[]
  pending: Map<string, number>
  onSelect: (id: string) => void
  onFocus: (id: string) => void
  onNew: (defaults: UpdateTodoGoalRequest) => void
  onUpdate: (goal: TodoGoalDetail, patch: UpdateTodoGoalRequest) => void
  onAssign?: (goalIds: string[], folderId: number) => Promise<boolean>
}) {
  const t = useTranslations("Todo")
  const [query, setQuery] = useState("")
  const [status, setStatus] = useState("")
  const [priority, setPriority] = useState("")
  const [folder, setFolder] = useState("")
  const [origin, setOrigin] = useState("")
  const [synced, setSynced] = useState(false)
  const [group, setGroup] = useState<Group>("status")
  const [display, setDisplay] = useState(readDisplay)
  const [checked, setChecked] = useState<string[]>([])
  const [assignFolder, setAssignFolder] = useState("")
  const [assigning, setAssigning] = useState(false)
  const [reminderTime, setReminderTime] = useState(Date.now)
  const showAssignment = onAssign != null
  useEffect(() => {
    if (!showAssignment) return
    const nextReminder = goals.reduce((earliest, goal) => {
      const deadline = Date.parse(goal.createdAt) + UNASSIGNED_REMINDER_MS
      return deadline > reminderTime ? Math.min(deadline, earliest) : earliest
    }, Number.POSITIVE_INFINITY)
    if (!Number.isFinite(nextReminder)) return
    const timer = setTimeout(
      () => setReminderTime(Date.now()),
      Math.min(2_147_483_647, Math.max(0, nextReminder - Date.now()))
    )
    return () => clearTimeout(timer)
  }, [goals, reminderTime, showAssignment])
  const checkedGoals = goals.filter((goal) => checked.includes(goal.id))
  const overdue =
    onAssign &&
    goals.filter(
      (goal) =>
        reminderTime - Date.parse(goal.createdAt) >= UNASSIGNED_REMINDER_MS
    ).length
  const submitAssignment = async () => {
    if (!onAssign || assigning || !assignFolder || checkedGoals.length === 0)
      return
    setAssigning(true)
    try {
      if (
        await onAssign(
          checkedGoals.map((goal) => goal.id),
          Number(assignFolder)
        )
      )
        setChecked([])
    } finally {
      setAssigning(false)
    }
  }
  const groupBy = board && group === "none" ? "status" : group
  const visible = useMemo(
    () =>
      goals
        .filter((g) => {
          if (
            (status && g.status !== status) ||
            (priority && normalizeTodoPriority(g.priority) !== priority) ||
            (folder && String(g.folderId) !== folder) ||
            (origin && originOf(g) !== origin) ||
            (synced && !g.mdSyncEnabled)
          )
            return false
          return [
            g.title,
            g.descriptionMd,
            g.subgoalsMd,
            ...g.tags,
            ...g.attachments.map((a) => a.displayName),
          ]
            .join(" ")
            .toLowerCase()
            .includes(query.trim().toLowerCase())
        })
        .sort(
          (a, b) =>
            Number(b.pinned) - Number(a.pinned) ||
            a.sortOrder - b.sortOrder ||
            b.updatedAt.localeCompare(a.updatedAt)
        ),
    [goals, query, status, priority, folder, origin, synced]
  )
  const keyOf = (g: TodoGoalDetail) => {
    switch (groupBy) {
      case "status":
        return g.status
      case "priority":
        return normalizeTodoPriority(g.priority)
      case "folder":
        return String(g.folderId ?? "")
      case "origin":
        return originOf(g)
      case "none":
        return ""
    }
  }
  const labels = new Map<string, string>()
  if (groupBy === "status")
    for (const v of todoStatuses) labels.set(v, t(statusLabels[v]))
  if (groupBy === "priority")
    for (const v of todoPriorities) labels.set(v, v.toUpperCase())
  if (groupBy === "folder") {
    labels.set("", t("noFolder"))
    for (const f of folders) labels.set(String(f.id), f.name)
  }
  if (groupBy === "origin")
    for (const v of ["user", "agent", "system"] as const)
      labels.set(v, t(origins[v]))
  const columns = new Map<string, TodoGoalDetail[]>()
  if (board) for (const key of labels.keys()) columns.set(key, [])
  for (const g of visible) {
    const key = keyOf(g)
    if (!columns.has(key)) columns.set(key, [])
    columns.get(key)!.push(g)
  }
  const keys = [...new Set([...labels.keys(), ...columns.keys()])].filter((k) =>
    columns.has(k)
  )
  const patchFor = (key: string): UpdateTodoGoalRequest => {
    if (groupBy === "folder") return { folderId: key ? Number(key) : null }
    if (groupBy === "status" || groupBy === "priority")
      return { [groupBy]: key }
    return {}
  }
  const movable = board && groupBy !== "origin"
  const filterSelect = (
    label: string,
    value: string,
    set: (value: string) => void,
    options: [string, string][]
  ) => (
    <label className="flex items-center gap-2 text-xs">
      {label}
      <select
        className="ms-auto max-w-32 rounded border bg-background p-1"
        value={value}
        onChange={(e) => set(e.target.value)}
      >
        <option value="">{t("all")}</option>
        {options.map(([id, name]) => (
          <option key={id} value={id}>
            {name}
          </option>
        ))}
      </select>
    </label>
  )
  return (
    <section className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
        <Input
          data-todo-search
          aria-label={t("search")}
          className="h-8 min-w-24 flex-1"
          placeholder={t("search")}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        <select
          aria-label={t("groupBy")}
          className="h-8 max-w-32 rounded border bg-background px-2 text-xs"
          value={groupBy}
          onChange={(e) => setGroup(e.target.value as Group)}
        >
          {groups.map((v) => (
            <option key={v} value={v} disabled={board && v === "none"}>
              {t(v)}
            </option>
          ))}
        </select>
        <Popover>
          <PopoverTrigger asChild>
            <Button
              size="sm"
              variant="outline"
              aria-label={t("display")}
              title={t("display")}
            >
              <SlidersHorizontal />
            </Button>
          </PopoverTrigger>
          <PopoverContent
            align="end"
            className="max-h-[75vh] gap-2 overflow-auto"
          >
            {filterSelect(
              t("status"),
              status,
              setStatus,
              todoStatuses.map((v) => [v, t(statusLabels[v])])
            )}
            {filterSelect(
              t("priority"),
              priority,
              setPriority,
              todoPriorities.map((v) => [v, v.toUpperCase()])
            )}
            {filterSelect(
              t("folder"),
              folder,
              setFolder,
              folders.map((f) => [String(f.id), f.name])
            )}
            {filterSelect(
              t("origin"),
              origin,
              setOrigin,
              (["user", "agent", "system"] as const).map((v) => [
                v,
                t(origins[v]),
              ])
            )}
            <label className="flex gap-2 text-xs">
              <input
                type="checkbox"
                checked={synced}
                onChange={(e) => setSynced(e.target.checked)}
              />
              {t("sync")} · .md
            </label>
            <h3 className="border-t pt-2 text-xs font-semibold">
              {t("display")}
            </h3>
            <div className="grid grid-cols-2 gap-2">
              {displayKeys.map((k) => (
                <label key={k} className="flex gap-2 text-xs">
                  <input
                    type="checkbox"
                    checked={display[k]}
                    onChange={(e) => {
                      const next = { ...display, [k]: e.target.checked }
                      setDisplay(next)
                      try {
                        localStorage.setItem(displayKey, JSON.stringify(next))
                      } catch {
                        /* Keep the preference for this session. */
                      }
                    }}
                  />
                  {k === "sync" ? ".md" : t(k)}
                </label>
              ))}
            </div>
          </PopoverContent>
        </Popover>
      </div>
      {onAssign && (
        <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
          {!!overdue && (
            <p
              role="status"
              className="me-auto text-amber-700 dark:text-amber-300"
            >
              {t("unassignedReminder", { count: overdue })}
            </p>
          )}
          <label className="flex items-center gap-1">
            <input
              type="checkbox"
              checked={
                visible.length > 0 &&
                visible.every((goal) => checked.includes(goal.id))
              }
              disabled={assigning || visible.length === 0}
              onChange={(event) => {
                const checked = event.target.checked
                const visibleIds = visible.map((goal) => goal.id)
                setChecked((current) =>
                  checked
                    ? [...new Set([...current, ...visibleIds])]
                    : current.filter((id) => !visibleIds.includes(id))
                )
              }}
            />
            {t("selectVisibleGoals")}
          </label>
          <select
            aria-label={t("targetFolder")}
            className="h-8 max-w-40 rounded border bg-background px-2"
            value={assignFolder}
            disabled={assigning}
            onChange={(event) => setAssignFolder(event.target.value)}
          >
            <option value="">{t("targetFolder")}</option>
            {folders.map((folder) => (
              <option key={folder.id} value={folder.id}>
                {folder.name}
              </option>
            ))}
          </select>
          <Button
            type="button"
            size="sm"
            disabled={assigning || !assignFolder || checkedGoals.length === 0}
            onClick={() => void submitAssignment()}
          >
            {t("assignGoals", { count: checkedGoals.length })}
          </Button>
        </div>
      )}
      <div
        className={
          board
            ? "flex min-h-0 flex-1 items-stretch gap-2 overflow-auto bg-muted/20 p-2"
            : "min-h-0 flex-1 overflow-auto"
        }
      >
        {!board && !visible.length && (
          <p className="p-4 text-sm text-muted-foreground">{t("noGoals")}</p>
        )}
        {keys.map((key, i) => (
          <section
            key={key}
            data-goal-column={key}
            className={
              board
                ? "w-60 shrink-0 overflow-y-auto rounded-lg border bg-muted/30 p-1.5"
                : ""
            }
            onDragOver={(e) => {
              if (
                movable &&
                e.dataTransfer.types.includes("application/x-codeg-goal")
              )
                e.preventDefault()
            }}
            onDrop={(e) => {
              if (!movable) return
              const g = visible.find(
                (v) =>
                  v.id === e.dataTransfer.getData("application/x-codeg-goal")
              )
              if (g && keyOf(g) !== key) {
                e.preventDefault()
                onUpdate(g, patchFor(key))
              }
            }}
          >
            {groupBy !== "none" && (
              <header className="flex items-center gap-2 bg-muted/50 px-2 py-1.5 text-xs font-semibold">
                <span>{labels.get(key) ?? key}</span>
                <span className="text-muted-foreground">
                  {columns.get(key)!.length}
                </span>
                {board && (groupBy !== "origin" || key === "user") && (
                  <button
                    aria-label={t("newGoal") + " · " + labels.get(key)}
                    className="ms-auto p-1"
                    onClick={() => onNew(patchFor(key))}
                  >
                    <Plus className="size-3.5" />
                  </button>
                )}
              </header>
            )}
            {columns.get(key)!.map((g) => {
              const rank = normalizeTodoPriority(g.priority)
              return (
                <div
                  key={g.id}
                  data-goal-row={!board ? g.id : undefined}
                  data-goal-card={board ? g.id : undefined}
                  draggable={movable}
                  onDragStart={(e) => {
                    if (!movable) return
                    e.dataTransfer.effectAllowed = "move"
                    e.dataTransfer.setData("application/x-codeg-goal", g.id)
                  }}
                  onFocus={() => onFocus(g.id)}
                  className={`flex items-center gap-x-2 gap-y-1 px-2 text-xs ${board ? "mb-1.5 flex-wrap rounded-md border bg-card p-2" : "border-b"} ${display.compact ? "py-1" : "py-2.5"} ${focusedId === g.id ? "ring-1 ring-inset ring-primary" : ""} ${selectedId === g.id ? "bg-accent" : "hover:bg-accent/50"}`}
                >
                  {onAssign && (
                    <input
                      type="checkbox"
                      aria-label={t("selectGoal", { title: g.title })}
                      checked={checked.includes(g.id)}
                      disabled={assigning}
                      onChange={(event) => {
                        const checked = event.target.checked
                        setChecked((current) =>
                          checked
                            ? [...current, g.id]
                            : current.filter((id) => id !== g.id)
                        )
                      }}
                    />
                  )}
                  <span
                    className="h-3 w-0.5 shrink-0 rounded"
                    style={{ backgroundColor: g.color }}
                  />
                  {display.priority && (
                    <button
                      aria-label={t("priority") + " " + rank.toUpperCase()}
                      onClick={() =>
                        onUpdate(g, {
                          priority: nextTodoValue(todoPriorities, rank),
                        })
                      }
                    >
                      <TodoPriorityIcon priority={rank} />
                    </button>
                  )}
                  <button
                    aria-label={t("status") + " " + labelsForStatus(g.status)}
                    onClick={() =>
                      onUpdate(g, {
                        status: nextTodoValue(todoStatuses, g.status),
                      })
                    }
                  >
                    <TodoStatusIcon status={g.status} />
                  </button>
                  <button
                    data-goal-open
                    className={`min-w-10 flex-1 truncate text-start text-sm font-medium ${g.status === "done" ? "line-through" : ""}`}
                    title={g.title}
                    onClick={() => onSelect(g.id)}
                  >
                    {g.title}
                  </button>
                  <button
                    aria-label={t("pin")}
                    aria-pressed={g.pinned}
                    onClick={() => onUpdate(g, { pinned: !g.pinned })}
                  >
                    <Star
                      className={
                        g.pinned
                          ? "size-3.5 fill-amber-400 text-amber-500"
                          : "size-3.5 text-muted-foreground"
                      }
                    />
                  </button>
                  {focusIds.includes(g.id) && (
                    <Crosshair
                      aria-label={t("focus")}
                      className="size-3.5 text-primary"
                    />
                  )}
                  {!!pending.get(g.id) && (
                    <span
                      title={t("pending")}
                      className="rounded bg-red-500/10 px-1 text-red-600"
                    >
                      {pending.get(g.id)}
                    </span>
                  )}
                  <div
                    className={`flex items-center gap-2 text-[11px] text-muted-foreground ${board ? "w-full flex-wrap" : ""}`}
                  >
                    {display.progress && (
                      <GoalProgress markdown={g.subgoalsMd} />
                    )}
                    {display.folder && g.folderName && (
                      <span className="max-w-24 truncate" title={g.folderName}>
                        {g.folderName}
                      </span>
                    )}
                    {g.tags.length > 0 && (
                      <span
                        className="max-w-20 truncate"
                        title={g.tags.join(", ")}
                      >
                        {g.tags.map((tag) => "#" + tag).join(" ")}
                      </span>
                    )}
                    {display.origin && <span>{t(origins[originOf(g)])}</span>}
                    {display.locks && !!g.lockedFields?.length && (
                      <span className="inline-flex items-center">
                        <LockKeyhole className="size-3" />
                        {g.lockedFields.length}
                      </span>
                    )}
                    {display.sync && g.mdSyncEnabled && <span>.md</span>}
                    {display.dueDate && g.dueDate && (
                      <time>{g.dueDate.slice(0, 10)}</time>
                    )}
                    {!!g.attachments.length && (
                      <span className="inline-flex items-center">
                        <Paperclip className="size-3" />
                        {g.attachments.length}
                      </span>
                    )}
                    {movable && (
                      <span className="ms-auto flex gap-2">
                        {[-1, 1].map((step) => (
                          <button
                            key={step}
                            disabled={keys[i + step] === undefined}
                            aria-label={t("moveColumn", {
                              column: labels.get(keys[i + step]) ?? "",
                            })}
                            className="rounded p-1 hover:bg-muted disabled:opacity-25"
                            onClick={() =>
                              onUpdate(g, patchFor(keys[i + step]))
                            }
                          >
                            {step < 0 ? (
                              <ArrowLeft className="size-3" />
                            ) : (
                              <ArrowRight className="size-3" />
                            )}
                          </button>
                        ))}
                      </span>
                    )}
                  </div>
                </div>
              )
            })}
          </section>
        ))}
      </div>
    </section>
  )
  function labelsForStatus(status: string) {
    return todoStatuses.includes(status as keyof typeof statusLabels)
      ? t(statusLabels[status as keyof typeof statusLabels])
      : status
  }
}
