"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import {
  ArrowLeft,
  ArrowRight,
  CornerDownRight,
  FileText,
  Plus,
  Send,
  Trash2,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import type { TodoSubgoalIdentity } from "@/lib/types"
import { TodoTextInput, TodoTextarea } from "./todo-field"
import {
  computeSubgoalBlockKeys,
  countSubgoalBlocksProgress,
  getDescendantStats,
  insertChildSubgoal,
  parseSubgoalsMd,
  resolveTodoSubgoalBlocks,
  serializeSubgoalsMd,
  type SubgoalBlock,
} from "./todo-markdown"

function parseRows(md: string) {
  const blocks = parseSubgoalsMd(md)
  const keys = computeSubgoalBlockKeys(blocks)
  return blocks.map((block, i) => ({
    ...block,
    rowKey: keys[i],
    mountKey: keys[i],
  }))
}

function SubgoalRow({
  block,
  idx,
  blocks,
  expanded,
  focused,
  onOpen,
  onToggle,
  onChange,
  onSplit,
  onIndent,
  onDelete,
  onDispatch,
}: {
  block: Extract<SubgoalBlock, { kind: "task" }>
  idx: number
  blocks: SubgoalBlock[]
  expanded: boolean
  focused: boolean
  onOpen: () => void
  onToggle: () => void
  onChange: (next: Partial<Extract<SubgoalBlock, { kind: "task" }>>) => void
  onSplit: () => void
  onIndent: (delta: number) => void
  onDelete: () => void
  onDispatch?: () => void
}) {
  const t = useTranslations("Todo")
  const stats = getDescendantStats(blocks, idx)
  return (
    <div
      className={`rounded-md border ${expanded ? "border-border bg-muted/40" : "border-transparent hover:border-border hover:bg-muted/40"}`}
    >
      <div
        className="flex min-h-9 items-center gap-1.5 px-2"
        style={{ paddingLeft: `${8 + block.level * 18}px` }}
        onClick={onToggle}
      >
        {block.level > 0 && (
          <CornerDownRight className="size-3 shrink-0 text-muted-foreground" />
        )}
        <input
          aria-label={`Complete ${block.text}`}
          type="checkbox"
          checked={block.checked}
          onClick={(e) => e.stopPropagation()}
          onChange={(e) => onChange({ checked: e.target.checked })}
          className="size-4 accent-primary"
        />
        <TodoTextInput
          autoFocus={focused}
          aria-label={`Subgoal ${idx + 1}`}
          initial={block.text}
          onFocus={onOpen}
          onClick={(e) => e.stopPropagation()}
          onKeyDown={(e) => {
            if (e.key === "Tab") {
              e.preventDefault()
              onIndent(e.shiftKey ? -1 : 1)
            }
          }}
          onCommit={(text) => onChange({ text })}
          className={`h-7 min-w-0 flex-1 rounded bg-transparent px-1 text-sm outline-none focus:bg-card ${block.checked ? "text-muted-foreground line-through" : "text-foreground"}`}
        />
        {stats.total > 0 && (
          <span className="rounded bg-primary/10 px-1.5 text-[10px] text-primary">
            {stats.done}/{stats.total}
          </span>
        )}
        {(block.description || expanded) && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation()
              onToggle()
            }}
            className="rounded bg-muted px-1 text-[10px] text-muted-foreground"
          >
            <FileText className="inline size-3" />
            {expanded ? ` ${t("collapse")}` : ""}
          </button>
        )}
        <div className="flex items-center gap-0.5 text-muted-foreground">
          <button
            type="button"
            aria-label={t("breakDown")}
            title={t("breakDown")}
            onClick={(e) => {
              e.stopPropagation()
              onSplit()
            }}
            className="rounded px-1 text-[11px] hover:bg-primary/10 hover:text-primary"
          >
            + {t("breakDown")}
          </button>
          <button
            type="button"
            aria-label={t("outdent")}
            onClick={(e) => {
              e.stopPropagation()
              onIndent(-1)
            }}
          >
            <ArrowLeft className="size-3" />
          </button>
          <button
            type="button"
            aria-label={t("indent")}
            onClick={(e) => {
              e.stopPropagation()
              onIndent(1)
            }}
          >
            <ArrowRight className="size-3" />
          </button>
          <button
            type="button"
            aria-label={t("dispatchSubgoal")}
            className="disabled:opacity-40"
            disabled={onDispatch == null}
            onClick={(e) => {
              e.stopPropagation()
              onDispatch?.()
            }}
          >
            <Send className="size-3" />
          </button>
          <button
            type="button"
            aria-label={t("delete")}
            onClick={(e) => {
              e.stopPropagation()
              onDelete()
            }}
          >
            <Trash2 className="size-3" />
          </button>
        </div>
      </div>
      {expanded && (
        <div
          className="border-t border-border px-3 py-2"
          style={{ marginLeft: `${block.level * 18}px` }}
        >
          <div className="mb-1 flex justify-between text-xs text-muted-foreground">
            <span>{t("description")}</span>
            <button type="button" onClick={onToggle}>
              {t("collapse")}
            </button>
          </div>
          <TodoTextarea
            initial={block.description}
            onCommit={(description) => onChange({ description })}
            className="min-h-20 w-full rounded-md border border-border bg-background p-2 text-xs text-foreground outline-none focus:border-primary"
          />
        </div>
      )}
    </div>
  )
}

