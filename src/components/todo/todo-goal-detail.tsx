"use client"

import { useState } from "react"
import ReactMarkdown from "react-markdown"
import remarkGfm from "remark-gfm"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { LockKeyhole, LockKeyholeOpen } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  todoDeleteGoal,
  todoExportMarkdown,
  todoSyncMarkdownNow,
  todoUpdateGoal,
} from "@/lib/api"
import { saveTextFile } from "@/lib/save-file"
import type {
  FolderDetail,
  TodoGoalDetail,
  UpdateTodoGoalRequest,
} from "@/lib/types"
import { buildGoalExportFilename } from "./todo-markdown"
import { announceTodoChanged, pickTodoSyncPath } from "./todo-shared"
import { TodoTextInput, TodoTextarea } from "./todo-field"
import { TodoSubgoalsSection } from "./todo-subgoals-section"
import { TodoAttachmentsSection } from "./todo-attachments-section"
import { TodoDispatchDialog } from "./todo-dispatch-dialog"

export function TodoGoalDetail({
  goal,
  folders,
  onChanged,
  onDeleted,
}: {
  goal: TodoGoalDetail
  folders: FolderDetail[]
  onChanged: (goal: TodoGoalDetail) => void
  onDeleted: (id: string) => void
}) {
  const t = useTranslations("Todo")
  const [preview, setPreview] = useState(false)
  const [dispatch, setDispatch] = useState(false)
  const [dispatchIndex, setDispatchIndex] = useState<number | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [tag, setTag] = useState("")
  const update = async (part: UpdateTodoGoalRequest) => {
    try {
      const next = await todoUpdateGoal(goal.id, part)
      onChanged(next)
      announceTodoChanged()
    } catch (error) {
      toast.error(String(error))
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
  const lockButton = (field: string) => (
    <button
      type="button"
      title={t(isLocked(field) ? "sessionUnlockField" : "sessionLockField")}
      aria-label={t(
        isLocked(field) ? "sessionUnlockField" : "sessionLockField"
      )}
      onClick={() => toggleLock(field)}
      className="rounded p-1 text-muted-foreground hover:bg-muted hover:text-foreground"
    >
      {isLocked(field) ? (
        <LockKeyhole className="size-4" />
      ) : (
        <LockKeyholeOpen className="size-4" />
      )}
    </button>
  )
  const refresh = async () => {
    try {
      const { todoGetGoal } = await import("@/lib/api")
      onChanged(await todoGetGoal(goal.id))
    } catch (error) {
      toast.error(String(error))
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
    <div className="h-full min-w-0 flex-1 overflow-y-auto p-4">
      <div className="mx-auto max-w-4xl space-y-4">
        <div className="flex flex-wrap items-center gap-2">
          <TodoTextInput
            key={`${goal.id}-title`}
            initial={goal.title}
            onCommit={(title) => void update({ title })}
            aria-label={t("title")}
            className="min-w-40 flex-1 bg-transparent text-xl font-semibold outline-none"
          />
          {lockButton("title")}
          <span className="rounded bg-muted px-2 py-1 text-xs text-muted-foreground">
            {t(
              goal.origin === "agent"
                ? "sessionOriginAgentAuto"
                : goal.origin === "system"
                  ? "sessionOriginSystemFallback"
                  : "sessionOriginManual"
            )}
          </span>
          {(goal.linkedConversationIds?.length ?? 0) > 0 && (
            <span className="rounded bg-muted px-2 py-1 text-xs text-muted-foreground">
              {t("sessionLinkedCount", {
                count: goal.linkedConversationIds?.length ?? 0,
              })}
            </span>
          )}
          <Button
            size="sm"
            onClick={() => {
              setDispatchIndex(null)
              setDispatch(true)
            }}
          >
            {t("dispatch")}
          </Button>
          <Button size="sm" variant="outline" onClick={() => void exportMd()}>
            {t("export")}
          </Button>
          <Button
            size="sm"
            variant="destructive"
            onClick={() => setConfirmDelete(true)}
          >
            {t("delete")}
          </Button>
        </div>
        <div className="grid gap-3 rounded-lg border border-border bg-card p-3 sm:grid-cols-3">
          <label className="space-y-1 text-xs">
            {t("status")}
            <select
              className="block h-9 w-full rounded border bg-background px-2"
              value={goal.status}
              onChange={(e) => void update({ status: e.target.value })}
            >
              {(["planning", "active", "done", "archived"] as const).map(
                (v) => (
                  <option key={v} value={v}>
                    {t(
                      v === "planning"
                        ? "notStarted"
                        : v === "active"
                          ? "inProgress"
                          : v
                    )}
                  </option>
                )
              )}
            </select>
          </label>
          <label className="space-y-1 text-xs">
            {t("priority")}
            <select
              className="block h-9 w-full rounded border bg-background px-2"
              value={goal.priority}
              onChange={(e) => void update({ priority: e.target.value })}
            >
              {(["p0", "p1", "p2", "p3"].includes(goal.priority)
                ? ["p0", "p1", "p2", "p3"]
                : ["p0", "p1", "p2", "p3", goal.priority]
              ).map((v) => (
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
              onChange={(e) => void update({ dueDate: e.target.value || null })}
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
          <label className="space-y-1 text-xs">
            {t("color")}
            <input
              type="color"
              className="block h-9"
              value={goal.color || "#3b82f6"}
              onChange={(e) => void update({ color: e.target.value })}
            />
          </label>
          <div className="sm:col-span-3">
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
              onChange={(e) => void update({ mdSyncEnabled: e.target.checked })}
            />
          </div>
          <div className="flex gap-2">
            <TodoTextInput
              key={`${goal.id}-sync-path`}
              initial={goal.mdSyncPath ?? ""}
              onCommit={(mdSyncPath) =>
                void update({ mdSyncPath: mdSyncPath || null })
              }
              aria-label={t("syncPath")}
              placeholder={t("pathHint")}
              className="min-w-0 flex-1 rounded border bg-background px-2 text-xs"
            />
            <Button
              size="sm"
              variant="outline"
              onClick={async () => {
                const path = await pickTodoSyncPath(goal.title)
                if (path) void update({ mdSyncPath: path, mdSyncEnabled: true })
                else toast.info(t("pathHint"))
              }}
            >
              {t("chooseFolder")}
            </Button>
            <Button
              size="sm"
              onClick={async () => {
                try {
                  onChanged(
                    await todoSyncMarkdownNow(goal.id, {
                      mdSyncPath: goal.mdSyncPath,
                    })
                  )
                  announceTodoChanged()
                } catch (error) {
                  toast.error(String(error))
                }
              }}
            >
              {t("syncNow")}
            </Button>
          </div>
          {goal.mdLastSyncedAt && (
            <p className="text-xs text-muted-foreground">
              {t("lastSynced")}:{" "}
              {new Date(goal.mdLastSyncedAt).toLocaleString()}
            </p>
          )}
        </section>
        <section className="rounded-lg border border-border bg-card p-3">
          <div className="mb-2 flex justify-between">
            <div className="flex items-center gap-1">
              <h3 className="text-sm font-semibold">{t("description")}</h3>
              {lockButton("description_md")}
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
              <ReactMarkdown remarkPlugins={[remarkGfm]}>
                {goal.descriptionMd}
              </ReactMarkdown>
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
          onSave={(subgoalsMd) => void update({ subgoalsMd })}
          onDispatch={(idx) => {
            setDispatchIndex(idx)
            setDispatch(true)
          }}
        />
        <TodoAttachmentsSection
          goalId={goal.id}
          attachments={goal.attachments}
          onChanged={() => void refresh()}
        />
        <TodoDispatchDialog
          goal={goal}
          subgoalIndex={dispatchIndex}
          open={dispatch}
          onOpenChange={setDispatch}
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
                  try {
                    await todoDeleteGoal(goal.id)
                    announceTodoChanged()
                    onDeleted(goal.id)
                    setConfirmDelete(false)
                  } catch (error) {
                    toast.error(String(error))
                  }
                }}
              >
                {t("confirm")}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </div>
    </div>
  )
}
