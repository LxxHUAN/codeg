"use client"

import { useRef, useState } from "react"
import { FileText, Folder, Image as ImageIcon, Trash2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { isTodoVersionConflict, toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  todoAddAttachmentPaths,
  todoDeleteAttachment,
  todoReadAttachmentPreview,
  todoReadAttachmentTree,
  todoUpdateAttachment,
  todoUploadAttachmentFiles,
} from "@/lib/api"
import type {
  TodoAttachmentInfo,
  TodoAttachmentPreview,
  TodoAttachmentTreeNode,
} from "@/lib/types"
import {
  announceTodoChanged,
  canPickNativePaths,
  filesToTodoUploads,
  pickTodoPaths,
} from "./todo-shared"

function TreeNode({
  node,
  openFile,
}: {
  node: TodoAttachmentTreeNode
  openFile: (path: string) => void
}) {
  const [expanded, setExpanded] = useState(false)
  if (node.kind === "file")
    return (
      <button
        type="button"
        className="block py-1 text-left text-xs hover:text-primary"
        onClick={() => openFile(node.relativePath)}
      >
        📄 {node.name}
      </button>
    )
  return (
    <div className="pl-3">
      <button
        type="button"
        className="py-1 text-left text-xs"
        onClick={() => setExpanded(!expanded)}
      >
        {expanded ? "▾" : "▸"} {node.name}
      </button>
      {expanded &&
        node.children.map((child) => (
          <TreeNode key={child.relativePath} node={child} openFile={openFile} />
        ))}
    </div>
  )
}

export function TodoAttachmentsSection({
  goalId,
  writeVersion,
  attachments,
  onChanged,
}: {
  goalId: string
  writeVersion?: number
  attachments: TodoAttachmentInfo[]
  onChanged: () => void
}) {
  const t = useTranslations("Todo")
  const [mode, setMode] = useState<"ref" | "copy">("ref")
  const [inspecting, setInspecting] = useState<TodoAttachmentInfo | null>(null)
  const [preview, setPreview] = useState<TodoAttachmentPreview | null>(null)
  const [tree, setTree] = useState<TodoAttachmentTreeNode | null>(null)
  const [busy, setBusy] = useState(false)
  const fileInput = useRef<HTMLInputElement>(null)
  const folderInput = useRef<HTMLInputElement>(null)
  const backend = getActiveTransportGeneration()
  const live = () => backend === getActiveTransportGeneration()
  const version =
    writeVersion === undefined ? {} : { expectedVersion: writeVersion }
  const changed = () => {
    announceTodoChanged()
    onChanged()
  }
  const run = async (action: () => Promise<unknown>) => {
    if (!live()) return
    setBusy(true)
    try {
      await action()
      if (live()) changed()
    } catch (error) {
      if (!live()) return
      if (isTodoVersionConflict(error)) {
        toast.error(t("goalWriteConflict"))
        onChanged()
      } else toast.error(toErrorMessage(error))
    } finally {
      setBusy(false)
    }
  }
  const upload = (files: FileList | File[], rootFolderName: string | null) =>
    run(async () => {
      const uploads = await filesToTodoUploads(files, rootFolderName)
      if (uploads.length && live())
        await todoUploadAttachmentFiles(goalId, {
          files: uploads,
          rootFolderName,
        })
    })
  const add = async (directory: boolean) => {
    if (canPickNativePaths()) {
      const paths = await pickTodoPaths(directory)
      if (paths.length)
        await run(() =>
          todoAddAttachmentPaths(goalId, { paths, storageMode: mode })
        )
    } else (directory ? folderInput : fileInput).current?.click()
  }
  const inspect = async (attachment: TodoAttachmentInfo) => {
    setInspecting(attachment)
    setPreview(null)
    setTree(null)
    try {
      if (attachment.kind === "folder")
        setTree(await todoReadAttachmentTree(attachment.id))
      else
        setPreview(
          await todoReadAttachmentPreview({
            attachmentId: attachment.id,
            relativePath: null,
          })
        )
    } catch (error) {
      toast.error(String(error))
    }
  }
  const openFile = async (relativePath: string) => {
    if (!inspecting) return
    try {
      setPreview(
        await todoReadAttachmentPreview({
          attachmentId: inspecting.id,
          relativePath,
        })
      )
    } catch (error) {
      toast.error(String(error))
    }
  }
  return (
    <section
      className="rounded-lg border border-border bg-card p-3"
      onDragOver={(e) => e.preventDefault()}
      onDrop={(e) => {
        e.preventDefault()
        if (e.dataTransfer.files.length) void upload(e.dataTransfer.files, null)
      }}
    >
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h3 className="mr-auto text-sm font-semibold">{t("attachments")}</h3>
        <select
          aria-label={t("reference")}
          className="h-8 rounded border bg-background px-2 text-xs"
          value={mode}
          onChange={(e) => setMode(e.target.value as "ref" | "copy")}
        >
          <option value="ref">{t("reference")}</option>
          <option value="copy">{t("copy")}</option>
        </select>
        <Button
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() => void add(false)}
        >
          {t("addFile")}
        </Button>
        <Button
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() => void add(true)}
        >
          {t("addFolder")}
        </Button>
      </div>
      <input
        ref={fileInput}
        type="file"
        multiple
        className="hidden"
        onChange={(e) => {
          if (e.target.files) void upload(e.target.files, null)
          e.target.value = ""
        }}
      />
      <input
        ref={folderInput}
        type="file"
        multiple
        className="hidden"
        {...{ webkitdirectory: "" }}
        onChange={(e) => {
          if (e.target.files)
            void upload(
              e.target.files,
              e.target.files[0]?.webkitRelativePath.split("/")[0] ?? null
            )
          e.target.value = ""
        }}
      />
      {attachments.length === 0 && (
        <p className="rounded border border-dashed p-4 text-center text-xs text-muted-foreground">
          {t("uploadHint")}
        </p>
      )}
      <div className="space-y-2">
        {attachments.map((a) => (
          <div
            key={a.id}
            className="flex items-center gap-2 rounded border border-border p-2 text-xs"
          >
            <input
              type="checkbox"
              aria-label={`${t("includeDispatch")} ${a.displayName}`}
              checked={a.includeInDispatch}
              onChange={(e) =>
                void run(() =>
                  todoUpdateAttachment(a.id, {
                    ...version,
                    includeInDispatch: e.target.checked,
                  })
                )
              }
            />
            {a.kind === "folder" ? (
              <Folder className="size-4" />
            ) : (
              <FileText className="size-4" />
            )}
            <div className="min-w-0 flex-1">
              <div className="truncate font-medium">
                {a.displayName}{" "}
                {!a.exists && (
                  <span className="text-destructive">{t("missing")}</span>
                )}
              </div>
              <div
                className="truncate text-muted-foreground"
                title={a.storedPath ?? a.originalPath}
              >
                {a.storedPath ?? a.originalPath}
                {a.sizeBytes != null &&
                  ` · ${(a.sizeBytes / 1024).toFixed(1)} KB`}
              </div>
            </div>
            <button
              type="button"
              title={a.storageMode === "ref" ? t("copy") : t("reference")}
              onClick={() =>
                void run(() =>
                  todoUpdateAttachment(a.id, {
                    ...version,
                    storageMode: a.storageMode === "ref" ? "copy" : "ref",
                  })
                )
              }
            >
              {a.storageMode === "ref" ? t("reference") : t("copy")} ↔
            </button>
            <button
              type="button"
              aria-label={t("inspect")}
              onClick={() => void inspect(a)}
            >
              <ImageIcon className="size-4" />
            </button>
            <button
              type="button"
              aria-label={t("delete")}
              onClick={() =>
                void run(() => todoDeleteAttachment(a.id, writeVersion))
              }
            >
              <Trash2 className="size-4" />
            </button>
          </div>
        ))}
      </div>
      <Dialog
        open={!!inspecting}
        onOpenChange={(open) => {
          if (!open) setInspecting(null)
        }}
      >
        <DialogContent className="max-h-[85vh] overflow-y-auto">
          <DialogHeader>
            <DialogTitle>{inspecting?.displayName}</DialogTitle>
          </DialogHeader>
          {tree && (
            <TreeNode node={tree} openFile={(path) => void openFile(path)} />
          )}
          {preview && (
            <div className="max-h-[60vh] overflow-auto">
              {preview.kind === "image" && preview.dataUrl ? (
                // eslint-disable-next-line @next/next/no-img-element -- The local attachment is already a data URL.
                <img
                  src={preview.dataUrl}
                  alt={preview.name}
                  className="max-w-full"
                />
              ) : preview.kind === "text" ? (
                <pre className="whitespace-pre-wrap break-all text-xs">
                  {preview.content}
                </pre>
              ) : (
                <p className="text-sm text-muted-foreground">
                  {preview.name} · {preview.sizeBytes ?? 0} bytes
                </p>
              )}
            </div>
          )}
        </DialogContent>
      </Dialog>
    </section>
  )
}
