"use client"

import { useEffect, useRef, useState } from "react"
import {
  AlertCircle,
  Check,
  Copy,
  Loader2,
  Plus,
  RefreshCw,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { copyTextToClipboard } from "@/lib/utils"

const ACTION_CLASS =
  "flex shrink-0 items-center gap-1 rounded border border-destructive/40 px-2 py-0.5 font-medium transition-colors hover:bg-destructive/10"

export function ComposerLoadErrorBanner({
  message,
  recoveryCommand,
  reloading,
  onReload,
  onNewSession,
}: {
  message: string
  recoveryCommand?: string | null
  reloading?: boolean
  onReload?: () => void
  onNewSession?: () => void
}) {
  const t = useTranslations("Folder.chat.messageList")
  const [commandCopied, setCommandCopied] = useState(false)
  const copiedReset = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(
    () => () => {
      if (copiedReset.current) clearTimeout(copiedReset.current)
    },
    []
  )

  async function handleCopyRecoveryCommand() {
    if (!recoveryCommand || !(await copyTextToClipboard(recoveryCommand)))
      return
    setCommandCopied(true)
    if (copiedReset.current) clearTimeout(copiedReset.current)
    copiedReset.current = setTimeout(() => setCommandCopied(false), 1500)
  }

  // Reserve space for the message and wrap the actions on narrow composers.
  return (
    <div
      role="alert"
      className="flex w-full flex-wrap items-center gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive"
    >
      <AlertCircle aria-hidden="true" className="h-4 w-4 shrink-0" />
      <span
        className="min-w-40 flex-1 overflow-hidden text-ellipsis whitespace-nowrap"
        title={message}
      >
        {message}
      </span>
      {recoveryCommand && (
        <button
          type="button"
          onClick={handleCopyRecoveryCommand}
          title={recoveryCommand}
          className={ACTION_CLASS}
        >
          {commandCopied ? (
            <Check aria-hidden="true" className="h-3 w-3" />
          ) : (
            <Copy aria-hidden="true" className="h-3 w-3" />
          )}
          {t(
            commandCopied
              ? "errorActionCommandCopied"
              : "errorActionCopyCommand"
          )}
        </button>
      )}
      {onReload && (
        <button
          type="button"
          onClick={onReload}
          disabled={reloading}
          aria-busy={reloading}
          className={
            ACTION_CLASS + " disabled:pointer-events-none disabled:opacity-50"
          }
        >
          {reloading ? (
            <Loader2 aria-hidden="true" className="h-3 w-3 animate-spin" />
          ) : (
            <RefreshCw aria-hidden="true" className="h-3 w-3" />
          )}
          {t("errorActionReload")}
        </button>
      )}
      {onNewSession && (
        <button type="button" onClick={onNewSession} className={ACTION_CLASS}>
          <Plus aria-hidden="true" className="h-3 w-3" />
          {t("errorActionNewSession")}
        </button>
      )}
    </div>
  )
}
