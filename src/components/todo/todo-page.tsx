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
  todoImportMarkdown,
  todoListTurnEvents,
  todoUpdateGoal,
} from "@/lib/api"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import type {
  TodoGoalDetail as TodoGoalDetailModel,
  TodoConversationTurnEventItem,
  UpdateTodoGoalRequest,
} from "@/lib/types"
import { useTodoGoalSync } from "./use-todo-goal-sync"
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
  TODO_IMPORT_EVENT,
  TODO_NEW_EVENT,
} from "./todo-shared"

const EVENT_PAGE_SIZE = 50

type View = "triage" | "all" | "active" | "focus" | "pinned" | number

export function TodoPage() {
  const t = useTranslations("Todo")
  const unsaved = useTranslations("AcpAgentSettings.multiAgent")
  const folders = useAppWorkspaceStore((s) => s.allFolders)
  const [goals, setGoals] = useState<TodoGoalDetailModel[]>([])
  const [events, setEvents] = useState<TodoConversationTurnEventItem[]>([])
  const [eventsVersion, setEventsVersion] = useState(0)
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
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const dirtyGoal = useRef<string | null>(null)
  const deferredRefresh = useRef(false)
  const eventGeneration = useRef(0)
  const loadedEventCount = useRef(EVENT_PAGE_SIZE)
  const [hasMoreEvents, setHasMoreEvents] = useState(false)
  const [loadingEvents, setLoadingEvents] = useState(false)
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
  const onList = useCallback((list: TodoGoalDetailModel[]) => {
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
  }, [])
  const onGoal = useCallback((goal: TodoGoalDetailModel) => {
    setGoals((list) =>
      list.some((g) => g.id === goal.id)
        ? list.map((g) => (g.id === goal.id ? goal : g))
        : [...list, goal]
    )
  }, [])
  const loadEvents = useCallback(
    async (cursor?: TodoConversationTurnEventItem) => {
      const gen = ++eventGeneration.current
      const limit = cursor
        ? EVENT_PAGE_SIZE
        : Math.min(200, Math.max(EVENT_PAGE_SIZE, loadedEventCount.current))
      setLoadingEvents(true)
      try {
        const items = await todoListTurnEvents({
          limit,
          ...(cursor && {
            beforeCreatedAt: cursor.createdAt,
            beforeId: cursor.id,
          }),
        })
        if (gen !== eventGeneration.current) return
        if (cursor) {
          loadedEventCount.current += items.length
          setEvents((current) => [...current, ...items])
        } else {
          loadedEventCount.current = Math.max(EVENT_PAGE_SIZE, items.length)
          setEvents(items)
          setEventsVersion((v) => v + 1)
        }
        setHasMoreEvents(items.length === limit)
      } catch (error) {
        if (gen === eventGeneration.current) toast.error(String(error))
      } finally {
        if (gen === eventGeneration.current) setLoadingEvents(false)
      }
    },
    []
  )
  const { refresh, changed } = useTodoGoalSync(
    "todo-page",
    onList,
    onGoal,
    loadEvents
  )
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
  const newFromChrome = useEffectEvent(() => openNew())
  useEffect(() => {
    pendingId.current = consumePendingTodoGoalId() ?? pendingId.current
    const selectGoal = (e: Event) => {
      consumePendingTodoGoalId()
      openExternal((e as CustomEvent<string>).detail)
    }
    const newGoal = () => newFromChrome()
    const importGoal = () => input.current?.click()
    const storage = (e: StorageEvent) => {
      if (!e.key || e.key === "codeg:todo:focus-ids")
        setFocusIds(loadTodoFocusIds())
      if (!e.key || e.key === "codeg:todo:reviewed-events")
        setReviewed(loadReviewedTurnEvents())
    }
    window.addEventListener("storage", storage)
    window.addEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
    window.addEventListener(TODO_NEW_EVENT, newGoal)
    window.addEventListener(TODO_IMPORT_EVENT, importGoal)
    return () => {
      ++eventGeneration.current
      window.removeEventListener("storage", storage)
      window.removeEventListener(TODO_SELECT_GOAL_EVENT, selectGoal)
      window.removeEventListener(TODO_NEW_EVENT, newGoal)
      window.removeEventListener(TODO_IMPORT_EVENT, importGoal)
    }
  }, [])

  const update = async (
    goal: TodoGoalDetailModel,
    patch: UpdateTodoGoalRequest
  ) => {
    try {
      const updated = await todoUpdateGoal(goal.id, patch)
      changed(updated)
      announceTodoChanged({ source: "todo-page", goal: updated })
    } catch (error) {
      toast.error(String(error))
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
      const goal = await todoImportMarkdown({
        markdown: await file.text(),
        folderId: typeof view === "number" ? view : null,
        mdSyncPath: null,
      })
      select(goal.id)
      announceTodoChanged()
    } catch (error) {
      toast.error(String(error))
    }
  }
  const pending = new Map<string, number>()
  let unread = 0
  for (const ev of events) {
    if (!isPendingTurn(ev, reviewed)) continue
    unread++
    for (const id of new Set([ev.goalId, ...ev.ops.map((op) => op.goalId)])) {
      if (id) pending.set(id, (pending.get(id) ?? 0) + 1)
    }
  }
  const projects = new Map(folders.map((f) => [f.id, f.name]))
  for (const g of goals)
    if (g.folderId !== null && !projects.has(g.folderId))
      projects.set(g.folderId, g.folderName || "#" + g.folderId)
  const projectFolders = Array.from(projects, ([id, name]) => ({ id, name }))
  const navigation = [
    { id: "triage", label: t("triage"), icon: Inbox },
    { id: "all", label: t("all"), icon: Layers },
    { id: "active", label: t("inProgress"), icon: CircleDot },
    { id: "focus", label: t("focus"), icon: Crosshair },
    { id: "pinned", label: t("pinned"), icon: Star },
    ...Array.from(projects, ([id, label]) => ({ id, label, icon: Folder })),
  ] as const
  const scoped = goals.filter((g) =>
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
        accept=".md,.markdown,text/markdown"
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
          {navigation.find((v) => v.id === view)?.label}{" "}
          <span className="text-muted-foreground">
            {view === "triage" ? events.length : scoped.length}
          </span>
        </h2>
        {view !== "triage" && (
          <Button size="sm" variant="outline" onClick={toggleBoard}>
            {board ? <List /> : <Columns3 />}
            {t(board ? "list" : "board")}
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
                aria-current={id === view ? "page" : undefined}
                onClick={() => navigate(id)}
                className={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-start text-xs ${id === view ? "bg-accent font-semibold" : "hover:bg-muted"}`}
              >
                <Icon className="size-4 shrink-0" />
                <span className="truncate">{label}</span>
                {id === "triage" && unread > 0 && (
                  <span className="ms-auto rounded-full bg-red-600 px-1.5 text-[10px] text-white">
                    {unread}
                  </span>
                )}
              </button>
            ))}
          </nav>
        )}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col @min-[64rem]/workbench:flex-row">
          {view === "triage" ? (
            <TodoTriageView
              events={events}
              loadingEvents={loadingEvents}
              hasMoreEvents={hasMoreEvents}
              onLoadMore={() => void loadEvents(events[events.length - 1])}
              reviewed={reviewed}
              goals={goals}
              onReview={approve}
              onSelect={select}
              onRefresh={refresh}
              onChanged={changed}
            />
          ) : (
            <TodoGoalList
              goals={scoped}
              folders={projectFolders}
              selectedId={selectedId}
              focusedId={focusedId}
              focusIds={focusIds}
              pending={pending}
              board={board}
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
                focus={focusIds.includes(selected.id)}
                onToggleFocus={() => toggleFocus(selected.id)}
                onDirtyChange={onDirtyChange}
                onDeleted={(id) => {
                  dirtyGoal.current = null
                  setSelectedId(null)
                  setGoals((list) => list.filter((g) => g.id !== id))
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
          folders={folders}
          onCreated={(goal) => {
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
