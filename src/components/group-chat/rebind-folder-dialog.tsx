import { useState } from "react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import type { GroupChatFolderTarget } from "@/lib/types"
import { localizeGroupChatBindingError } from "./group-chat-binding-errors"
import { ProjectFolderSelector } from "./project-folder-selector"

export function RebindFolderDialog({
  currentPath,
  busy,
  onClose,
  onRebind,
}: {
  currentPath?: string | null
  busy: boolean
  onClose: () => void
  onRebind: (target: GroupChatFolderTarget) => Promise<boolean>
}) {
  const t = useTranslations()
  const [target, setTarget] = useState<GroupChatFolderTarget>({})
  const [error, setError] = useState("")
  const path = target.path?.trim()

  return (
    <Dialog open onOpenChange={(open) => !open && !busy && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("GroupChat.workspace")}</DialogTitle>
          <DialogDescription className="break-all">
            {t("GroupChat.currentProjectFolder", {
              path: currentPath ?? t("SystemSettings.none"),
            })}
          </DialogDescription>
        </DialogHeader>
        <form
          className="space-y-4 text-sm"
          onSubmit={async (event) => {
            event.preventDefault()
            if (!path || busy) return
            setError("")
            try {
              if (await onRebind({ ...target, path })) onClose()
            } catch (cause) {
              setError(
                localizeGroupChatBindingError(
                  extractAppCommandError(cause),
                  t
                ) ?? toErrorMessage(cause)
              )
            }
          }}
        >
          <ProjectFolderSelector
            value={target}
            onChange={(selection) => {
              setTarget(selection)
              setError("")
            }}
            initialPath={currentPath ?? undefined}
            disabled={busy}
          />
          {error && (
            <p role="alert" className="break-words text-destructive">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              onClick={onClose}
            >
              {t("LiveFeedback.cancel")}
            </Button>
            <Button type="submit" disabled={busy || !path}>
              {t("GroupChat.saveProjectFolder")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
