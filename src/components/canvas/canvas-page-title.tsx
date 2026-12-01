"use client"

import { useState } from "react"
import { ChevronDown, ChevronRight, Pencil, Trash2 } from "lucide-react"
import { useTranslations } from "next-intl"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import type { CanvasBoardSummary } from "@/lib/types"
import { useCanvasBoardsStore } from "@/stores/canvas-boards-store"
import { useCanvasBoardActions } from "./canvas-board-actions"
import {
  CanvasBoardDeleteDialog,
  CanvasBoardFormDialog,
  useBoardDisplayName,
} from "./canvas-board-dialogs"
import { ColorDot } from "./canvas-swatches"

export function CanvasPageTitle() {
  const t = useTranslations("Canvas")
  const activeBoardId = useCanvasBoardsStore((s) => s.activeBoardId)
  const closeBoard = useCanvasBoardsStore((s) => s.closeBoard)
  const summary = useCanvasBoardsStore((s) =>
    s.activeBoardId == null
      ? null
      : (s.boards.find((b) => b.board.id === s.activeBoardId) ?? null)
  )

  if (activeBoardId == null) return <WorkbenchPageTitle title={t("title")} />
  return (
    <WorkbenchPageTitle
      title={t("title")}
      onTitleClick={closeBoard}
      titleActionLabel={t("backToBoards")}
      trail={
        <>
          <ChevronRight
            className="size-3 shrink-0 text-muted-foreground/50"
            aria-hidden="true"
          />
          <BoardTitleMenu summary={summary} />
        </>
      }
    />
  )
}

/**
 * The open board's name in the breadcrumb, doubling as its menu: rename it or
 * delete it without going back to the list first. Before the list has loaded
 * (straight back into a board after a route switch) there is no row to show
 * or act on yet, so it is a quiet placeholder.
 */
function BoardTitleMenu({ summary }: { summary: CanvasBoardSummary | null }) {
  const t = useTranslations("Canvas")
  const displayName = useBoardDisplayName()
  const { updateBoard, deleteBoard } = useCanvasBoardActions()
  const [editOpen, setEditOpen] = useState(false)
  const [deleteOpen, setDeleteOpen] = useState(false)

  if (!summary) {
    return (
      <span className="px-1 text-[0.8125rem] leading-none text-muted-foreground/60">
        …
      </span>
    )
  }
  const { board } = summary
  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            // Capped by the window too: the strip does not shrink, and on a
            // phone a long name would otherwise push the title bar's own
            // controls out of reach.
            className="flex min-w-0 max-w-[min(18rem,40vw)] items-center gap-1.5 rounded-md px-1 py-1 text-[0.8125rem] font-semibold leading-none transition-colors hover:bg-foreground/10 data-[state=open]:bg-foreground/10"
            aria-label={t("boardMenu")}
          >
            {board.color && (
              <ColorDot value={board.color} className="size-2.5" />
            )}
            <span className="min-w-0 truncate">{displayName(board)}</span>
            <ChevronDown
              className="size-3 shrink-0 text-muted-foreground"
              aria-hidden="true"
            />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-44">
          <DropdownMenuItem onSelect={() => setEditOpen(true)}>
            <Pencil />
            {t("editBoard")}
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            variant="destructive"
            onSelect={() => setDeleteOpen(true)}
          >
            <Trash2 />
            {t("deleteBoard")}
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <CanvasBoardFormDialog
        open={editOpen}
        onOpenChange={setEditOpen}
        board={board}
        onSubmit={(values) => updateBoard(board.id, values)}
      />
      <CanvasBoardDeleteDialog
        summary={summary}
        open={deleteOpen}
        onOpenChange={setDeleteOpen}
        onConfirm={(boardId) => {
          setDeleteOpen(false)
          void deleteBoard(boardId)
        }}
      />
    </>
  )
}
