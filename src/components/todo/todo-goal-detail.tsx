"use client"

import { useEffect, useRef, useState } from "react"
import dynamic from "next/dynamic"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { LockKeyhole, Star, X } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  todoListTurnEvents,
  todoGetGoal,
  todoDeleteGoal,
  todoExportMarkdown,
  todoImportMarkdown,
  todoSyncMarkdownNow,
  todoUpdateGoal,
} from "@/lib/api"
import { saveTextFile } from "@/lib/save-file"
import { isTodoVersionConflict, toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import type {
  TodoConversationTurnEventItem,
  FolderDetail,
  TodoGoalDetail,
  UpdateTodoGoalRequest,
} from "@/lib/types"
import { buildGoalExportFilename } from "./todo-markdown"
import {
  announceTodoChanged,
  origins,
  originOf,
  todoStatuses,
  statusLabels,
  todoPriorities,
  normalizeTodoPriority,
  pickTodoSyncPath,
} from "./todo-shared"
import { TodoTextInput, TodoTextarea } from "./todo-field"
import { TodoSubgoalsSection } from "./todo-subgoals-section"
import { TodoAttachmentsSection } from "./todo-attachments-section"
import { TodoDispatchDialog } from "./todo-dispatch-dialog"
import { TodoDispatchHistory } from "./todo-dispatch-history"
import { TodoSuggestionList } from "./todo-suggestions"

import { TodoPriorityIcon } from "./todo-icons"
import { TodoTurnCard } from "./todo-triage-view"

const MarkdownPreview = dynamic(async () => {
  const [{ default: Markdown }, { default: gfm }] = await Promise.all([
    import("react-markdown"),
    import("remark-gfm"),
  ])
  return function Preview({ text }: { text: string }) {
    return <Markdown remarkPlugins={[gfm]}>{text}</Markdown>
  }
})

export function TodoGoalDetail({
  goal,
  folders,
  onChanged,
  onDeleted,
  onDirtyChange,
  goals,
  focus,
  onToggleFocus,
  onClose,
  onSelect,
  onRefresh,
  eventsVersion,
  policyEnabled = false,
}: {
  goal: TodoGoalDetail
  goals: TodoGoalDetail[]
  focus: boolean
  onToggleFocus: () => void
  onClose: () => void
  onSelect: (id: string) => void
  onRefresh: () => Promise<void>
  eventsVersion: number
  policyEnabled?: boolean
  folders: Pick<FolderDetail, "id" | "name">[]
  onChanged: (goal: TodoGoalDetail) => void
  onDeleted: (id: string) => void
  onDirtyChange?: (dirty: boolean) => void
}) {
  const t = useTranslations("Todo")
  const titleLabel = useTranslations("Tasks")("titleLabel")
  const [preview, setPreview] = useState(false)
  const [dispatch, setDispatch] = useState(false)
  const [dispatchIndex, setDispatchIndex] = useState<number | null>(null)
  const [dispatchSubgoalId, setDispatchSubgoalId] = useState<string | null>(
    null
  )
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [tag, setTag] = useState("")
  const [events, setEvents] = useState<TodoConversationTurnEventItem[]>([])
  const backend = getActiveTransportGeneration()
  const live = () => backend === getActiveTransportGeneration()
  const ownChecklist = useRef<{ from: number; to: number } | null>(null)
  const markdownFile = useRef<HTMLInputElement>(null)
  const [importing, setImporting] = useState(false)
  useEffect(() => {
    let active = true
    void todoListTurnEvents({ goalId: goal.id, limit: 20 })
      .then((items) => {
        if (active && backend === getActiveTransportGeneration())
          setEvents(items)
      })
      .catch((error) => {
        if (active) toast.error(String(error))
      })
    return () => {
      active = false
    }
  }, [goal.id, eventsVersion, backend])
  const update = async (part: UpdateTodoGoalRequest) => {
    if (!live()) return false
    const original = goal.writeVersion
    const previous = ownChecklist.current
    const expected =
      part.subgoalsMd !== undefined && previous?.from === original
        ? previous?.to
        : original
    try {
      const next = await todoUpdateGoal(goal.id, {
        ...part,
        ...(expected !== undefined && { expectedVersion: expected }),
      })
      if (!live()) return false
      if (
        part.subgoalsMd !== undefined &&
        part.subgoalsMd === next.subgoalsMd &&
        original !== undefined &&
        expected !== undefined &&
        next.writeVersion === expected + 1
      ) {
        ownChecklist.current = { from: original, to: next.writeVersion }
      }
      onChanged(next)
      announceTodoChanged({ goal: next, source: "todo-page" })
      return true
    } catch (error) {
      if (!live()) return false
      if (isTodoVersionConflict(error)) {
        toast.error(t("goalWriteConflict"))
        void refresh()
      } else toast.error(toErrorMessage(error))
      return false
    }
  }
  const isLocked = (field: string) =>
    goal.lockedFields?.includes(field) ?? false
  const toggleLock = (field: string) => {
    const next = new Set(goal.lockedFields ?? [])
    if (next.has(field)) next.delete(field)
    else next.add(field)
    void update({ lockedFields: [...next] })
  }
  const refresh = async () => {
    if (!live()) return
    try {
      const next = await todoGetGoal(goal.id)
      if (live()) onChanged(next)
    } catch (error) {
      toast.error(String(error))
    }
  }

  const reimportMarkdown = async (file: File) => {
    const expectedWriteVersion = goal.writeVersion
    if (
      !live() ||
      expectedWriteVersion == null ||
      !Number.isSafeInteger(expectedWriteVersion)
    )
      return
    setImporting(true)
    try {
      const markdown = await file.text()
      if (!live()) return
      const updated = await todoImportMarkdown({
        markdown,
        goalId: goal.id,
        expectedWriteVersion,
        folderId: null,
        mdSyncPath: null,
      })
      if (!live()) return
      onChanged(updated)
      announceTodoChanged({ source: "todo-page", goal: updated })
    } catch (error) {
      if (!live()) return
      toast.error(
        isTodoVersionConflict(error)
          ? t("goalWriteConflict")
          : toErrorMessage(error)
      )
      void refresh()
    } finally {
      if (live()) setImporting(false)
    }
  }
  const exportMd = async () => {
    try {
      const markdown = await todoExportMarkdown(goal.id)
      await saveTextFile({
        content: markdown,
        suggestedName: buildGoalExportFilename(goal.title),
        mimeType: "text/markdown",
        filterName: "Markdown",
        ext: "md",
      })
    } catch (error) {
      toast.error(String(error))
    }
  }
  return (
    <section className="@container flex h-full min-w-0 flex-1 flex-col overflow-hidden bg-background">
      <header className="flex items-center gap-2 border-b px-3 py-2 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">
          {goal.folderName ?? t("noFolder")} / {goal.id.slice(0, 8)} · rev{" "}
          {goal.rev ?? "—"}
        </span>
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("pin")}
          aria-pressed={goal.pinned}
          onClick={() => void update({ pinned: !goal.pinned })}
        >
          <Star
            className={goal.pinned ? "fill-amber-400 text-amber-500" : ""}
          />
        </Button>
        <Button
          size="sm"
          variant="ghost"
          onClick={() => setConfirmDelete(true)}
        >
          {t("delete")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("closeDetail")}
          onClick={onClose}
        >
          <X />
        </Button>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="flex flex-col gap-4 p-3 @min-[40rem]:flex-row @min-[40rem]:items-start">
          <div className="min-w-0 flex-1 space-y-4">
            <div className="flex flex-wrap items-center gap-2">
              <TodoTextInput
                key={`${goal.id}-title`}
                initial={goal.title}
                onCommit={(title) => void update({ title })}
                aria-label={titleLabel}
                className="min-w-40 flex-1 bg-transparent text-xl font-semibold outline-none"
              />
              {isLocked("title") && (
                <LockKeyhole
                  aria-label={t("sessionLockField")}
                  className="size-4"
                />
              )}
              {focus && (
                <span className="text-xs text-primary">{t("focus")}</span>
              )}
              <span className="rounded bg-muted px-2 py-1 text-xs text-muted-foreground">
                {t(origins[originOf(goal)])}
              </span>
              {(goal.linkedConversationIds?.length ?? 0) > 0 && (
                <span className="rounded bg-muted px-2 py-1 text-xs text-muted-foreground">
                  {t("sessionLinkedCount", {
                    count: goal.linkedConversationIds?.length ?? 0,
                  })}
                </span>
              )}
            </div>
            <section className="rounded-lg border border-border bg-card p-3">
              <div className="mb-2 flex justify-between">
                <div className="flex items-center gap-1">
                  <h3 className="text-sm font-semibold">{t("description")}</h3>
                  {isLocked("description_md") && (
                    <LockKeyhole className="size-3" />
                  )}
                </div>
                <button
                  type="button"
                  className="text-xs text-primary"
                  onClick={() => setPreview(!preview)}
                >
                  {preview ? t("edit") : t("preview")}
                </button>
              </div>
              {preview ? (
                <div className="prose prose-sm max-w-none dark:prose-invert">
                  <MarkdownPreview text={goal.descriptionMd} />
                </div>
              ) : (
                <TodoTextarea
                  key={`${goal.id}-description`}
                  initial={goal.descriptionMd}
                  onCommit={(descriptionMd) => void update({ descriptionMd })}
                  className="min-h-32 w-full rounded border bg-background p-2 text-sm outline-none"
                />
              )}
            </section>
            <TodoSubgoalsSection
              key={goal.id}
              goalId={goal.id}
              md={goal.subgoalsMd}
              identities={goal.subgoals}
              dispatchRequiresIdentity={policyEnabled}
              onSave={(subgoalsMd, subgoalIdentities) =>
                update({
                  subgoalsMd,
                  ...(Number.isSafeInteger(goal.writeVersion) &&
                    subgoalIdentities?.length && { subgoalIdentities }),
                })
              }
              onDirtyChange={onDirtyChange}
              onDispatch={(idx, subgoalId) => {
                setDispatchIndex(idx)
                setDispatchSubgoalId(subgoalId ?? null)
                setDispatch(true)
              }}
            />
            <TodoAttachmentsSection
              goalId={goal.id}
              writeVersion={goal.writeVersion}
              attachments={goal.attachments}
              onChanged={() => void refresh()}
            />
            {policyEnabled && <TodoSuggestionList goalId={goal.id} />}
            {policyEnabled && <TodoDispatchHistory goalId={goal.id} />}
            <section>
              <h3 className="border-b pb-2 text-sm font-semibold">
                {t("activity")}
              </h3>
              {events.map((ev) => (
                <TodoTurnCard
                  key={ev.id}
                  ev={ev}
                  goals={goals}
                  onSelect={onSelect}
                  onRefresh={onRefresh}
                />
              ))}
            </section>
          </div>
          <aside className="grid min-w-0 gap-3 @min-[40rem]:sticky @min-[40rem]:top-0 @min-[40rem]:max-h-full @min-[40rem]:w-60 @min-[40rem]:shrink-0">
            <div className="flex flex-wrap gap-2">
              <Button
                size="sm"
                onClick={() => {
                  setDispatchIndex(null)
                  setDispatchSubgoalId(null)
                  setDispatch(true)
                }}
              >
                {t("dispatch")}
              </Button>
              <Button
                size="sm"
                variant="outline"
                onClick={() => void exportMd()}
              >
                {t("export")}
              </Button>
            </div>
            <div className="grid gap-3 rounded-lg border border-border bg-card p-3">
              <label className="space-y-1 text-xs">
                {t("status")}
                <select
                  className="block h-9 w-full rounded border bg-background px-2"
                  value={goal.status}
                  onChange={(e) => void update({ status: e.target.value })}
                >
                  {todoStatuses.map((v) => (
                    <option key={v} value={v}>
                      {t(statusLabels[v])}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1 text-xs">
                <span className="flex gap-1">
                  <TodoPriorityIcon priority={goal.priority} />
                  {t("priority")}
                </span>
                <select
                  className="block h-9 w-full rounded border bg-background px-2"
                  value={normalizeTodoPriority(goal.priority)}
                  onChange={(e) => void update({ priority: e.target.value })}
                >
                  {todoPriorities.map((v) => (
                    <option key={v} value={v}>
                      {v.toUpperCase()}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1 text-xs">
                {t("folder")}
                <select
                  className="block h-9 w-full rounded border bg-background px-2"
                  value={goal.folderId ?? ""}
                  onChange={(e) =>
                    void update({
                      folderId: e.target.value ? Number(e.target.value) : null,
                    })
                  }
                >
                  <option value="">{t("noFolder")}</option>
                  {folders.map((f) => (
                    <option key={f.id} value={f.id}>
                      {f.name}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1 text-xs">
                {t("dueDate")}
                <input
                  type="date"
                  className="block h-9 w-full rounded border bg-background px-2"
                  value={goal.dueDate?.slice(0, 10) ?? ""}
                  onChange={(e) =>
                    void update({ dueDate: e.target.value || null })
                  }
                />
              </label>
              <label className="flex items-end gap-2 text-xs">
                <input
                  type="checkbox"
                  checked={goal.pinned}
                  onChange={(e) => void update({ pinned: e.target.checked })}
                />
                {t("pin")}
              </label>
              <label className="flex items-center gap-2 text-xs">
                <input
                  type="checkbox"
                  checked={focus}
                  onChange={onToggleFocus}
                />
                {t("focus")}
              </label>
              <div className="min-w-0">
                <div className="mb-1 text-xs">{t("tags")}</div>
                <div className="flex flex-wrap gap-1">
                  {goal.tags.map((v) => (
                    <button
                      type="button"
                      key={v}
                      className="rounded bg-muted px-2 py-1 text-xs"
                      onClick={() =>
                        void update({ tags: goal.tags.filter((x) => x !== v) })
                      }
                    >
                      {v} ×
                    </button>
                  ))}
                  <input
                    aria-label={t("addTag")}
                    className="h-7 min-w-24 flex-1 bg-transparent text-xs outline-none"
                    placeholder={t("addTag")}
                    value={tag}
                    onChange={(e) => setTag(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && tag.trim()) {
                        void update({ tags: [...goal.tags, tag.trim()] })
                        setTag("")
                      }
                    }}
                  />
                </div>
              </div>
            </div>
            <section className="space-y-2 rounded-lg border border-border bg-card p-3">
              <div className="flex items-center gap-2 text-sm font-semibold">
                <span>{t("sync")}</span>
                <input
                  aria-label={t("sync")}
                  type="checkbox"
                  checked={goal.mdSyncEnabled}
                  onChange={(e) =>
                    void update({ mdSyncEnabled: e.target.checked })
                  }
                />
              </div>
              <div className="flex flex-wrap gap-2">
                <TodoTextInput
                  key={`${goal.id}-sync-path`}
                  initial={goal.mdSyncPath ?? ""}
                  onCommit={(mdSyncPath) =>
                    void update({ mdSyncPath: mdSyncPath || null })
                  }
                  aria-label={t("syncPath")}
                  placeholder={t("pathHint")}
                  className="h-8 w-full rounded border bg-background px-2 text-xs"
                />
                <Button
                  size="sm"
                  variant="outline"
                  onClick={async () => {
                    const path = await pickTodoSyncPath(goal.title)
                    if (path)
                      void update({ mdSyncPath: path, mdSyncEnabled: true })
                    else toast.info(t("pathHint"))
                  }}
                >
                  {t("chooseFolder")}
                </Button>
                <Button
                  size="sm"
                  onClick={async () => {
                    if (!live()) return
                    try {
                      const updated = await todoSyncMarkdownNow(goal.id, {
                        mdSyncPath: goal.mdSyncPath,
                        ...(goal.writeVersion !== undefined && {
                          expectedVersion: goal.writeVersion,
                        }),
                      })
                      if (!live()) return
                      onChanged(updated)
                      announceTodoChanged({
                        source: "todo-page",
                        goal: updated,
                      })
                    } catch (error) {
                      if (!live()) return
                      if (isTodoVersionConflict(error)) {
                        toast.error(t("goalWriteConflict"))
                        void refresh()
                      } else toast.error(toErrorMessage(error))
                    }
                  }}
                >
                  {t("syncNow")}
                </Button>
                {policyEnabled && (
                  <>
                    <input
                      ref={markdownFile}
                      type="file"
                      hidden
                      accept=".md,.markdown,text/markdown"
                      onChange={(event) => {
                        const file = event.currentTarget.files?.[0]
                        event.currentTarget.value = ""
                        if (file) void reimportMarkdown(file)
                      }}
                    />
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={
                        importing || !Number.isSafeInteger(goal.writeVersion)
                      }
                      onClick={() => markdownFile.current?.click()}
                    >
                      {t("reimportMarkdown")}
                    </Button>
                  </>
                )}
              </div>
              {goal.mdLastSyncedAt && (
                <p className="text-xs text-muted-foreground">
                  {t("lastSynced")}:{" "}
                  {new Date(goal.mdLastSyncedAt).toLocaleString()}
                </p>
              )}
            </section>
            <fieldset className="grid gap-2 rounded border p-3 text-xs">
              <legend>{t("locks")}</legend>
              <p className="text-muted-foreground">{t("lockHint")}</p>
              {(
                [
                  ["title", "title"],
                  ["description_md", "description"],
                  ["subgoals_md", "subgoals"],
                  ["status", "status"],
                ] as const
              ).map(([field, label]) => (
                <label key={field} className="flex gap-2">
                  <input
                    type="checkbox"
                    checked={isLocked(field)}
                    onChange={() => toggleLock(field)}
                  />
                  {field === "title" ? titleLabel : t(label)}
                </label>
              ))}
            </fieldset>
            <label className="space-y-1 text-xs">
              {t("color")}
              <input
                type="color"
                className="block h-9"
                value={goal.color || "#3b82f6"}
                onChange={(e) => void update({ color: e.target.value })}
              />
            </label>
          </aside>
        </div>
        <TodoDispatchDialog
          goal={goal}
          subgoalIndex={dispatchIndex}
          subgoalId={dispatchSubgoalId}
          policyEnabled={policyEnabled}
          open={dispatch}
          onOpenChange={setDispatch}
          onGoalChanged={(updated) => {
            onChanged(updated)
            announceTodoChanged({ goal: updated, source: "todo-page" })
          }}
          onRefreshGoal={refresh}
        />
        <Dialog open={confirmDelete} onOpenChange={setConfirmDelete}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>{t("deleteConfirm")}</DialogTitle>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setConfirmDelete(false)}>
                {t("cancel")}
              </Button>
              <Button
                variant="destructive"
                onClick={async () => {
                  if (!live()) return
                  try {
                    await todoDeleteGoal(goal.id, goal.writeVersion)
                    if (!live()) return
                    announceTodoChanged({
                      source: "todo-page",
                      deletedGoalId: goal.id,
                    })
                    onDeleted(goal.id)
                    setConfirmDelete(false)
                  } catch (error) {
                    if (!live()) return
                    if (isTodoVersionConflict(error)) {
                      toast.error(t("goalWriteConflict"))
                      void refresh()
                    } else toast.error(toErrorMessage(error))
                  }
                }}
              >
                {t("confirm")}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </div>
    </section>
  )
}
