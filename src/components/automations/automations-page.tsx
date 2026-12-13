"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { ListFilter, Zap } from "lucide-react"
import { useAutomationsView } from "@/contexts/automations-view-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { AutomationEditor } from "./automation-editor"
import { AutomationDetail, AutomationListItem } from "./automation-list-detail"
import { AutomationsChromeActions } from "./automations-chrome"
import {
  templateToDraft,
  type AutomationTemplate,
} from "./automation-templates"
import { TemplateGallery } from "./template-gallery"
import {
  FolderSelect,
  type FolderSelectOption,
} from "@/components/shared/folder-select"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import {
  automationCreate,
  automationDelete,
  automationMarkSeen,
  automationRunNow,
  automationSetEnabled,
  automationUpdate,
} from "@/lib/api"
import { cn } from "@/lib/utils"
import {
  clearAutomationsFocus,
  peekAutomationsFocus,
} from "@/lib/workbench-focus"
import type { Automation, AutomationDraft } from "@/lib/types"

/** The detail pane's three states. "gallery" is the template picker shown when
 *  starting a new automation; "editor" hosts the form, seeded from a template
 *  (create) or an existing automation (edit). */
type EditingState =
  | { kind: "create"; seed: AutomationDraft | null }
  | { kind: "edit"; automation: Automation }

