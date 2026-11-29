"use client"

import { useEffect, useRef, useState } from "react"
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
import { Button } from "@/components/ui/button"
import { TodoTextInput, TodoTextarea } from "./todo-field"
import {
  countSubgoalProgress,
  getDescendantStats,
  insertChildSubgoal,
  parseSubgoalsMd,
  serializeSubgoalsMd,
  type SubgoalBlock,
} from "./todo-markdown"

function SourceEditor({
  md,
  onCommit,
}: {
  md: string
  onCommit: (md: string) => void
}) {
  const [draft, setDraft] = useState(md)
  const [prevMd, setPrevMd] = useState(md)
  const [isFocused, setIsFocused] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const current = useRef(md)
  const lastSaved = useRef(md)
  const commit = useRef(onCommit)
  useEffect(() => {
    commit.current = onCommit
  }, [onCommit])
  if (md !== prevMd) {
    setPrevMd(md)
    if (!isFocused) setDraft(md)
  }
  useEffect(() => {
    if (!isFocused) {
      current.current = draft
      lastSaved.current = draft
    }
  }, [isFocused, draft])
  const flush = () => {
    if (timer.current) clearTimeout(timer.current)
    timer.current = null
    if (current.current !== lastSaved.current) {
      lastSaved.current = current.current
      commit.current(current.current)
    }
  }
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current)
      if (current.current !== lastSaved.current) commit.current(current.current)
    },
    []
  )
  return (
    <textarea
      aria-label="Markdown source"
      className="min-h-64 w-full rounded-md border border-border bg-background p-3 font-mono text-xs text-foreground outline-none focus:border-primary"
      value={draft}
      onFocus={() => {
        setIsFocused(true)
      }}
      onBlur={() => {
        flush()
        setIsFocused(false)
      }}
      onChange={(e) => {
        current.current = e.target.value
        setDraft(e.target.value)
        if (timer.current) clearTimeout(timer.current)
        timer.current = setTimeout(flush, 500)
      }}
    />
  )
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
  onDispatch: () => void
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
          key={`title-${idx}`}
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
            onClick={(e) => {
              e.stopPropagation()
              onDispatch()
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
            key={`desc-${idx}`}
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
  onDispatch,
}: {
  goalId: string
  md: string
  onSave: (md: string) => void
  onDispatch: (idx: number) => void
}) {
  const t = useTranslations("Todo")
  const [blocks, setBlocks] = useState(() => parseSubgoalsMd(md))
  const [prevMd, setPrevMd] = useState(md)
  if (md !== prevMd) {
    setPrevMd(md)
    if (md !== serializeSubgoalsMd(blocks)) setBlocks(parseSubgoalsMd(md))
  }
  const [mode, setMode] = useState<"visual" | "split" | "markdown">("visual")
  const [expanded, setExpanded] = useState<number | null>(null)
  const [focusIdx, setFocusIdx] = useState<number | null>(null)
  const [quick, setQuick] = useState("")
  const serialized = serializeSubgoalsMd(blocks)
  const progress = countSubgoalProgress(serialized)
  const save = (next: SubgoalBlock[]) => {
    setBlocks(next)
    onSave(serializeSubgoalsMd(next))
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
    save(next)
    setFocusIdx(next.length - 1)
  }
  const list = (
    <div className="space-y-1">
      {blocks.map((b, idx) =>
        b.kind === "task" ? (
          <SubgoalRow
            key={`${goalId}-${idx}`}
            block={b}
            idx={idx}
            blocks={blocks}
            expanded={expanded === idx}
            focused={focusIdx === idx}
            onOpen={() => setExpanded(idx)}
            onToggle={() => setExpanded((old) => (old === idx ? null : idx))}
            onChange={(part) => update(idx, part)}
            onSplit={() => {
              let at = idx + 1
              while (at < blocks.length) {
                const cur = blocks[at]
                if (
                  cur.kind !== "blank" &&
                  !(cur.kind === "task" && cur.level > b.level)
                )
                  break
                at++
              }
              while (at > idx + 1 && blocks[at - 1].kind === "blank") at--
              const next = insertChildSubgoal(blocks, idx, "")
              save(next)
              setFocusIdx(at)
              setExpanded(null)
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
              setExpanded(null)
            }}
            onDispatch={() => onDispatch(idx)}
          />
        ) : b.kind === "heading" ? (
          <div
            key={`${goalId}-${idx}`}
            className="mt-3 px-2 text-xs font-semibold text-muted-foreground"
          >
            {b.raw.slice(4)}
          </div>
        ) : b.kind === "plain" ? (
          <p
            key={`${goalId}-${idx}`}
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
          <div>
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
          </div>
        )}
        {mode !== "visual" && (
          <SourceEditor
            key={goalId}
            md={serialized}
            onCommit={(value) => {
              setBlocks(parseSubgoalsMd(value))
              onSave(value)
            }}
          />
        )}
      </div>
    </section>
  )
}
