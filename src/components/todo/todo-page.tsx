"use client"

import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react"
import {
  Plus,
  Upload,
  PanelLeft,
  List,
  Columns3,
  Inbox,
  Crosshair,
  Star,
  Folder,
  CircleDot,
  Layers,
  Keyboard,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  todoAssignGoals,
  todoImportMarkdown,
  todoSetPolicyV2,
  todoUpdateGoal,
} from "@/lib/api"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import type {
  TodoGoalDetail as TodoGoalDetailModel,
  TodoConversationTurnEventItem,
  UpdateTodoGoalRequest,
} from "@/lib/types"
import { useTodoGoalSync } from "./use-todo-goal-sync"
import { useTodoTriageEvents } from "./use-todo-triage-events"
import { useTodoPolicyRelease } from "./use-todo-policy-release"
import { isTodoVersionConflict, toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import { Button } from "@/components/ui/button"
import {
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { TodoTriageView, isPendingTurn } from "./todo-triage-view"
import { TodoGoalList } from "./todo-goal-list"
import { TodoGoalDetail } from "./todo-goal-detail"
import { TodoNewGoalDialog } from "./todo-new-goal-dialog"
import {
  listenForTodoChromeActions,
  TODO_MARKDOWN_ACCEPT,
  type TodoChromeAction,
} from "./todo-chrome-action"
import {
  announceTodoChanged,
  loadReviewedTurnEvents,
  saveReviewedTurnEvents,
  turnEventReviewSignature,
  loadTodoFocusIds,
  saveTodoFocusIds,
  nextTodoValue,
  todoStatuses,
  todoPriorities,
  normalizeTodoPriority,
  TODO_SELECT_GOAL_EVENT,
  consumePendingTodoGoalId,
} from "./todo-shared"

type View =
  | "triage"
  | "all"
  | "active"
  | "focus"
  | "pinned"
  | "unassigned"
  | number

export function TodoPage() {
  const t = useTranslations("Todo")
  const backend = getActiveTransportGeneration()
  const unsaved = useTranslations("AcpAgentSettings.multiAgent")
  const folders = useAppWorkspaceStore((s) => s.allFolders)
  const [goals, setGoals] = useState<TodoGoalDetailModel[]>([])
  const {
    events,
    eventsVersion,
    hasMoreEvents,
    loadingEvents,
    refreshEvents,
    loadMoreEvents,
    resetEvents,
  } = useTodoTriageEvents()
  const [reviewed, setReviewed] = useState(loadReviewedTurnEvents)
  const [focusIds, setFocusIds] = useState(loadTodoFocusIds)
  const [view, setView] = useState<View>("all")
  const [board, setBoard] = useState(false)
  const [sidebar, setSidebar] = useState(true)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [focusedId, setFocusedId] = useState<string | null>(null)
  const [newDefaults, setNewDefaults] = useState<UpdateTodoGoalRequest | null>(
    null
  )
  const [newOpen, setNewOpen] = useState(false)
  const [commands, setCommands] = useState(false)
  const [help, setHelp] = useState(false)
  const [changingRelease, setChangingRelease] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const dirtyGoal = useRef<string | null>(null)
  const deferredRefresh = useRef(false)
  const initial = useRef(true)
  const pendingId = useRef<string | null>(null)
  const select = (id: string | null) => {
    if (dirtyGoal.current && dirtyGoal.current !== id) {
      toast.info(unsaved("unsavedChanges"))
      return false
    }
    initial.current = false
    pendingId.current = null
    setSelectedId(id)
    if (id) setFocusedId(id)
    return true
  }
  const navigate = (next: View) => {
    if (next === view || !select(null)) return
    setView(next)
    setFocusedId(null)
  }
  const onList = useCallback(
    (list: TodoGoalDetailModel[], backendChanged?: boolean) => {
      if (backendChanged) {
        dirtyGoal.current = null
        deferredRefresh.current = false
        pendingId.current = null
        initial.current = true
        resetEvents()
        setSelectedId(null)
        setFocusedId(null)
        setNewOpen(false)
        setNewDefaults(null)
        setGoals([])
        return
      }
      if (dirtyGoal.current && !list.some((g) => g.id === dirtyGoal.current)) {
        deferredRefresh.current = true
        return
      }
      setGoals(list)
      const preferred = pendingId.current
      const autoOpen = initial.current
      initial.current = false
      pendingId.current = null
      setSelectedId((current) => {
        if (preferred && list.some((g) => g.id === preferred)) return preferred
        if (current && list.some((g) => g.id === current)) return current
        return autoOpen || current ? (list[0]?.id ?? null) : null
      })
    },
    [resetEvents]
  )
  const onGoal = useCallback((goal: TodoGoalDetailModel) => {
    setGoals((list) =>
      list.some((g) => g.id === goal.id)
        ? list.map((g) => (g.id === goal.id ? goal : g))
        : [...list, goal]
    )
  }, [])
  const { refresh, changed, removed } = useTodoGoalSync(
    "todo-page",
    onList,
    onGoal,
    refreshEvents
  )
  const { release, setRelease } = useTodoPolicyRelease()
  const policyEnabled = release?.enabled === true
  const onDirtyChange = useCallback(
    (dirty: boolean) => {
      dirtyGoal.current = dirty ? selectedId : null
      if (!dirty && deferredRefresh.current) {
        deferredRefresh.current = false
        void refresh()
      }
    },
    [selectedId, refresh]
  )
  const openExternal = useEffectEvent((id: string) => {
    if (select(id)) {
      setView("all")
      pendingId.current = id
    }
    void refresh()
  })
  const openNew = (defaults: UpdateTodoGoalRequest = {}) => {
    setNewOpen(true)
    setNewDefaults({
      ...(typeof view === "number" && { folderId: view }),
      ...(view === "active" && { status: "active" }),
      ...(view === "pinned" && { pinned: true }),
      ...defaults,
    })
  }
  useEffect(() => {
    pendingId.current = consumePendingTodoGoalId() ?? pendingId.current
    const selectGoal = (e: Event) => {
      consumePendingTodoGoalId()
      openExternal((e as CustomEvent<string>).detail)
    }
    const storage = (e: StorageEvent) => {
      if (!e.key || e.key === "codeg:todo:focus-ids")
        setFocusIds(loadTodoFocusIds())
      if (!e.key || e.key === "codeg:todo:reviewed-events")
        setReviewed(loadReviewedTurnEvents())
    }
    window.addEventListener("storage", storage)
    window.addEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
    return () => {
      window.removeEventListener("storage", storage)
      window.removeEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
    }
  }, [])

  const update = async (
    goal: TodoGoalDetailModel,
    patch: UpdateTodoGoalRequest
  ) => {
    if (backend !== getActiveTransportGeneration()) return
    try {
      const updated = await todoUpdateGoal(goal.id, {
        ...patch,
        ...(goal.writeVersion !== undefined && {
          expectedVersion: goal.writeVersion,
        }),
      })
      if (backend !== getActiveTransportGeneration()) return
      changed(updated)
      announceTodoChanged({ source: "todo-page", goal: updated })
    } catch (error) {
      if (backend !== getActiveTransportGeneration()) return
      if (isTodoVersionConflict(error)) {
        toast.error(t("goalWriteConflict"))
        void refresh()
      } else toast.error(toErrorMessage(error))
    }
  }
  const toggleFocus = (id: string) => {
    const ids = loadTodoFocusIds()
    const next = ids.includes(id) ? ids.filter((v) => v !== id) : [...ids, id]
    saveTodoFocusIds(next)
    setFocusIds(next)
  }
  const approve = (ev: TodoConversationTurnEventItem) => {
    const next = {
      ...loadReviewedTurnEvents(),
      [ev.id]: turnEventReviewSignature(ev),
    }
    saveReviewedTurnEvents(next)
    setReviewed(next)
  }
  const importFile = async (file: File) => {
    try {
      const markdown = await file.text()
      if (backend !== getActiveTransportGeneration()) return
      const goal = await todoImportMarkdown({
        markdown,
        folderId: typeof view === "number" ? view : null,
        mdSyncPath: null,
      })
      if (backend !== getActiveTransportGeneration()) return
      select(goal.id)
      announceTodoChanged()
    } catch (error) {
      toast.error(String(error))
    }
  }
  const handleChromeAction = useEffectEvent((action: TodoChromeAction) => {
    if (action.type === "new") openNew()
    else void importFile(action.file)
  })
  useEffect(
    () => listenForTodoChromeActions((action) => handleChromeAction(action)),
    []
  )

  const pending = new Map<string, number>()
  let unread = 0
  for (const ev of events) {
    if (!isPendingTurn(ev, reviewed)) continue
    unread++
    for (const id of new Set([ev.goalId, ...ev.ops.map((op) => op.goalId)])) {
      if (id) pending.set(id, (pending.get(id) ?? 0) + 1)
    }
  }
  const projects = new Map(
    (policyEnabled ? folders.filter((f) => f.kind === "regular") : folders).map(
      (f) => [f.id, f.name]
    )
  )
  if (!policyEnabled) {
    for (const g of goals)
      if (g.folderId !== null && !projects.has(g.folderId))
        projects.set(g.folderId, g.folderName || "#" + g.folderId)
  }
  const unassigned = policyEnabled
    ? goals.filter(
        (goal) => goal.folderId === null || !projects.has(goal.folderId)
      )
    : []
  const currentView = view === "unassigned" && !policyEnabled ? "all" : view
  const projectFolders = Array.from(projects, ([id, name]) => ({ id, name }))
  const navigation = [
    { id: "triage", label: t("triage"), icon: Inbox },
    { id: "all", label: t("all"), icon: Layers },
    { id: "active", label: t("inProgress"), icon: CircleDot },
    { id: "focus", label: t("focus"), icon: Crosshair },
    { id: "pinned", label: t("pinned"), icon: Star },
    ...(policyEnabled
      ? [{ id: "unassigned" as const, label: t("unassigned"), icon: Inbox }]
      : []),
    ...Array.from(projects, ([id, label]) => ({ id, label, icon: Folder })),
  ] as const
  const scoped =
    currentView === "unassigned"
      ? unassigned
      : goals.filter((g) =>
          view === "active"
            ? g.status === "active"
            : view === "focus"
              ? focusIds.includes(g.id)
              : view === "pinned"
                ? g.pinned
                : typeof view === "number"
                  ? g.folderId === view
                  : true
        )
  const assign = async (goalIds: string[], folderId: number) => {
    try {
      const updated = await todoAssignGoals({ goalIds, folderId })
      if (backend !== getActiveTransportGeneration()) return false
      updated.forEach(changed)
      announceTodoChanged({ source: "todo-page" })
      if (selectedId && goalIds.includes(selectedId)) select(null)
      toast.success(t("assignedGoals", { count: updated.length }))
      return true
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
      return false
    }
  }
  const changeRelease = async () => {
    if (release == null || changingRelease) return
    setChangingRelease(true)
    try {
      const updated = await todoSetPolicyV2(!release.enabled)
      if (backend !== getActiveTransportGeneration()) return
      setRelease(updated)
      if (!updated.enabled && view === "unassigned") navigate("all")
      announceTodoChanged()
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    } finally {
      setChangingRelease(false)
    }
  }
  const selected = goals.find((g) => g.id === selectedId)
  const toggleBoard = () => {
    if (view !== "triage") setBoard((b) => !b)
  }
  const keyboard = useEffectEvent((e: KeyboardEvent) => {
    if (e.isComposing) return
    const k = e.key.toLowerCase()
    const editing =
      'input,textarea,select,[contenteditable]:not([contenteditable="false"])'
    const focusedEditor = document.activeElement?.closest(editing)
    const overlay = document.querySelector(
      '[role="dialog"]:not([data-state="closed"]), [role="alertdialog"]:not([data-state="closed"]), [data-radix-popper-content-wrapper]'
    )
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && k === "k") {
      e.preventDefault()
      e.stopPropagation()
      e.stopImmediatePropagation()
      if (
        !commands &&
        (overlay ||
          focusedEditor?.closest('[role="dialog"],[role="alertdialog"]'))
      )
        return
      if (!e.repeat) setCommands((v) => !v)
      return
    }
    if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || overlay)
      return
    if (
      (e.target instanceof Element && e.target.closest(editing)) ||
      focusedEditor
    )
      return
    if (k === "c") openNew()
    else if (k === "?") setHelp(true)
    else if (k === "escape" && selected) select(null)
    else if (view === "triage") return
    else if (k === "b") toggleBoard()
    else if (k === "/")
      root.current
        ?.querySelector<HTMLInputElement>("[data-todo-search]")
        ?.focus()
    else {
      const rowSelector = "[data-goal-row],[data-goal-card]"
      if (
        ["enter", " ", "j", "k", "arrowdown", "arrowup"].includes(k) &&
        [document.activeElement, e.target].some(
          (el) =>
            el instanceof Element &&
            el !== document.body &&
            !el.closest(rowSelector)
        )
      )
        return
      const rows = Array.from(
        root.current?.querySelectorAll<HTMLElement>(rowSelector) ?? []
      )
      const ids = rows.map(
        (row) => row.dataset.goalRow ?? row.dataset.goalCard!
      )
      const index = ids.indexOf(focusedId ?? selectedId ?? "")
      if (["j", "k", "arrowdown", "arrowup"].includes(k)) {
        const down = k === "j" || k === "arrowdown"
        const next =
          index < 0
            ? down
              ? 0
              : rows.length - 1
            : Math.max(0, Math.min(rows.length - 1, index + (down ? 1 : -1)))
        if (!rows[next]) return
        rows[next]
          .querySelector<HTMLButtonElement>("[data-goal-open]")
          ?.focus({ preventScroll: true })
        setFocusedId(ids[next])
        rows[next].scrollIntoView?.({ block: "nearest", inline: "nearest" })
      } else {
        const goal = goals.find((g) => g.id === ids[index])
        if (!goal) return
        if (k === "enter" || k === " ") {
          if (
            e.target instanceof Element &&
            e.target.closest("button,a") &&
            !e.target.closest("[data-goal-open]")
          )
            return
          select(selectedId === goal.id ? null : goal.id)
        } else if (k === "s")
          void update(goal, {
            status: nextTodoValue(todoStatuses, goal.status),
          })
        else if (k === "p")
          void update(goal, {
            priority: nextTodoValue(
              todoPriorities,
              normalizeTodoPriority(goal.priority)
            ),
          })
        else return
      }
    }
    e.preventDefault()
    e.stopPropagation()
  })
  useEffect(() => {
    const handler = (e: KeyboardEvent) => keyboard(e)
    window.addEventListener("keydown", handler, { capture: true })
    return () => window.removeEventListener("keydown", handler, true)
  }, [])
  const shortcuts = [
    ["C", t("newGoal")],
    ["B", t(board ? "list" : "board")],
    ["J / K · ↓ / ↑", t("moveFocus")],
    ["Enter / Space", t("openFull")],
    ["S", t("status")],
    ["P", t("priority")],
    ["/", t("search")],
    ["Esc", t("closeDetail")],
    ["Ctrl / ⌘ K", t("commands")],
    ["?", t("shortcuts")],
  ]
  const commandItems = [
    "newGoal",
    "triage",
    board ? "list" : "board",
    "import",
    "shortcuts",
  ] as const
  const runCommand = (command: (typeof commandItems)[number]) => {
    setCommands(false)
    switch (command) {
      case "newGoal":
        return openNew()
      case "triage":
        return navigate("triage")
      case "import":
        return input.current?.click()
      case "shortcuts":
        return setHelp(true)
      case "board":
      case "list":
        if (view === "triage") {
          if (!select(null)) return
          setView("all")
        }
        setBoard(command === "board")
    }
  }
  return (
    <div
      ref={root}
      className="@container/workbench flex h-full min-h-0 w-full flex-col overflow-hidden"
    >
      <input
        ref={input}
        type="file"
        className="hidden"
        accept={TODO_MARKDOWN_ACCEPT}
        onChange={(e) => {
          const file = e.target.files?.[0]
          if (file) void importFile(file)
          e.target.value = ""
        }}
      />
      <header className="flex flex-wrap items-center gap-1.5 border-b px-3 py-2">
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("sidebar")}
          aria-expanded={sidebar}
          onClick={() => setSidebar(!sidebar)}
        >
          <PanelLeft />
        </Button>
        <h2 className="me-auto truncate text-sm font-semibold">
          {navigation.find((v) => v.id === currentView)?.label}{" "}
          <span className="text-muted-foreground">
            {view === "triage" ? events.length : scoped.length}
          </span>
        </h2>
        {currentView !== "triage" && currentView !== "unassigned" && (
          <Button size="sm" variant="outline" onClick={toggleBoard}>
            {board ? <List /> : <Columns3 />}
            {t(board ? "list" : "board")}
          </Button>
        )}
        {release && (
          <Button
            size="sm"
            variant="outline"
            aria-pressed={release.enabled}
            disabled={changingRelease}
            onClick={() => void changeRelease()}
          >
            {t("policyRelease")}
          </Button>
        )}
        <Button
          size="sm"
          variant="outline"
          onClick={() => input.current?.click()}
        >
          <Upload />
          {t("import")}
        </Button>
        <Button size="sm" onClick={() => openNew()}>
          <Plus />
          {t("newGoal")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("shortcuts")}
          onClick={() => setHelp(true)}
        >
          <Keyboard />
        </Button>
      </header>
      <div className="relative flex min-h-0 flex-1">
        {sidebar && (
          <nav className="w-48 shrink-0 overflow-auto border-e bg-muted/20 p-2 max-md:w-32">
            {navigation.map(({ id, label, icon: Icon }) => (
              <button
                key={id}
                aria-current={id === currentView ? "page" : undefined}
                onClick={() => navigate(id)}
                className={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-start text-xs ${id === currentView ? "bg-accent font-semibold" : "hover:bg-muted"}`}
              >
                <Icon className="size-4 shrink-0" />
                <span className="truncate">{label}</span>
                {id === "triage" && unread > 0 && (
                  <span className="ms-auto rounded-full bg-red-600 px-1.5 text-[10px] text-white">
                    {unread}
                  </span>
                )}
                {id === "unassigned" && unassigned.length > 0 && (
                  <span className="ms-auto text-muted-foreground">
                    {unassigned.length}
                  </span>
                )}
              </button>
            ))}
          </nav>
        )}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col @min-[64rem]/workbench:flex-row">
          {view === "triage" ? (
            <TodoTriageView
              showSuggestions={policyEnabled}
              events={events}
              loadingEvents={loadingEvents}
              hasMoreEvents={hasMoreEvents}
              onLoadMore={() => void loadMoreEvents()}
              reviewed={reviewed}
              goals={goals}
              onReview={approve}
              onSelect={select}
              onRefresh={refresh}
              onChanged={changed}
            />
          ) : (
            <TodoGoalList
              key={currentView === "unassigned" ? "unassigned" : "goals"}
              goals={scoped}
              folders={projectFolders}
              selectedId={selectedId}
              focusedId={focusedId}
              focusIds={focusIds}
              pending={pending}
              board={board && currentView !== "unassigned"}
              onAssign={currentView === "unassigned" ? assign : undefined}
              onFocus={setFocusedId}
              onSelect={select}
              onUpdate={update}
              onNew={openNew}
            />
          )}
          {selected && (
            <div className="min-h-0 min-w-0 flex-[1.5] overflow-hidden border-t @min-[64rem]/workbench:border-s @min-[64rem]/workbench:border-t-0">
              <TodoGoalDetail
                key={selected.id}
                goal={selected}
                goals={goals}
                folders={projectFolders}
                onChanged={changed}
                onClose={() => select(null)}
                onSelect={select}
                onRefresh={refresh}
                eventsVersion={eventsVersion}
                policyEnabled={policyEnabled}
                focus={focusIds.includes(selected.id)}
                onToggleFocus={() => toggleFocus(selected.id)}
                onDirtyChange={onDirtyChange}
                onDeleted={(id) => {
                  dirtyGoal.current = null
                  setSelectedId(null)
                  removed(id)
                }}
              />
            </div>
          )}
        </div>
      </div>
      {newDefaults && (
        <TodoNewGoalDialog
          key={JSON.stringify(newDefaults)}
          open={newOpen}
          defaults={newDefaults}
          onOpenChange={setNewOpen}
          folders={
            policyEnabled
              ? folders.filter((folder) => folder.kind === "regular")
              : folders
          }
          onCreated={(goal) => {
            if (backend !== getActiveTransportGeneration()) return
            if (view === "focus") toggleFocus(goal.id)
            select(goal.id)
            announceTodoChanged()
          }}
        />
      )}
      <CommandDialog
        open={commands}
        onOpenChange={setCommands}
        title={t("commands")}
      >
        <CommandInput placeholder={t("search")} />
        <CommandList>
          <CommandEmpty>{t("noGoals")}</CommandEmpty>
          <CommandGroup heading={t("commands")}>
            {commandItems.map((item) => (
              <CommandItem key={item} onSelect={() => runCommand(item)}>
                {t(item)}
              </CommandItem>
            ))}
          </CommandGroup>
          <CommandGroup heading={t("all")}>
            {goals.map((g) => (
              <CommandItem
                key={g.id}
                value={g.id}
                keywords={[g.title, ...g.tags]}
                onSelect={() => {
                  setCommands(false)
                  if (select(g.id)) setView("all")
                }}
              >
                {g.title}
              </CommandItem>
            ))}
          </CommandGroup>
        </CommandList>
      </CommandDialog>
      <Dialog open={help} onOpenChange={setHelp}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("shortcuts")}</DialogTitle>
          </DialogHeader>
          <dl className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2 text-sm">
            {shortcuts.map(([key, label]) => (
              <div key={key} className="contents">
                <dt>
                  <kbd>{key}</kbd>
                </dt>
                <dd>{label}</dd>
              </div>
            ))}
          </dl>
        </DialogContent>
      </Dialog>
    </div>
  )
}
