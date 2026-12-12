"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog"
import { assistantList, personalAgentSend, workTaskCreate } from "@/lib/api"
import { useTabActions } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  buildNewConversationDraftStorageKey,
  saveMessageInputDraft,
} from "@/lib/message-input-draft"
import type { AssistantInfo, TodoGoalDetail, WorkTaskDraft } from "@/lib/types"
import {
  buildDispatchPrompt,
  collectLegacyDispatchSubtree,
  stripTodoPromptComments,
} from "./todo-markdown"
import { TodoVersionedDispatch } from "./todo-versioned-dispatch"

type DispatchProps = {
  goal: TodoGoalDetail
  subgoalIndex: number | null
  subgoalId?: string | null
  policyEnabled?: boolean
  open: boolean
  onOpenChange: (open: boolean) => void
  onGoalChanged: (goal: TodoGoalDetail) => void
  onRefreshGoal: () => Promise<void>
}

export function TodoDispatchDialog({
  goal,
  subgoalIndex,
  subgoalId,
  policyEnabled = false,
  open,
  onOpenChange,
  onGoalChanged,
  onRefreshGoal,
}: DispatchProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open &&
        (policyEnabled ? (
          <TodoVersionedDispatch
            key={`${goal.id}-${subgoalId ?? "goal"}`}
            goal={goal}
            subgoalId={subgoalId ?? null}
            subgoalIndex={subgoalIndex}
            onClose={() => onOpenChange(false)}
            onGoalChanged={onGoalChanged}
            onRefreshGoal={onRefreshGoal}
          />
        ) : (
          <TodoDispatchDialogBody
            key={`${goal.id}-${subgoalIndex ?? "goal"}`}
            goal={goal}
            subgoalIndex={subgoalIndex}
            onOpenChange={onOpenChange}
          />
        ))}
    </Dialog>
  )
}

