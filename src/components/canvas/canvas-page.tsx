"use client"

import { useEffect } from "react"
import dynamic from "next/dynamic"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { useCanvasBoardsStore } from "@/stores/canvas-boards-store"
import { useCanvasStore } from "@/stores/canvas-store"
import { useCanvasBoardsData } from "./canvas-board-actions"
import { useBoardDisplayName } from "./canvas-board-dialogs"
import { CanvasBoardList } from "./canvas-board-list"

// Load the canvas view and ReactFlow when the user opens a board.
const CanvasView = dynamic(() => import("./canvas-view"), {
  ssr: false,
  loading: () => (
    <div className="flex h-full items-center justify-center">
      <Loader2 className="size-5 animate-spin text-muted-foreground/60" />
    </div>
  ),
})

/** Characters no file system accepts in a name, for the PNG export. */
const UNSAFE_FILE_CHARS = /[\\/:*?"<>|\u0000-\u001f]+/g

/**
 * The canvas route: the list of canvases, or — once one is opened — that
 * canvas's board. Which one is showing lives in the boards store rather than
 * here, because the window-chrome strip above the page (the breadcrumb) has to
 * know it too.
 */
export function CanvasPage() {
  useCanvasBoardsData()
  const t = useTranslations("Canvas")
  const activeBoardId = useCanvasBoardsStore((s) => s.activeBoardId)
  const closeMissingBoard = useCanvasBoardsStore((s) => s.closeMissingBoard)
  const closedNotice = useCanvasBoardsStore((s) => s.closedNotice)
  const acknowledgeClosedNotice = useCanvasBoardsStore(
    (s) => s.acknowledgeClosedNotice
  )
  const board = useCanvasBoardsStore((s) =>
    s.activeBoardId == null
      ? null
      : (s.boards.find((b) => b.board.id === s.activeBoardId) ?? null)
  )
  const displayName = useBoardDisplayName()

  // The open board's snapshot came back `not_found`: it was deleted while this
  // client was not listening (another window, while this route was closed, or
  // across a dropped socket). The board event covers the live case; this is
  // the one that catches the rest.
  const missing = useCanvasStore(
    (s) =>
      activeBoardId != null && s.boardId === activeBoardId && s.boardMissing
  )
  useEffect(() => {
    if (missing && activeBoardId != null) closeMissingBoard(activeBoardId)
  }, [missing, activeBoardId, closeMissingBoard])

  useEffect(() => {
    if (closedNotice == null) return
    toast.info(t("boardDeleted"))
    acknowledgeClosedNotice()
  }, [closedNotice, acknowledgeClosedNotice, t])

  if (activeBoardId == null) return <CanvasBoardList />

  const exportName =
    displayName(board?.board).replace(UNSAFE_FILE_CHARS, "-").trim() || "canvas"
  return (
    <div className="h-full min-h-0 w-full">
      {/* Keyed by board: every piece of the view's state (viewport, drafts,
          expansions, selection, live surfaces) is per board, and a remount is
          what starts it from the next board's own memory. */}
      <CanvasView
        key={activeBoardId}
        boardId={activeBoardId}
        exportName={exportName}
      />
    </div>
  )
}