export function AutomationsPage() {
  const t = useTranslations("Automations")
  const { automations, unseenFailures, refetch } = useAutomationsView()
  const folders = useAppWorkspaceStore((s) => s.folders)
  // Every folder codeg knows, open or closed — for naming a folder the list is
  // filtered by that the sidebar no longer shows.
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const activeFolderId = useAppWorkspaceStore((s) => s.activeFolderId)
  // Opened from the aux panel's automations tab: start on the project — and
  // the automation, or the action — it was showing. Read in the initializers
  // below so the first paint is already focused; cleared once applied (see
  // `workbench-focus.ts`).
  const [focus] = useState(peekAutomationsFocus)
  useEffect(() => clearAutomationsFocus(focus), [focus])
  const [selectedId, setSelectedId] = useState<number | null>(
    () => focus?.automationId ?? null
  )
  // An edit asked for from the panel opens straight into the editor on that
  // automation; a create opens the template gallery. The provider is always
  // mounted, so the list is already here to resolve the id against.
  const [editing, setEditing] = useState<EditingState | null>(() => {
    if (focus?.intent !== "edit" || focus.automationId == null) return null
    const target = automations.find((a) => a.id === focus.automationId)
    return target ? { kind: "edit", automation: target } : null
  })
  const [mode, setMode] = useState<"detail" | "gallery" | "editor">(() =>
    editing != null
      ? "editor"
      : focus?.intent === "create"
        ? "gallery"
        : "detail"
  )

  // Clear the unseen-failure badges while the page is open — on entry and again
  // whenever a new failure arrives live (the failed run is already on screen, so
  // the sidebar badge shouldn't keep nagging). Keying on unseenFailures rather
  // than mount makes it re-fire on the automation://changed refetch; it
  // converges because markSeen drives the count to 0, after which this early
  // returns. refetch is stable.
  useEffect(() => {
    if (unseenFailures === 0) return
    void automationMarkSeen()
      .then(() => refetch())
      .catch(() => {})
  }, [unseenFailures, refetch])

  const hasAutomations = automations.length > 0
  // Frozen at mount — the page remounts on each route entry, so relative labels
  // ("Next in 3h") are anchored to when Automations was opened. Reading Date.now
  // during render is impure (react-hooks/purity); this is the RunHistory idiom.
  const [now] = useState(() => Date.now())

  // List filters (folder + enabled state), ephemeral per page mount.
  const [folderFilter, setFolderFilter] = useState<number | "all">(
    () => focus?.folderId ?? "all"
  )
  const [statusFilter, setStatusFilter] = useState<
    "all" | "enabled" | "disabled"
  >("all")
  // Folder options: the workspace's project folders (same set the Tasks board
  // filters by), plus any other folder an automation actually targets — the
  // editor lets a launch_session run point at a worktree subfolder, which is
  // not a project folder but must still be filterable.
  const folderOptions = useMemo(() => {
    const options = new Map<number, FolderSelectOption>()
    for (const f of folders) {
      if (f.parent_id == null && f.kind === "regular")
        options.set(f.id, {
          id: f.id,
          name: f.name,
          alias: f.alias,
          path: f.path,
        })
    }
    const byId = new Map(allFolders.map((f) => [f.id, f]))
    const addFolder = (id: number) => {
      if (options.has(id)) return
      const known = byId.get(id)
      options.set(id, {
        id,
        // A folder closed in the sidebar is still named; one that no longer
        // exists at all is still filterable — by the only handle left, its id.
        name: known?.name ?? `#${id}`,
        alias: known?.alias ?? null,
        path: known?.path ?? null,
      })
    }
    for (const a of automations) {
      if (a.root_folder_id != null) addFolder(a.root_folder_id)
    }
    // The folder the aux panel opened this page on, whatever the list holds:
    // a project whose root is closed (only a worktree of it open), or a
    // worktree no automation targets yet, must stay the filter rather than
    // dropping the page to "all folders".
    if (focus?.folderId != null) addFolder(focus.folderId)
    // Sorted by what the row leads with, so the list reads in the order it looks.
    return [...options.values()].sort((a, b) =>
      (a.alias ?? a.name).localeCompare(b.alias ?? b.name)
    )
  }, [automations, folders, allFolders, focus])
  // Deleting the last automation of a folder strands the filter on an option
  // that no longer exists. Fall back to "all" by derivation (no effect) so the
  // pill never renders blank over an empty list.
  const activeFolderFilter =
    folderFilter !== "all" && !folderOptions.some((f) => f.id === folderFilter)
      ? "all"
      : folderFilter
  const visibleAutomations = useMemo(
    () =>
      automations.filter(
        (a) =>
          (activeFolderFilter === "all" ||
            a.root_folder_id === activeFolderFilter) &&
          (statusFilter === "all" ||
            (statusFilter === "enabled" ? a.enabled : !a.enabled))
      ),
    [automations, activeFolderFilter, statusFilter]
  )
  // The shown automation: the explicit selection, else the first row, so the
  // detail pane is never blank while the list shows anything. Both out of the
  // FILTERED list — the detail must be a row the list beside it shows, or a
  // narrowed list sits next to an automation from another folder. Derived (no
  // effect) so a deleted or filtered-out selection cleanly falls back instead
  // of dangling.
  const current =
    visibleAutomations.find((a) => a.id === selectedId) ??
    visibleAutomations[0] ??
    null

  const openGallery = () => {
    setEditing(null)
    setMode("gallery")
  }
  const backToGallery = () => {
    setEditing(null)
    setMode("gallery")
  }
  const closeToDetail = () => {
    setEditing(null)
    setMode("detail")
  }
  const createFolderId = pickCreateFolder(
    activeFolderFilter,
    folders,
    activeFolderId
  )
  const pickTemplate = (tpl: AutomationTemplate | null) => {
    const seed = tpl
      ? templateToDraft(tpl, {
          // An extension template carries its own name (plan deltas D50).
          name: tpl.kind === "extension" ? tpl.title : t(tpl.titleKey),
          agentType: "claude_code",
          folderId: createFolderId,
        })
      : null
    setEditing({ kind: "create", seed })
    setMode("editor")
  }
  const startEdit = (a: Automation) => {
    setEditing({ kind: "edit", automation: a })
    setMode("editor")
  }
  const selectAutomation = (a: Automation) => {
    setSelectedId(a.id)
    setEditing(null)
    setMode("detail")
  }

  // Shared mutation runner for the per-row quick actions (run now / toggle /
  // delete) hoisted out of the detail pane so the list's ⋯ menu can drive them.
  const runAction = useCallback(
    async (fn: () => Promise<unknown>) => {
      try {
        await fn()
        await refetch()
      } catch (e) {
        toast.error(e instanceof Error ? e.message : String(e))
      }
    },
    [refetch]
  )

  const handleSubmit = async (draft: AutomationDraft) => {
    const saved =
      editing?.kind === "edit"
        ? await automationUpdate(editing.automation.id, draft)
        : await automationCreate(draft)
    await refetch()
    setSelectedId(saved.id)
    closeToDetail()
  }

  const editorPane =
    editing != null ? (
      <ScrollArea className="h-full">
        {/* PANEL_PAD everywhere inside a panel — the pane used to jump from
            p-4 to p-6 at the sm breakpoint while the panel's own margins
            didn't, which read as inconsistent gutters. */}
        <div className="mx-auto w-full max-w-2xl p-4">
          <AutomationEditor
            // Key by edit target so switching to a different automation (e.g.
            // ⋯ → Edit on another row while the editor is open) remounts with
            // fresh state instead of showing the previous target's fields.
            key={
              editing.kind === "edit"
                ? `edit-${editing.automation.id}`
                : "create"
            }
            automation={
              editing.kind === "edit" ? editing.automation : editing.seed
            }
            onSubmit={handleSubmit}
            onCancel={closeToDetail}
            onBackToTemplates={
              editing.kind === "create" ? backToGallery : undefined
            }
            defaultFolderId={createFolderId}
          />
        </div>
      </ScrollArea>
    ) : null

  const picker = (onboarding: boolean) => (
    <ScrollArea className="h-full">
      {/* Onboarding is the whole page, so the gallery is centered in the shell
          both ways. Vertical centering rides on `my-auto` inside a
          `min-h-full` column rather than `justify-center`: when the gallery is
          taller than the viewport the free space goes negative, auto margins
          collapse to 0, and it scrolls from the top instead of having its head
          clipped out of reach. */}
      <div className="flex min-h-full flex-col">
        <div
          className={cn(
            "mx-auto flex w-full max-w-4xl flex-col gap-6 p-4",
            onboarding && "my-auto"
          )}
        >
          {onboarding ? (
            <div className="flex flex-col items-center gap-2 text-center">
              <span className="flex size-12 items-center justify-center rounded-2xl bg-muted text-muted-foreground">
                <Zap className="size-6" aria-hidden="true" />
              </span>
              <h2 className="text-base font-semibold">{t("onboardTitle")}</h2>
              <p className="max-w-md text-sm text-muted-foreground">
                {t("onboardHint")}
              </p>
            </div>
          ) : (
            <div className="flex items-center justify-between gap-2">
              <h2 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
                {t("startFromTemplate")}
              </h2>
              <Button size="sm" variant="ghost" onClick={closeToDetail}>
                {t("cancel")}
              </Button>
            </div>
          )}
          <TemplateGallery onPick={pickTemplate} />
        </div>
      </div>
    </ScrollArea>
  )

  return (
    // No background of its own: the route overlay already paints
    // `bg-background ws-transparent-bg` (workspace/layout.tsx), so an opaque
    // layer here would hide the workspace background image behind the page.
    <div className="flex h-full min-h-0 flex-col">
      {hasAutomations ? (
        <>
          <PageToolbar
            folderOptions={folderOptions}
            folderFilter={activeFolderFilter}
            onFolderFilter={setFolderFilter}
            statusFilter={statusFilter}
            onStatusFilter={setStatusFilter}
            showNew={mode === "detail"}
            onNew={openGallery}
          />
          {/* 1rem of clearance on all four sides of the shell: left/right/bottom
              from px-4 pb-4, top from pt-2 plus the toolbar's own pb-2. */}
          <div className="min-h-0 flex-1 px-4 pb-4 pt-2">
            <div className={SHELL_CLASS}>
              <ResizablePanelGroup
                direction="horizontal"
                className="min-h-0 flex-1"
              >
                <ResizablePanel
                  id="automations-list"
                  order={1}
                  defaultSize={32}
                  minSize={22}
                >
                  <div className={LIST_SURFACE_CLASS}>
                    <ScrollArea className="h-full">
                      {visibleAutomations.length === 0 ? (
                        <p className="px-3 py-6 text-center text-xs text-muted-foreground">
                          {t("noMatches")}
                        </p>
                      ) : (
                        <ul className="flex flex-col gap-0.5 p-2">
                          {visibleAutomations.map((a) => (
                            <AutomationListItem
                              key={a.id}
                              automation={a}
                              now={now}
                              selected={
                                mode === "detail" && current?.id === a.id
                              }
                              onSelect={() => selectAutomation(a)}
                              onRunNow={() =>
                                runAction(() => automationRunNow(a.id))
                              }
                              onToggleEnabled={() =>
                                runAction(() =>
                                  automationSetEnabled(a.id, !a.enabled)
                                )
                              }
                              onEdit={() => startEdit(a)}
                              onDelete={() =>
                                runAction(() => automationDelete(a.id))
                              }
                            />
                          ))}
                        </ul>
                      )}
                    </ScrollArea>
                  </div>
                </ResizablePanel>
                {/* The handle's own 1px rule IS the column divider now, and
                    inside a single shell that's the honest reading of it: one
                    container split in two, not two boards with a line wedged
                    between them. Tone alone can't carry the split — in the
                    light theme `--muted` and `--card` are one step apart, which
                    measures ~2% on screen; the fixes for that (frosting or an
                    opaque fill) would block the workspace background image. */}
                <ResizableHandle />
                <ResizablePanel
                  id="automations-detail"
                  order={2}
                  defaultSize={68}
                >
                  <div className={DETAIL_SURFACE_CLASS}>
                    {mode === "editor" && editing ? (
                      editorPane
                    ) : mode === "gallery" ? (
                      picker(false)
                    ) : current ? (
                      <AutomationDetail
                        automation={current}
                        refetch={refetch}
                        onEdit={() => startEdit(current)}
                      />
                    ) : (
                      // The filters match nothing: the list says so, and the
                      // detail has no row of it to show.
                      <div className="flex h-full items-center justify-center p-4 text-center text-xs text-muted-foreground">
                        {t("selectHint")}
                      </div>
                    )}
                  </div>
                </ResizablePanel>
              </ResizablePanelGroup>
            </div>
          </div>
        </>
      ) : (
        // Nothing to filter or list yet — the onboarding gallery carries its own
        // call to action, so no toolbar here. Same shell and the same 1rem of
        // clearance on all four sides as the populated state (p-4 alone, since
        // there is no toolbar padding to add to).
        <div className="min-h-0 flex-1 p-4">
          <div className={cn(SHELL_CLASS, DETAIL_SURFACE_CLASS)}>
            {/* SHELL_CLASS is a flex row (it splits into two columns when the
                list exists), so its lone child here must be told to fill it.
                Without `flex-1` the scroller shrink-wraps the gallery's
                intrinsic width, pinning the whole empty state to the left edge
                with a dead gutter on the right — and `mx-auto` inside it has no
                free space left to center in. */}
            <div className="min-w-0 flex-1">
              {mode === "editor" && editing ? editorPane : picker(true)}
            </div>
          </div>
        </div>
      )}
    </div>
  )
}