export function TodoSubgoalsSection({
  goalId,
  md,
  onSave,
  onDirtyChange,
  onDispatch,
  identities,
  dispatchRequiresIdentity = false,
}: {
  goalId: string
  md: string
  onSave: (
    md: string,
    identities?: TodoSubgoalIdentity[]
  ) => void | Promise<void | boolean>
  onDirtyChange?: (dirty: boolean) => void
  onDispatch: (idx: number, id?: string) => void
  identities?: TodoSubgoalIdentity[]
  dispatchRequiresIdentity?: boolean
}) {
  const t = useTranslations("Todo")
  const editor = useTranslations("AcpAgentSettings.multiAgent")
  const style = useTranslations("AppearanceSettings.customStyle")
  const files = useTranslations("Folder.fileWorkspace")
  const [blocks, setBlocks] = useState<
    (ReturnType<typeof parseRows>[number] & { subgoalId?: string })[]
  >(() => parseRows(md))
  const [source, setSource] = useState(md)
  const [prevMd, setPrevMd] = useState(md)
  const draftKey = `codeg:todo:raw-draft:${goalId}`
  const [draft, setDraft] = useState<string | null>(() => {
    try {
      return sessionStorage.getItem(draftKey)
    } catch {
      return null
    }
  })
  const [visualSaving, setVisualSaving] = useState(false)
  const queue = useRef<{
    running: boolean
    latest: { markdown: string; identities: TodoSubgoalIdentity[] } | null
  }>({ running: false, latest: null })
  const [saving, setSaving] = useState(false)
  const dirty = draft !== null && draft !== source
  const editDraft = useCallback(
    (next: string | null) => {
      setDraft(next)
      try {
        if (next !== null) sessionStorage.setItem(draftKey, next)
        else if (sessionStorage.getItem(draftKey) === draft)
          sessionStorage.removeItem(draftKey)
      } catch {
        /* Keep editing in memory when storage is unavailable. */
      }
    },
    [draft, draftKey]
  )
  if (draft !== null && draft === source) setDraft(null)
  useEffect(() => {
    try {
      if (sessionStorage.getItem(draftKey) === source)
        sessionStorage.removeItem(draftKey)
    } catch {
      /* In-memory drafts still work without storage. */
    }
  }, [draftKey, source])
  useEffect(() => {
    onDirtyChange?.(dirty || saving)
  }, [dirty, saving, onDirtyChange])
  if (md !== prevMd) {
    setPrevMd(md)
    if (!visualSaving && md !== source) {
      setSource(md)
      setBlocks(parseRows(md))
    }
  }
  const [mode, setMode] = useState<"visual" | "split" | "markdown">(
    dirty ? "markdown" : "visual"
  )
  const [expandedKey, setExpandedKey] = useState<string | null>(null)
  const [focusKey, setFocusKey] = useState<string | null>(null)
  const [quick, setQuick] = useState("")
  const insertion = useRef(0)
  const progress = useMemo(() => countSubgoalBlocksProgress(blocks), [blocks])
  const idsByBlock = useMemo(
    () => resolveTodoSubgoalBlocks(blocks, identities ?? []),
    [blocks, identities]
  )
  const canUseIds = !visualSaving && !saving && !dirty && source === md
  const saveLatest = async (
    markdown: string,
    identities: TodoSubgoalIdentity[]
  ) => {
    const pending = queue.current
    pending.latest = { markdown, identities }
    if (pending.running) return
    pending.running = true
    setVisualSaving(true)
    let persisted = md
    try {
      while (pending.latest !== null) {
        const next = pending.latest
        pending.latest = null
        try {
          const saved = await (next.identities.length
            ? onSave(next.markdown, next.identities)
            : onSave(next.markdown))
          if (saved !== false) persisted = next.markdown
        } catch (error) {
          toast.error(String(error))
        }
        if (pending.latest === null && persisted !== next.markdown) {
          editDraft(next.markdown)
          setSource(persisted)
          setBlocks(parseRows(persisted))
        }
      }
    } finally {
      pending.running = false
      setVisualSaving(false)
    }
  }
  const save = (
    next: (SubgoalBlock & {
      rowKey?: string
      mountKey?: string
      subgoalId?: string
    })[]
  ) => {
    const keys = computeSubgoalBlockKeys(next)
    const savedIds = canUseIds
      ? new Map(blocks.map((block, i) => [block.mountKey, idsByBlock.get(i)]))
      : null
    const rows = next.map((b, i) => ({
      ...b,
      rowKey: keys[i],
      // Preserve the mounted title input through debounced renames.
      mountKey: b.mountKey ?? `new-${++insertion.current}:${keys[i]}`,
      subgoalId:
        savedIds && b.mountKey ? savedIds.get(b.mountKey) : b.subgoalId,
    }))
    if (expandedKey !== null) {
      const idx = next.findIndex((b) => b.rowKey === expandedKey)
      setExpandedKey(keys[idx] ?? null)
    }
    const value = serializeSubgoalsMd(rows)
    setBlocks(rows)
    setSource(value)
    let ordinal = 0
    const retained = rows.flatMap((row) => {
      if (row.kind !== "task") return []
      const index = ordinal++
      return row.subgoalId ? [{ id: row.subgoalId, ordinal: index }] : []
    })
    void saveLatest(value, retained)
    return rows
  }
  const applySource = async () => {
    if (draft === null || saving) return
    setSaving(true)
    try {
      if ((await onSave(draft)) === false) return
      setSource(draft)
      setBlocks(parseRows(draft))
      editDraft(null)
    } catch (error) {
      toast.error(String(error))
    } finally {
      setSaving(false)
    }
  }
  const update = (
    idx: number,
    part: Partial<Extract<SubgoalBlock, { kind: "task" }>>
  ) =>
    save(
      blocks.map((b, i) =>
        i === idx && b.kind === "task" ? { ...b, ...part } : b
      )
    )
  const add = (line: SubgoalBlock) => {
    const trimmed = blocks.filter(
      (b, i) => !(i === blocks.length - 1 && b.kind === "blank")
    )
    const next = [...trimmed, line]
    const rows = save(next)
    setFocusKey(rows[rows.length - 1].mountKey)
  }
  const list = (
    <div className="space-y-1">
      {blocks.map((b, idx) =>
        b.kind === "task" ? (
          <SubgoalRow
            key={`${goalId}-${b.mountKey}`}
            block={b}
            idx={idx}
            blocks={blocks}
            expanded={expandedKey === b.rowKey}
            focused={focusKey === b.mountKey}
            onOpen={() => setExpandedKey(b.rowKey)}
            onToggle={() =>
              setExpandedKey((old) => (old === b.rowKey ? null : b.rowKey))
            }
            onChange={(part) => update(idx, part)}
            onSplit={() => {
              const next = insertChildSubgoal(blocks, idx, "")
              const child = next.findIndex((row) => !("rowKey" in row))
              const rows = save(next)
              if (!expandedKey || expandedKey === b.rowKey)
                setFocusKey(rows[child].mountKey)
            }}
            onIndent={(delta) =>
              update(idx, { level: Math.max(0, Math.min(4, b.level + delta)) })
            }
            onDelete={() => {
              let end = idx + 1
              while (end < blocks.length) {
                const cur = blocks[end]
                if (cur.kind !== "task" || cur.level <= b.level) break
                end++
              }
              save(blocks.filter((_, i) => i < idx || i >= end))
            }}
            onDispatch={
              !dispatchRequiresIdentity || (canUseIds && idsByBlock.has(idx))
                ? () => onDispatch(idx, idsByBlock.get(idx))
                : undefined
            }
          />
        ) : b.kind === "heading" ? (
          <div
            key={`${goalId}-${b.mountKey}`}
            className="mt-3 px-2 text-xs font-semibold text-muted-foreground"
          >
            {b.raw.slice(4)}
          </div>
        ) : b.kind === "plain" ? (
          <p
            key={`${goalId}-${b.mountKey}`}
            className="px-2 text-xs text-muted-foreground"
          >
            {b.raw}
          </p>
        ) : null
      )}
    </div>
  )
  return (
    <section className="rounded-lg border border-border bg-card">
      <div className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2">
        <h3 className="mr-auto text-sm font-semibold">{t("subgoals")}</h3>
        <span className="text-xs text-muted-foreground">
          {progress.done}/{progress.total}
        </span>
        {(["visual", "split", "markdown"] as const).map((m) => (
          <button
            key={m}
            type="button"
            disabled={m === "visual" && (dirty || saving)}
            onClick={() => setMode(m)}
            className={`rounded px-2 py-1 text-xs ${mode === m ? "bg-primary/10 text-primary" : "text-muted-foreground hover:bg-muted"}`}
          >
            {t(m)}
          </button>
        ))}
      </div>
      <div className="h-1 bg-muted">
        <div
          className="h-full bg-primary"
          style={{ width: `${progress.pct}%` }}
        />
      </div>
      <div
        className={
          mode === "split" ? "grid gap-3 p-3 lg:grid-cols-2" : "space-y-3 p-3"
        }
      >
        {mode !== "markdown" && (
          <fieldset disabled={dirty || saving} className="min-w-0">
            {list}
            <div className="mt-3 flex gap-1">
              <input
                aria-label={t("addSubgoal")}
                className="h-8 min-w-0 flex-1 rounded-md border border-border bg-background px-2 text-xs"
                placeholder={t("addSubgoal")}
                value={quick}
                onChange={(e) => setQuick(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && quick.trim()) {
                    add({
                      kind: "task",
                      level: 0,
                      text: quick.trim(),
                      checked: false,
                      description: "",
                    })
                    setQuick("")
                  }
                }}
              />
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  if (quick.trim()) {
                    add({
                      kind: "task",
                      level: 0,
                      text: quick.trim(),
                      checked: false,
                      description: "",
                    })
                    setQuick("")
                  }
                }}
              >
                <Plus className="size-3" />
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => add({ kind: "heading", raw: "### New group" })}
              >
                {t("addHeading")}
              </Button>
            </div>
          </fieldset>
        )}
        {mode !== "visual" && (
          <div className="space-y-2">
            <textarea
              aria-label="Markdown source"
              className="min-h-64 w-full rounded-md border border-border bg-background p-3 font-mono text-xs text-foreground"
              value={draft ?? source}
              disabled={saving || visualSaving}
              onChange={(e) =>
                editDraft(e.target.value === source ? null : e.target.value)
              }
            />
            <div className="flex items-center gap-2">
              {dirty && <span role="status">{editor("unsavedChanges")}</span>}
              <Button
                size="sm"
                disabled={!dirty || saving || visualSaving}
                onClick={applySource}
              >
                {style("apply")}
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={!dirty || saving || visualSaving}
                onClick={() => editDraft(null)}
              >
                {files("restore")}
              </Button>
            </div>
          </div>
        )}
      </div>
    </section>
  )
}
