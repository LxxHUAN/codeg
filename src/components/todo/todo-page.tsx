"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { Plus, Upload } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { todoImportMarkdown, todoListGoals, todoUpdateGoal } from "@/lib/api"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import type { TodoGoalDetail as TodoGoalDetailModel } from "@/lib/types"
import { TODO_CONVERSATION_SYNC_EVENT } from "@/lib/types"
import { subscribe, onTransportReconnect } from "@/lib/platform"
import { TodoGoalList } from "./todo-goal-list"
import { TodoGoalDetail } from "./todo-goal-detail"
import { TodoNewGoalDialog } from "./todo-new-goal-dialog"
import {
  announceTodoChanged,
  TODO_CHANGED_EVENT,
  TODO_SELECT_GOAL_EVENT,
  consumePendingTodoGoalId,
  TODO_IMPORT_EVENT,
  TODO_NEW_EVENT,
} from "./todo-shared"

export function TodoPageTitle() {
  const t = useTranslations("Todo")
  return <>{t("title")}</>
}
export function TodoChromeActions({
  buttonClassName,
  iconClassName,
}: {
  buttonClassName: string
  iconClassName: string
}) {
  const t = useTranslations("Todo")
  return (
    <>
      <button
        type="button"
        className={buttonClassName}
        title={t("newGoal")}
        onClick={() => window.dispatchEvent(new Event(TODO_NEW_EVENT))}
      >
        <Plus className={iconClassName} />
      </button>
      <button
        type="button"
        className={buttonClassName}
        title={t("import")}
        onClick={() => window.dispatchEvent(new Event(TODO_IMPORT_EVENT))}
      >
        <Upload className={iconClassName} />
      </button>
    </>
  )
}

export function TodoPage() {
  const t = useTranslations("Todo")
  const folders = useAppWorkspaceStore((s) => s.allFolders)
  const [goals, setGoals] = useState<TodoGoalDetailModel[]>([])
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [newOpen, setNewOpen] = useState(false)
  const input = useRef<HTMLInputElement>(null)
  const reqGenRef = useRef(0)
  const refresh = useCallback(async () => {
    const generation = ++reqGenRef.current
    try {
      const list = await todoListGoals()
      if (generation !== reqGenRef.current) return
      setGoals(list)
      setSelectedId((current) =>
        current && list.some((g) => g.id === current)
          ? current
          : (list[0]?.id ?? null)
      )
    } catch (error) {
      if (generation === reqGenRef.current) toast.error(String(error))
    }
  }, [])
  useEffect(() => {
    let cancelled = false
    const pendingId = consumePendingTodoGoalId()
    const generation = ++reqGenRef.current
    void (async () => {
      try {
        const list = await todoListGoals()
        if (!cancelled && generation === reqGenRef.current) {
          setGoals(list)
          setSelectedId((current) =>
            pendingId && list.some((goal) => goal.id === pendingId)
              ? pendingId
              : current && list.some((g) => g.id === current)
                ? current
                : (list[0]?.id ?? null)
          )
        }
      } catch (error) {
        if (!cancelled && generation === reqGenRef.current)
          toast.error(String(error))
      }
    })()
    window.addEventListener(TODO_CHANGED_EVENT, refresh)
    const selectGoal = (event: Event) => {
      const id = (event as CustomEvent<string>).detail
      setSelectedId(id)
      consumePendingTodoGoalId()
      void refresh()
    }
    window.addEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
    let unsubscribe: (() => void) | undefined
    void subscribe(TODO_CONVERSATION_SYNC_EVENT, () => void refresh())
      .then((stop) => {
        if (cancelled) stop()
        else unsubscribe = stop
      })
      .catch(() => {})
    const stopReconnect = onTransportReconnect(() => void refresh())
    const newGoal = () => setNewOpen(true)
    const importGoal = () => input.current?.click()
    window.addEventListener(TODO_NEW_EVENT, newGoal)
    window.addEventListener(TODO_IMPORT_EVENT, importGoal)
    return () => {
      cancelled = true
      window.removeEventListener(TODO_CHANGED_EVENT, refresh)
      window.removeEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
      unsubscribe?.()
      stopReconnect?.()
      window.removeEventListener(TODO_NEW_EVENT, newGoal)
      window.removeEventListener(TODO_IMPORT_EVENT, importGoal)
    }
  }, [refresh])
  const importFile = async (file: File) => {
    try {
      const goal = await todoImportMarkdown({
        markdown: await file.text(),
        folderId: null,
        mdSyncPath: null,
      })
      setSelectedId(goal.id)
      announceTodoChanged()
    } catch (error) {
      toast.error(String(error))
    }
  }
  const selected = goals.find((g) => g.id === selectedId) ?? null
  return (
    <div className="flex h-full min-h-0 w-full overflow-hidden">
      <input
        ref={input}
        type="file"
        accept=".md,.markdown,text/markdown"
        className="hidden"
        onChange={(e) => {
          const file = e.target.files?.[0]
          if (file) void importFile(file)
          e.target.value = ""
        }}
      />
      <TodoGoalList
        goals={goals}
        selectedId={selectedId}
        folders={folders}
        onSelect={setSelectedId}
        onNew={() => setNewOpen(true)}
        onImport={() => input.current?.click()}
        onPin={async (goal) => {
          try {
            await todoUpdateGoal(goal.id, { pinned: !goal.pinned })
            announceTodoChanged()
          } catch (error) {
            toast.error(String(error))
          }
        }}
      />
      {selected ? (
        <TodoGoalDetail
          key={selected.id}
          goal={selected}
          folders={folders}
          onChanged={(goal) =>
            setGoals((list) => list.map((g) => (g.id === goal.id ? goal : g)))
          }
          onDeleted={(id) => {
            setGoals((list) => list.filter((g) => g.id !== id))
            setSelectedId(null)
          }}
        />
      ) : (
        <div className="flex flex-1 items-center justify-center text-sm text-muted-foreground">
          {goals.length ? t("noGoalSelected") : t("noGoals")}
        </div>
      )}
      <TodoNewGoalDialog
        open={newOpen}
        onOpenChange={setNewOpen}
        folders={folders}
        onCreated={(goal) => {
          setSelectedId(goal.id)
          announceTodoChanged()
        }}
      />
    </div>
  )
}