/**
 * The folder a new automation starts in: the one the list is narrowed to —
 * the one you are evidently working on — and the first folder otherwise.
 *
 * Only an OPEN folder will do: the editor resolves the folder's path from the
 * open list and will not save without it. So a narrowed-to folder that is
 * closed (a project whose root was closed in the sidebar, kept as the filter by
 * the aux panel's hand-off) hands over to an open worktree of it — the active
 * one when the active conversation is in one — rather than to whatever folder
 * happens to come first, which would be another repository.
 */
export function pickCreateFolder(
  filter: number | "all",
  folders: readonly { id: number; parent_id: number | null }[],
  activeFolderId: number | null
): number | null {
  if (filter !== "all") {
    if (folders.some((f) => f.id === filter)) return filter
    const worktrees = folders.filter((f) => f.parent_id === filter)
    const active = worktrees.find((f) => f.id === activeFolderId)
    const worktree = active ?? worktrees[0]
    if (worktree) return worktree.id
  }
  return folders[0]?.id ?? null
}

/** ONE shell around both columns — a single rounded border for the whole
 *  content area. Two separately-bordered panels put their facing edges a gutter
 *  apart, which reads as a divider line down the middle even though nothing
 *  draws one. `overflow-hidden` is what makes the rounded corners actually clip
 *  the columns and their scrolling content. */