function TodoDispatchDialogBody({
  goal,
  subgoalIndex,
  onOpenChange,
}: Pick<DispatchProps, "goal" | "subgoalIndex" | "onOpenChange">) {
  const t = useTranslations("Todo")
  const { setRoute, openConversations } = useWorkbenchRoute()
  const { openNewConversationTab, openChatModeTab } = useTabActions()
  const folders = useAppWorkspaceStore((s) => s.allFolders)
  const [assistants, setAssistants] = useState<AssistantInfo[]>([])
  const [channel, setChannel] = useState<
    "tasks" | "assistant" | "conversation"
  >("tasks")
  const [folderId, setFolderId] = useState<number | null>(
    goal.folderId ?? folders[0]?.id ?? null
  )
  const [botId, setBotId] = useState<number | null>(null)
  const [scope, setScope] = useState<"incomplete" | "all">("incomplete")
  const [attachmentIds, setAttachmentIds] = useState<string[]>(() =>
    goal.attachments.filter((a) => a.includeInDispatch).map((a) => a.id)
  )
  const [prompt, setPrompt] = useState(() =>
    buildDispatchPrompt(goal, {
      scope: subgoalIndex == null ? "incomplete" : "subtree",
      subgoalIndex: subgoalIndex ?? undefined,
      attachmentIds: goal.attachments
        .filter((a) => a.includeInDispatch)
        .map((a) => a.id),
    })
  )
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    let cancelled = false
    void assistantList()
      .then((list) => {
        if (!cancelled) {
          setAssistants(list.filter((a) => a.enabled))
          setBotId(list.find((a) => a.enabled)?.id ?? null)
        }
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])
  const changeScope = (next: "incomplete" | "all") => {
    setScope(next)
    setPrompt(buildDispatchPrompt(goal, { scope: next, attachmentIds }))
  }
  const changeAttachments = (ids: string[]) => {
    setAttachmentIds(ids)
    setPrompt(
      buildDispatchPrompt(goal, {
        scope: subgoalIndex == null ? scope : "subtree",
        subgoalIndex: subgoalIndex ?? undefined,
        attachmentIds: ids,
      })
    )
  }
  const submit = async () => {
    const message = stripTodoPromptComments(prompt)
    if (!message.trim()) return
    setBusy(true)
    try {
      if (channel === "tasks") {
        if (folderId == null) return
        const subgoal =
          subgoalIndex == null
            ? null
            : collectLegacyDispatchSubtree(goal.subgoalsMd, subgoalIndex)[0]
        const title = subgoal?.kind === "task" ? subgoal.text : goal.title
        const draft: WorkTaskDraft = {
          folder_id: folderId,
          title: stripTodoPromptComments(title),
          config: {
            prompt_blocks: [{ type: "text", text: message }],
            display_text: message,
            config_values: {},
          },
        }
        await workTaskCreate(draft)
        setRoute("tasks")
      } else if (channel === "assistant") {
        if (botId == null) return
        await personalAgentSend(message, null, null, botId)
        setRoute("personalAgent")
      } else {
        const folder = folders.find((f) => f.id === folderId)
        const opened = folder
          ? openNewConversationTab(folder.id, folder.path)
          : openChatModeTab()
        saveMessageInputDraft(
          buildNewConversationDraftStorageKey(opened.tabId),
          message
        )
        openConversations()
      }
      toast.success(t("dispatch"))
      onOpenChange(false)
    } catch (error) {
      toast.error(String(error))
    } finally {
      setBusy(false)
    }
  }
  return (
    <DialogContent className="max-h-[85vh] max-w-2xl overflow-y-auto">
      <DialogHeader>
        <DialogTitle>
          {subgoalIndex == null ? t("dispatchGoal") : t("dispatchSubgoal")}
        </DialogTitle>
      </DialogHeader>
      <div className="space-y-3 text-sm">
        {subgoalIndex == null && (
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={scope === "incomplete"}
              onChange={(e) =>
                changeScope(e.target.checked ? "incomplete" : "all")
              }
            />
            {t("incompleteOnly")}
          </label>
        )}
        <div className="flex flex-wrap gap-2">
          {goal.attachments.map((a) => (
            <label
              key={a.id}
              className="flex items-center gap-1 rounded border p-1 text-xs"
            >
              <input
                type="checkbox"
                checked={attachmentIds.includes(a.id)}
                onChange={(e) =>
                  changeAttachments(
                    e.target.checked
                      ? [...attachmentIds, a.id]
                      : attachmentIds.filter((id) => id !== a.id)
                  )
                }
              />
              {a.displayName}
            </label>
          ))}
        </div>
        <textarea
          aria-label={t("prompt")}
          className="min-h-48 w-full rounded border bg-background p-2 font-mono text-xs"
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
        />
        <div className="flex flex-wrap gap-2">
          {(["tasks", "assistant", "conversation"] as const).map((v) => (
            <label key={v} className="flex items-center gap-1">
              <input
                type="radio"
                checked={channel === v}
                onChange={() => setChannel(v)}
              />
              {t(v === "tasks" ? "taskBoard" : v)}
            </label>
          ))}
        </div>
        {channel !== "assistant" && (
          <select
            aria-label={t("targetFolder")}
            className="h-9 w-full rounded border bg-background px-2"
            value={folderId ?? ""}
            onChange={(e) =>
              setFolderId(e.target.value ? Number(e.target.value) : null)
            }
          >
            <option value="">{t("noFolder")}</option>
            {folders.map((f) => (
              <option key={f.id} value={f.id}>
                {f.name}
              </option>
            ))}
          </select>
        )}
        {channel === "assistant" && (
          <select
            aria-label={t("targetAssistant")}
            className="h-9 w-full rounded border bg-background px-2"
            value={botId ?? ""}
            onChange={(e) => setBotId(Number(e.target.value))}
          >
            {assistants.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name}
              </option>
            ))}
          </select>
        )}
      </div>
      <DialogFooter>
        <Button variant="outline" onClick={() => onOpenChange(false)}>
          {t("cancel")}
        </Button>
        <Button
          disabled={
            busy ||
            !prompt.trim() ||
            (channel === "assistant" && botId == null) ||
            (channel === "tasks" && folderId == null)
          }
          onClick={() => void submit()}
        >
          {t("dispatch")}
        </Button>
      </DialogFooter>
    </DialogContent>
  )
}
