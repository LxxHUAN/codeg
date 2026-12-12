"use client"

import React, { useEffect, useEffectEvent, useRef, useState } from "react"
type IsActive = () => boolean
async function emitEvent(active: IsActive, event: string, payload: unknown) {
  if (!active()) return
  try {
    const { emit } = await import("@tauri-apps/api/event")
    if (active()) await emit(event, payload)
  } catch {
    /* not in Tauri */
  }
}
import { Check, FileWarning, Loader2, X, CheckCheck } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Button } from "@/components/ui/button"
import {
  gitListConflicts,
  gitConflictFileVersions,
  gitResolveConflict,
  gitAbortOperation,
  gitContinueOperation,
  gitStartPullMerge,
} from "@/lib/api"
import { petCelebrate } from "@/lib/pet/api"
import { languageFromPath } from "@/lib/language-detect"
import { toErrorMessage } from "@/lib/app-error"
import type { GitConflictFileVersions } from "@/lib/types"
import { ThreePaneMergeEditor } from "./three-pane-merge-editor"

interface MergeWorkspaceProps {
  folderId: number
  folderPath: string
  operation: string
  upstreamCommit?: string
  onCompleted: () => void
  onAborted: () => void
}

type Selection = { token: symbol; file: string; seq: number }
type LoadedFile = Selection & { versions: GitConflictFileVersions }
type EditorReport = { content: string | null; hasUnresolved: boolean | null }
type WriteAction = "pull" | "resolve" | "abort" | "complete"
type WriteGate = Map<string, { receipt: Promise<void> }>

export function MergeWorkspace(props: MergeWorkspaceProps) {
  const { folderId, folderPath, operation, upstreamCommit } = props
  const scope = [folderId, folderPath, operation, upstreamCommit ?? null]
  const scopeKey = JSON.stringify(scope)
  const writeGateRef = useRef<WriteGate>(new Map())
  return <MergeWorkspaceInner {...props} key={scopeKey} gate={writeGateRef} />
}