const SHELL_CLASS =
  "flex h-full overflow-hidden rounded-2xl border border-border ws-chrome-border"

/** Inside the shell the list sits on muted and the detail on card — a quiet
 *  tonal step that backs up the divider rather than replacing it. Both are
 *  translucent so a workspace background image still reads through the shell. */
const LIST_SURFACE_CLASS = "h-full bg-muted/50"
const DETAIL_SURFACE_CLASS = "h-full bg-card/50"

/** Filter-pill trigger, shared verbatim with the Tasks board toolbar
 *  (tasks-page.tsx) so both workbench routes' controls read as one family:
 *  borderless muted pill, `ws-msg-chip` keeping it legible over a workspace
 *  background image (inert without one). */
const FILTER_PILL_CLASS =
  "h-8 w-auto min-w-0 gap-1.5 rounded-full border-transparent bg-muted/70 px-3 text-[0.8125rem] font-medium shadow-none ws-msg-chip hover:bg-muted"

/**
 * The page toolbar: filter pills left, the New primary right — the title itself
 * lives in the chrome strip above (AutomationsPageTitle), so this is a single
 * borderless row rather than the two stacked bordered bars it replaces. Metrics
 * mirror the Tasks board toolbar.
 */
function PageToolbar({
  folderOptions,
  folderFilter,
  onFolderFilter,
  statusFilter,
  onStatusFilter,
  showNew,
  onNew,
}: {
  folderOptions: readonly FolderSelectOption[]
  folderFilter: number | "all"
  onFolderFilter: (v: number | "all") => void
  statusFilter: "all" | "enabled" | "disabled"
  onStatusFilter: (v: "all" | "enabled" | "disabled") => void
  showNew: boolean
  onNew: () => void
}) {
  const t = useTranslations("Automations")
  return (
    // pt-4 / px-4, not py-2: everything else on this page clears its neighbour
    // by 1rem (the shell's four sides), so an 8px gap above the pills was the
    // one odd measure — the row sat tight under the title bar while its left
    // edge and the shell below it were both a full 1rem away. pb-2 stays,
    // because the shell adds its own pt-2 underneath for the same 1rem.
    <div className="flex shrink-0 flex-wrap items-center gap-2 px-4 pb-2 pt-4">
      {/* Always rendered (like the Tasks board's folder pill) — a filter that
          comes and goes with the data is more disorienting than one that is
          briefly redundant. Searchable, and every row shows `alias [ name ]`
          over the folder's path (the shared picker), so an aliased folder is
          still identifiable — and findable by its real name. */}
      <FolderSelect
        folders={folderOptions}
        value={folderFilter === "all" ? null : folderFilter}
        onChange={onFolderFilter}
        allLabel={t("allFolders")}
        onSelectAll={() => onFolderFilter("all")}
      />

      <Select
        value={statusFilter}
        onValueChange={(v) =>
          onStatusFilter(v as "all" | "enabled" | "disabled")
        }
      >
        {/* Both pills lead with an icon: "All" alone doesn't say WHICH axis it
            filters, and a lone icon on the folder pill would read as odd. */}
        <SelectTrigger size="sm" className={FILTER_PILL_CLASS}>
          <ListFilter
            className="size-3.5 text-muted-foreground"
            aria-hidden="true"
          />
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value="all">{t("filterAll")}</SelectItem>
          <SelectItem value="enabled">{t("enabled")}</SelectItem>
          <SelectItem value="disabled">{t("statusDisabled")}</SelectItem>
        </SelectContent>
      </Select>

      <div className="flex-1" />

      {/* Detail mode only: the gallery IS the new-automation flow, and the
          editor has its own cancel / back-to-templates exits — offering "New"
          there would silently discard a draft. Right-aligned, so its absence
          never shifts the filters. */}
      {showNew ? <AutomationsChromeActions onNew={onNew} /> : null}
    </div>
  )
}
