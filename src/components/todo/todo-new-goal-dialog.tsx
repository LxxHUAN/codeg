"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog"
import type {
  CreateTodoGoalRequest,
  FolderDetail,
  TodoGoalDetail,
} from "@/lib/types"
import { todoCreateGoal } from "@/lib/api"
import { pickTodoSyncPath } from "./todo-shared"

export function TodoNewGoalDialog({
  open,
  onOpenChange,
  folders,
  onCreated,
  defaults,
}: {
  defaults?: Partial<CreateTodoGoalRequest>
  open: boolean
  onOpenChange: (open: boolean) => void
  folders: FolderDetail[]
  onCreated: (goal: TodoGoalDetail) => void
}) {
  const t = useTranslations("Todo")
  const titleLabel = useTranslations("Tasks")("titleLabel")
  const [draft, setDraft] = useState<CreateTodoGoalRequest>({
    title: "",
    priority: "p2",
    descriptionMd: "",
    subgoalsMd: "",
    tags: [],
    ...defaults,
  })
  const [tags, setTags] = useState("")
  const [busy, setBusy] = useState(false)
  const update = (part: Partial<CreateTodoGoalRequest>) =>
    setDraft((current) => ({ ...current, ...part }))
  const submit = async () => {
    if (!draft.title.trim()) return
    setBusy(true)
    try {
      const goal = await todoCreateGoal({
        ...draft,
        title: draft.title.trim(),
        tags: tags
          .split(",")
          .map((v) => v.trim())
          .filter(Boolean),
        mdSyncEnabled: Boolean(draft.mdSyncPath),
      })
      onCreated(goal)
      onOpenChange(false)
      setDraft({
        title: "",
        priority: "p2",
        descriptionMd: "",
        subgoalsMd: "",
        tags: [],
        ...defaults,
      })
      setTags("")
    } catch (error) {
      toast.error(String(error))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] max-w-xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t("newGoal")}</DialogTitle>
        </DialogHeader>
        <div className="space-y-3 text-sm">
          <label className="block space-y-1">
            {titleLabel}
            <Input
              autoFocus
              value={draft.title}
              onChange={(e) => update({ title: e.target.value })}
            />
          </label>
          <div className="grid grid-cols-2 gap-3">
            <label className="space-y-1">
              {t("priority")}
              <select
                className="h-9 w-full rounded-md border border-border bg-background px-2"
                value={draft.priority ?? "p2"}
                onChange={(e) => update({ priority: e.target.value })}
              >
                {["p0", "p1", "p2", "p3"].map((p) => (
                  <option key={p} value={p}>
                    {p.toUpperCase()}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              {t("folder")}
              <select
                className="h-9 w-full rounded-md border border-border bg-background px-2"
                value={draft.folderId ?? ""}
                onChange={(e) =>
                  update({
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
          </div>
          <label className="block space-y-1">
            {t("tags")}
            <Input
              value={tags}
              onChange={(e) => setTags(e.target.value)}
              placeholder="tag1, tag2"
            />
          </label>
          <label className="block space-y-1">
            {t("description")}
            <textarea
              className="min-h-20 w-full rounded-md border border-border bg-background p-2"
              value={draft.descriptionMd ?? ""}
              onChange={(e) => update({ descriptionMd: e.target.value })}
            />
          </label>
          <label className="block space-y-1">
            {t("subgoals")}
            <textarea
              className="min-h-24 w-full rounded-md border border-border bg-background p-2 font-mono text-xs"
              value={draft.subgoalsMd ?? ""}
              onChange={(e) => update({ subgoalsMd: e.target.value })}
              placeholder="- [ ] …"
            />
          </label>
          <label className="block space-y-1">
            {t("syncPath")}
            <div className="flex gap-2">
              <Input
                value={draft.mdSyncPath ?? ""}
                onChange={(e) => update({ mdSyncPath: e.target.value || null })}
                placeholder={t("pathHint")}
              />
              <Button
                type="button"
                variant="outline"
                onClick={async () => {
                  const path = await pickTodoSyncPath(draft.title)
                  if (path) update({ mdSyncPath: path })
                }}
              >
                {t("chooseFolder")}
              </Button>
            </div>
          </label>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            {t("cancel")}
          </Button>
          <Button disabled={!draft.title.trim() || busy} onClick={submit}>
            {t("create")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
