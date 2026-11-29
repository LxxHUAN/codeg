"use client"

import { useMemo, useState } from "react"
import { FileText, Paperclip, Pin, Plus, Search } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import type { FolderDetail, TodoGoalDetail } from "@/lib/types"
import { countSubgoalProgress } from "./todo-markdown"

const FILTERS = ["all", "active", "planning", "done", "archived"] as const
const FILTER_LABELS = [
  "all",
  "inProgress",
  "notStarted",
  "done",
  "archived",
] as const

export function TodoGoalList({
  goals,
  selectedId,
  folders,
  onSelect,
  onNew,
  onImport,
  onPin,
}: {
  goals: TodoGoalDetail[]
  selectedId: string | null
  folders: FolderDetail[]
  onSelect: (id: string) => void
  onNew: () => void
  onImport: () => void
  onPin: (goal: TodoGoalDetail) => void
}) {
  const t = useTranslations("Todo")
  const [query, setQuery] = useState("")
  const [filter, setFilter] = useState<(typeof FILTERS)[number]>("all")
  const [folderId, setFolderId] = useState("")
  const visible = useMemo(
    () =>
      goals
        .filter((goal) => {
          if (filter !== "all" && goal.status !== filter) return false
          if (folderId && String(goal.folderId) !== folderId) return false
          const haystack =
            `${goal.title} ${goal.descriptionMd} ${goal.subgoalsMd} ${goal.tags.join(" ")} ${goal.attachments.map((a) => a.displayName).join(" ")}`.toLowerCase()
          return haystack.includes(query.trim().toLowerCase())
        })
        .sort(
          (a, b) =>
            Number(b.pinned) - Number(a.pinned) ||
            a.sortOrder - b.sortOrder ||
            b.updatedAt.localeCompare(a.updatedAt)
        ),
    [goals, filter, folderId, query]
  )

  return (
    <aside className="flex h-full min-h-0 w-[300px] shrink-0 flex-col border-r border-border bg-card/60 max-md:w-[260px]">
      <div className="space-y-2 border-b border-border p-3">
        <div className="flex gap-1.5">
          <Button size="sm" className="flex-1" onClick={onNew}>
            <Plus className="size-3.5" />
            {t("newGoal")}
          </Button>
          <Button size="sm" variant="outline" onClick={onImport}>
            {t("import")}
          </Button>
        </div>
        <div className="relative">
          <Search className="absolute left-2 top-2.5 size-4 text-muted-foreground" />
          <Input
            aria-label={t("search")}
            className="h-9 pl-8"
            placeholder={t("search")}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <div className="flex flex-wrap gap-1">
          {FILTERS.map((item, i) => (
            <button
              key={item}
              type="button"
              onClick={() => setFilter(item)}
              className={`rounded-md px-2 py-1 text-xs ${filter === item ? "bg-primary/10 text-primary" : "text-muted-foreground hover:bg-muted"}`}
            >
              {t(FILTER_LABELS[i])}
            </button>
          ))}
        </div>
        <select
          aria-label={t("folder")}
          className="h-8 w-full rounded-md border border-border bg-background px-2 text-xs"
          value={folderId}
          onChange={(e) => setFolderId(e.target.value)}
        >
          <option value="">{t("allFolders")}</option>
          {folders.map((folder) => (
            <option key={folder.id} value={folder.id}>
              {folder.name}
            </option>
          ))}
        </select>
      </div>
      <div className="min-h-0 flex-1 space-y-1 overflow-y-auto p-2">
        {visible.length ? (
          visible.map((goal) => {
            const progress = countSubgoalProgress(goal.subgoalsMd)
            return (
              <div
                key={goal.id}
                className={`rounded-lg border p-2.5 ${selectedId === goal.id ? "border-primary/50 bg-primary/5" : "border-transparent hover:border-border hover:bg-muted/60"}`}
              >
                <div className="flex items-start gap-2">
                  <span
                    className="mt-1 h-4 w-1 rounded-full"
                    style={{ backgroundColor: goal.color || "var(--primary)" }}
                  />
                  <button
                    type="button"
                    className="min-w-0 flex-1 text-left"
                    onClick={() => onSelect(goal.id)}
                  >
                    <span
                      className={`block truncate text-sm font-medium ${goal.status === "done" ? "text-muted-foreground line-through" : "text-foreground"}`}
                    >
                      {goal.title}
                    </span>
                  </button>
                  <button
                    aria-label={goal.pinned ? "Unpin" : "Pin"}
                    type="button"
                    onClick={() => onPin(goal)}
                    className={
                      goal.pinned ? "text-primary" : "text-muted-foreground"
                    }
                  >
                    <Pin className="size-3.5" />
                  </button>
                </div>
                <button
                  type="button"
                  className="mt-2 block w-full text-left"
                  onClick={() => onSelect(goal.id)}
                >
                  <div className="mb-1 flex items-center gap-1.5 text-[11px] text-muted-foreground">
                    <span className="rounded bg-muted px-1 font-mono">
                      {(
                        { high: "P0", medium: "P1", low: "P2" } as Record<
                          string,
                          string
                        >
                      )[goal.priority] ?? goal.priority.toUpperCase()}
                    </span>
                    <span>
                      {progress.done}/{progress.total}
                    </span>
                    {goal.attachments.length > 0 && (
                      <span className="inline-flex items-center gap-0.5">
                        <Paperclip className="size-3" />
                        {goal.attachments.length}
                      </span>
                    )}
                    {goal.mdSyncEnabled && <FileText className="size-3" />}
                    {goal.folderName && (
                      <span className="truncate">{goal.folderName}</span>
                    )}
                  </div>
                  <div className="h-1.5 overflow-hidden rounded-full bg-muted">
                    <div
                      className="h-full rounded-full bg-primary"
                      style={{ width: `${progress.pct}%` }}
                    />
                  </div>
                  {goal.tags.length > 0 && (
                    <div className="mt-1.5 flex flex-wrap gap-1">
                      {goal.tags.map((tag) => (
                        <span
                          key={tag}
                          className="rounded bg-muted px-1 text-[10px] text-muted-foreground"
                        >
                          #{tag}
                        </span>
                      ))}
                    </div>
                  )}
                </button>
              </div>
            )
          })
        ) : (
          <p className="p-4 text-center text-sm text-muted-foreground">
            {t("noGoals")}
          </p>
        )}
      </div>
    </aside>
  )
}