function MergeWorkspaceInner({
  folderId,
  folderPath,
  operation,
  upstreamCommit,
  onCompleted,
  onAborted,
  gate,
}: MergeWorkspaceProps & { gate: { current: WriteGate } }) {
  const t = useTranslations("MergePage")
  const [files, setFiles] = useState<string[]>([])
  const [resolvedFiles, setResolvedFiles] = useState<Set<string>>(new Set())
  const [selectedFile, setSelectedFile] = useState<string | null>(null)
  const [loadedFile, setLoadedFile] = useState<LoadedFile | null>(null)
  const [loadingVersions, setLoadingVersions] = useState(false)
  const [editorWriteReady, setEditorWriteReady] = useState(false)
  const [action, setAction] = useState<WriteAction | "locked" | null>("pull")
  const tokenRef = useRef<symbol | null>(null)
  const selectSeqRef = useRef(0)
  const editorReportRef = useRef<(Selection & EditorReport) | null>(null)
  const filesRef = useRef(files)
  const resolvedFilesRef = useRef(resolvedFiles)
  const terminalLocked = useRef(false)
  const callbacks = useRef({ onCompleted, onAborted })
  React.useLayoutEffect(() => {
    callbacks.current = { onCompleted, onAborted }
  }, [onCompleted, onAborted])
  function revokeToken(token = tokenRef.current) {
    if (tokenRef.current === token) tokenRef.current = null
  }
  // Revoke ownership at commit, before passive cleanup.
  React.useLayoutEffect(() => revokeToken, [])

  async function runWrite(
    nextAction: WriteAction,
    write: () => Promise<void>,
    afterWrite?: (ownsWrite: IsActive) => Promise<void>
  ) {
    const token = tokenRef.current
    const writes = gate.current
    if (!token || terminalLocked.current || writes.has(folderPath)) return false
    const ticket = { receipt: Promise.resolve() }
    writes.set(folderPath, ticket)
    setAction(nextAction)
    const ownsWrite = () =>
      tokenRef.current === token && writes.get(folderPath) === ticket
    try {
      ticket.receipt = write()
      await ticket.receipt
      if (afterWrite && ownsWrite()) await afterWrite(ownsWrite)
      return ownsWrite()
    } catch (err) {
      if (ownsWrite()) toast.error(toErrorMessage(err))
      return false
    } finally {
      if (writes.get(folderPath) === ticket) writes.delete(folderPath)
      if (tokenRef.current === token && !terminalLocked.current) setAction(null)
    }
  }

  const loadConflicts = useEffectEvent(async (token: symbol) => {
    const active = () => tokenRef.current === token
    const writes = gate.current
    const prior = active() ? writes.get(folderPath) : undefined
    if (prior) await prior.receipt.catch(() => {})
    if (!active()) return
    // The old Git write settled. Its notification may still be pending.
    if (prior && writes.get(folderPath) === prior) writes.delete(folderPath)
    try {
      // For pull operations, the merge was aborted during detection to keep
      // working tree clean. Re-start the merge to create conflict state.
      if (operation === "pull") {
        const start = () => gitStartPullMerge(folderPath, upstreamCommit)
        if (!(await runWrite("pull", start))) return
      } else setAction(null)
      if (!active()) return
      const conflictFiles = await gitListConflicts(folderPath)
      if (!active()) return
      filesRef.current = conflictFiles
      setFiles(conflictFiles)
      if (conflictFiles.length > 0) void selectFile(conflictFiles[0])
    } catch (err) {
      if (active()) toast.error(toErrorMessage(err))
    }
  })

  function isCurrent({ token, seq }: Selection) {
    return tokenRef.current === token && selectSeqRef.current === seq
  }

  async function selectFile(file: string) {
    const token = tokenRef.current
    if (!token || terminalLocked.current || resolvedFilesRef.current.has(file))
      return
    const selection = { token, file, seq: ++selectSeqRef.current }
    const report = { content: null, hasUnresolved: null }
    editorReportRef.current = { ...selection, ...report }
    setSelectedFile(file)
    setLoadedFile(null)
    setLoadingVersions(true)
    setEditorWriteReady(false)
    try {
      const v = await gitConflictFileVersions(folderPath, file)
      if (isCurrent(selection)) setLoadedFile({ ...selection, versions: v })
    } catch (err) {
      if (isCurrent(selection)) toast.error(toErrorMessage(err))
    } finally {
      if (isCurrent(selection)) setLoadingVersions(false)
    }
  }

  // Load conflict files on mount (declared after the loaders it calls)
  useEffect(() => {
    const token = Symbol()
    tokenRef.current = token
    queueMicrotask(() => void loadConflicts(token))
    return () => revokeToken(token)
  }, [])

  function reportEditor(patch: Partial<EditorReport>) {
    if (!loadedFile || !isCurrent(loadedFile)) return
    const report = editorReportRef.current
    if (!report || report.file !== loadedFile.file) return
    Object.assign(report, patch)
    if (report.content !== null && report.hasUnresolved !== null)
      setEditorWriteReady(true)
  }
  const handleContentChange = (content: string) => reportEditor({ content })
  const handleConflictStatusChange = (hasUnresolved: boolean) =>
    reportEditor({ hasUnresolved })

  function handleResolve() {
    const report = editorReportRef.current
    if (!report || !isCurrent(report) || report.file !== selectedFile) return
    const { file, seq, content, hasUnresolved } = report
    if (content === null || hasUnresolved === null) return
    if (resolvedFilesRef.current.has(file) || terminalLocked.current) return
    if (action || gate.current.has(folderPath)) return
    if (hasUnresolved) {
      toast.warning(t("unresolvedConflicts"))
      return
    }

    const write = () => gitResolveConflict(folderPath, file, content)
    void runWrite("resolve", write, async (active) => {
      const resolved = new Set(resolvedFilesRef.current).add(file)
      resolvedFilesRef.current = resolved
      setResolvedFiles(resolved)

      // Notify parent window
      const payload = { folder_id: folderId, file }
      await emitEvent(active, "folder://merge-conflict-resolved", payload)

      // Auto-select next unresolved file
      if (!active() || selectSeqRef.current !== seq) return
      const done = resolvedFilesRef.current
      const next = filesRef.current.find((f) => !done.has(f))
      if (next !== undefined) void selectFile(next)
    })
  }

  function handleTerminal(nextAction: "abort" | "complete") {
    if (action) return
    const abort = nextAction === "abort"
    if (!abort && !allResolved) return
    const rpc = abort ? gitAbortOperation : gitContinueOperation
    const write = () => rpc(folderPath, operation)
    void runWrite(nextAction, write, async (active) => {
      terminalLocked.current = true
      setAction("locked")
      toast.success(t(abort ? "abortSuccess" : "allResolved"))
      const event = `folder://merge-${abort ? "aborted" : "completed"}`
      await emitEvent(active, event, { folder_id: folderId })
      if (!active()) return
      const reaction = abort ? "failed" : "jumping"
      void petCelebrate(reaction).catch((err) => {
        console.warn(`[Merge] pet celebrate (${reaction}) failed:`, err)
      })
      if (active()) callbacks.current[abort ? "onAborted" : "onCompleted"]()
    })
  }

  const allResolved =
    files.length > 0 && files.every((f) => resolvedFiles.has(f))

  const language = selectedFile ? languageFromPath(selectedFile) : "plaintext"
  const versions = loadedFile?.versions
  const preparing = action === "pull" && operation === "pull"
  const resolving = action === "resolve"
  const aborting = action === "abort"
  const completing = action === "complete"

  return (
    <div className="flex h-full flex-col gap-2">
      <ResizablePanelGroup
        direction="horizontal"
        className="flex-1 min-h-0 rounded-lg border"
      >
        {/* Left sidebar: conflict file list */}
        <ResizablePanel defaultSize={18} minSize={12} maxSize={30}>
          <div className="flex h-full flex-col">
            <div className="border-b px-3 py-2 text-xs font-medium text-muted-foreground">
              {t("conflictFiles")} ({files.length})
            </div>
            <ScrollArea className="flex-1">
              <div className="p-1">
                {files.map((file) => {
                  const isResolved = resolvedFiles.has(file)
                  const isSelected = file === selectedFile
                  return (
                    <button
                      key={file}
                      type="button"
                      className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                        isSelected
                          ? "bg-accent text-accent-foreground"
                          : "hover:bg-accent/50"
                      }`}
                      onClick={() => !isResolved && selectFile(file)}
                      disabled={isResolved || (action !== null && !resolving)}
                    >
                      {isResolved ? (
                        <Check className="h-3 w-3 shrink-0 text-green-500" />
                      ) : (
                        <FileWarning className="h-3 w-3 shrink-0 text-amber-500" />
                      )}
                      <span
                        className={`truncate ${isResolved ? "text-muted-foreground line-through" : ""}`}
                      >
                        {file}
                      </span>
                    </button>
                  )
                })}
                {files.length === 0 && (
                  <div className="px-2 py-4 text-center text-xs text-muted-foreground">
                    {t("noConflicts")}
                  </div>
                )}
              </div>
            </ScrollArea>
          </div>
        </ResizablePanel>

        <ResizableHandle />

        {/* Main area: three-pane merge editor */}
        <ResizablePanel defaultSize={82}>
          {preparing ? (
            <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              {t("preparingMerge")}
            </div>
          ) : loadingVersions ? (
            <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              {t("loadingFile")}
            </div>
          ) : loadedFile && versions ? (
            <ThreePaneMergeEditor
              key={`${loadedFile.file}\0${loadedFile.seq}`}
              base={versions.base}
              ours={versions.ours}
              theirs={versions.theirs}
              merged={versions.merged}
              language={language}
              onContentChange={handleContentChange}
              onConflictStatusChange={handleConflictStatusChange}
            />
          ) : (
            <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
              {t("selectFile")}
            </div>
          )}
        </ResizablePanel>
      </ResizablePanelGroup>

      {/* Bottom toolbar */}
      <div className="flex items-center justify-end gap-2">
        <Button
          variant="secondary"
          size="sm"
          onClick={() => handleTerminal("abort")}
          disabled={action !== null}
        >
          {aborting && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
          <X className="mr-1 h-3.5 w-3.5" />
          {t("abortMerge")}
        </Button>
        <Button
          size="sm"
          onClick={handleResolve}
          disabled={
            !selectedFile ||
            !editorWriteReady ||
            loadingVersions ||
            action !== null ||
            resolvedFiles.has(selectedFile)
          }
        >
          {resolving && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
          <Check className="mr-1 h-3.5 w-3.5" />
          {t("markResolved")}
        </Button>
        {allResolved && (
          <Button
            size="sm"
            onClick={() => handleTerminal("complete")}
            disabled={action !== null}
          >
            {completing && (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            )}
            <CheckCheck className="mr-1 h-3.5 w-3.5" />
            {t("completeMerge")}
          </Button>
        )}
      </div>
    </div>
  )
}
